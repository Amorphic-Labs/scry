//! `scry backup`: the install's two stores, copied into a folder of the state folder, Postgres by
//! its own tools and ClickHouse as its data volume's files. A snapshot `scry up` takes before
//! migrating keeps ClickHouse's files in the volume itself, as hard links. `scry restore`
//! ([`mod@crate::restore`]) puts either back.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::str::FromStr;

use anyhow::{Context, ensure};
use chrono::{DateTime, NaiveDateTime, SubsecRound, Utc};
use scry_pipeline::{DeletedSessions, ListWitness};
use scry_schema::{RawTable, Sha256Hash};
use scry_store::{ClickHouse, PendingMigration, SourceTable};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use thiserror::Error;

use crate::ON_THE_INSTALL;
use crate::deletion_list;
use crate::docker::{self, ComposeLimit, Part};
use crate::files::{self, CLICKHOUSE_DISK_RESERVE_BYTES};
use crate::restore;
use crate::secrets::Secrets;
use crate::site::Site;
use crate::terminal::{AtPath as _, Failure, Next};
use crate::up;

/// ClickHouse's data folder in its container, the mount point of its data volume.
pub(crate) const CLICKHOUSE_DATA: &str = "/var/lib/clickhouse";
/// The bash script that takes and restores pre-migration snapshots of ClickHouse's data folder.
const CLICKHOUSE_SNAPSHOT: &str = include_str!("../../../deploy/clickhouse-snapshot.sh");
/// The folder in ClickHouse's data folder that holds its pre-migration snapshots, each named as
/// its backup is.
pub(crate) const CLICKHOUSE_SNAPSHOTS: &str = "scry-snapshots";
/// The end of a snapshot's name, which `scry up` takes before migrating.
const PRE_MIGRATION: &str = "-pre-migration";
/// How many snapshots before migrating `scry up` keeps, the one it just took included.
const PRE_MIGRATION_KEPT: usize = 2;
/// A backup needs room for ClickHouse's data volume and this many tenths of it more, for
/// Postgres's dump and the archive's own overhead.
pub(crate) const ROOM_MARGIN_TENTHS: u64 = 1;
/// Why stores that a restore filled and scry hasn't served yet take no backup.
const UNSERVED: &str = "scry hasn't opened on the restored backup yet. Start it with `scry up`, wait \
                        until `scry status` finds the server healthy, then run `scry down` and \
                        `scry backup` again";
/// The end of a backup folder's name while it is written.
const PARTIAL: &str = ".partial";
/// The format of the UTC time a backup's name starts with.
const TIME_FORMAT: &str = "%Y%m%d%H%M%S";
pub(crate) const POSTGRES_DUMP: &str = "postgres.dump";
/// The tar archive of ClickHouse's data folder, in a backup [`Kind::Asked`] for.
pub(crate) const CLICKHOUSE_TAR: &str = "clickhouse.tar";
pub(crate) const SECRETS: &str = "secrets.env";
/// The file of a backup that says what its other files must hold ([`Manifest`]).
const MANIFEST: &str = "manifest.json";
/// The file of a pre-migration snapshot that lists the migrations pending when it was taken,
/// one per line.
const PENDING: &str = "pending-migrations";
/// The file in the run folder that names the pre-migration snapshot of a start that is migrating;
/// the start removes it once its migrations ran, so a start that finds it follows one that died
/// while migrating.
const MIGRATING: &str = "migrating";
/// The file in the run folder that a running backup holds an exclusive lock on, so no two write
/// into the backups folder at once.
const BACKUP_LOCK: &str = "backup.lock";

/// Who asked for a backup.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Kind {
    /// `scry backup`; never pruned.
    Asked,
    /// `scry up`, before it migrates; only the newest few are kept.
    PreMigration,
}

/// A backup folder's name: the UTC time the backup was taken, as `YYYYMMDDHHMMSS`, then
/// `-pre-migration` for a snapshot `scry up` took before migrating. Names sort by time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct BackupName {
    pub(crate) time: NaiveDateTime,
    pub(crate) kind: Kind,
}

/// A string that is no [`BackupName`].
#[derive(Debug, Error)]
#[error(
    "`{name}` names no backup: a backup's name is the UTC time it was taken, as \
     `20261109030836`, then `-pre-migration` for a snapshot"
)]
pub(crate) struct InvalidBackupNameError {
    name: Box<str>,
}

impl BackupName {
    /// The name of a backup of `kind` taken at `time`, to the second.
    fn new(time: DateTime<Utc>, kind: Kind) -> Self {
        Self {
            time: time.naive_utc().trunc_subsecs(0),
            kind,
        }
    }

    pub(crate) const fn is_pre_migration(self) -> bool {
        match self.kind {
            Kind::Asked => false,
            Kind::PreMigration => true,
        }
    }

    /// The folder's name while the backup is written.
    fn partial(self) -> String {
        format!("{self}{PARTIAL}")
    }
}

impl fmt::Display for BackupName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.time.format(TIME_FORMAT))?;
        match self.kind {
            Kind::Asked => Ok(()),
            Kind::PreMigration => f.write_str(PRE_MIGRATION),
        }
    }
}

impl FromStr for BackupName {
    type Err = InvalidBackupNameError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        let invalid = || InvalidBackupNameError { name: name.into() };
        let (time, kind) = match name.strip_suffix(PRE_MIGRATION) {
            Some(time) => (time, Kind::PreMigration),
            None => (name, Kind::Asked),
        };
        // chrono's `%Y` takes a sign and more than four digits, so the shape is checked first.
        if time.len() != 14 || !time.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(invalid());
        }
        let time = NaiveDateTime::parse_from_str(time, TIME_FORMAT).map_err(|_| invalid())?;
        Ok(Self { time, kind })
    }
}

/// What a backup says of itself, so a restore can tell a damaged one. Backups of releases before
/// it have none.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    /// Older backups have no format number. A new layout needs a new reader.
    format: Option<u32>,
    /// The number of the newest change the list of deleted sessions held when the backup was taken.
    pub(crate) last_deletion: u64,
    /// Which list of deleted sessions went with the stores, and what it held; `None` when the backup
    /// doesn't know.
    pub(crate) deletion_list: Option<ListWitness>,
    /// Its dump and, unless ClickHouse's snapshots hold its files, its archive, by file name.
    pub(crate) files: BTreeMap<String, SavedFile>,
}

/// What one file of a backup held when it was written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SavedFile {
    pub(crate) bytes: u64,
    pub(crate) sha256: Sha256Hash,
}

impl SavedFile {
    /// Copies all `from` holds to `to`, and says what that was. Blocks on both.
    pub(crate) fn copy(mut from: impl io::Read, mut to: impl io::Write) -> io::Result<Self> {
        let (mut bytes, mut hasher) = (0, Sha256::new());
        let mut buffer = vec![0; 1 << 20];
        loop {
            let read = match from.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => buffer.split_at(read).0,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            to.write_all(read)?;
            hasher.update(read);
            bytes += read.len() as u64;
        }
        Ok(Self {
            bytes,
            sha256: Sha256Hash::from_bytes(hasher.finalize().into()),
        })
    }
}

impl Manifest {
    /// Reads `folder`'s; `None` when the backup has none.
    pub(crate) fn read(folder: &Path, kind: Kind) -> anyhow::Result<Option<Self>> {
        let path = folder.join(MANIFEST);
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            metadata => ensure!(
                metadata?.is_file(),
                Failure::of(
                    crate::terminal::PathError {
                        what: "expected a regular file at",
                        path
                    },
                    Next::run(
                        "choose another backup with ",
                        "scry restore <name> --dry-run",
                        ""
                    )
                )
            ),
        }
        let manifest: Self = serde_json::from_slice(&fs::read(&path)?).at("cannot read", &path)?;
        ensure!(
            matches!(manifest.format, None | Some(1)),
            Failure::new(
                "this backup needs a newer version of scry",
                Next::run("check your version with ", "scry --version", "")
            )
        );
        // The manifest must never choose which paths the restore reads. Earlier manifests
        // recorded only the deletion number, before backups included checksums.
        let expected = backup_files(kind);
        ensure!(
            (manifest.format.is_none() && manifest.files.is_empty())
                || (manifest.files.len() == expected.len()
                    && expected
                        .iter()
                        .all(|&name| manifest.files.contains_key(name))),
            Failure::new(
                "the manifest doesn't list exactly the files of this backup",
                Next::run(
                    "choose another backup with ",
                    "scry restore <name> --dry-run",
                    ""
                )
            )
        );
        Ok(Some(manifest))
    }
}

/// The [`MIGRATING`] mark's text: the snapshot of the start that is migrating, then the raw
/// tables' fingerprint when it was taken, one per line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MigratingMark {
    snapshot: BackupName,
    fingerprint: u64,
}

/// A text that is no [`MigratingMark`].
#[derive(Debug, Error)]
#[error("the mark names no snapshot or records no fingerprint")]
struct InvalidMigratingMarkError;

impl fmt::Display for MigratingMark {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{}", self.snapshot)?;
        writeln!(f, "{}", self.fingerprint)
    }
}

impl FromStr for MigratingMark {
    type Err = InvalidMigratingMarkError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut lines = text.lines();
        let (Some(Ok(snapshot)), Some(Ok(fingerprint))) =
            (lines.next().map(str::parse), lines.next().map(str::parse))
        else {
            return Err(InvalidMigratingMarkError);
        };
        Ok(Self {
            snapshot,
            fingerprint,
        })
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{} exists", path.display())]
struct BackupExistsError {
    path: PathBuf,
}

#[derive(Debug, thiserror::Error)]
#[error("du printed no size: {text:?}")]
struct NoSizeError {
    text: String,
}

/// The install's backups folder, `backups` in the state folder.
pub(crate) fn backups_dir(site: &Site) -> PathBuf {
    site.state_dir().join("backups")
}

/// `scry backup`: backs up the install's stores, once scry is down, into a new folder of the
/// backups folder named for the UTC time, and returns its path. Postgres runs only while it is
/// dumped; ClickHouse stays stopped.
pub(crate) async fn backup(site: &Site) -> anyhow::Result<PathBuf> {
    ensure!(
        site.worktree().is_none(),
        Failure::new(
            "a worktree's stores are the dev stores, which take no backup",
            Next::run(ON_THE_INSTALL, "scry backup", ""),
        )
    );
    // Taking the lock already writes.
    DeletedSessions::check_format(&site.deleted_sessions_path())?;
    let lock = up::DownLock::take_stopped(site).await?;
    ensure!(!up::is_checking_deletions(site)?, UNSERVED);
    // Half-restored stores would make a backup that restores as a whole one.
    lock.refuse_unfinished_restore()?;
    ensure!(
        site.secrets_path().exists(),
        Failure::new(
            "scry never started here, so its stores hold nothing to back up",
            Next::start_scry(),
        )
    );
    // An upgraded binary can back up before its first start, which would add the new keys.
    Secrets::add_missing(&site.secrets_path())?;
    let secrets = Secrets::read(&site.secrets_path())?;
    files::write(site)?;
    docker::ensure_network().await?;
    let stores = site.stores();
    stores
        .run(&["up", "--detach", "--wait", "postgres"], &secrets)
        .await?;
    let taken = async {
        ensure!(read_note(site).await?.is_empty(), UNSERVED);
        take_backup(site, Kind::Asked).await
    }
    .await;
    // Left as `scry down` left it, whether or not the backup was taken; its failure comes first.
    let stopped = stores.run(&["stop", "postgres"], &secrets).await;
    let name = taken?;
    stopped?;
    Ok(backups_dir(site).join(name.to_string()))
}

/// The note a restore left on the database, which a state folder that didn't restore it doesn't know
/// of; empty when there is none. Postgres must be running.
pub(crate) async fn read_note(site: &Site) -> anyhow::Result<String> {
    const READ_NOTE: &str = "SELECT shobj_description(oid, 'pg_database') FROM pg_database \
                             WHERE datname = current_database()";
    let database = site.database();
    let psql = [
        "psql",
        "--username=scry",
        "--dbname",
        database.as_str(),
        "--tuples-only",
        "--no-align",
        "--command",
        READ_NOTE,
    ];
    let (mut reader, writer) = io::pipe().context("cannot open a pipe")?;
    site.stores()
        .exec(Part::Postgres, &psql, Stdio::null(), writer.into())
        .await
        .context("cannot read the note on the database")?;
    // `psql` has exited, and a note fits the pipe's buffer.
    let mut note = String::new();
    reader.read_to_string(&mut note)?;
    Ok(note.trim().to_owned())
}

/// Writes a backup of `kind` into a new folder of the backups folder, named for the UTC time and
/// `kind`, and returns its name. Postgres must be running and ClickHouse stopped. It waits for
/// any other backup to end, and first removes what a backup that didn't finish left. Fails before
/// writing anything when the backups folder's disk lacks the room [`ensure_room`] asks for; a
/// snapshot's hard links take none.
async fn take_backup(site: &Site, kind: Kind) -> anyhow::Result<BackupName> {
    let dir = backups_dir(site);
    files::create_private_dir(&dir)?;
    let _lock = lock_backups(site).await?;
    for partial in partials(&dir)? {
        files::remove_dir_if_exists(&dir.join(&partial))
            .at("cannot remove the unfinished backup", partial.as_ref())?;
    }
    let volume_bytes = match kind {
        Kind::Asked => measure_clickhouse_data(site).await?,
        Kind::PreMigration => {
            // Frees the older snapshots' room before the free space is read.
            prune_clickhouse_snapshots(site, &dir).await?;
            0
        }
    };
    let free_bytes =
        scry_agent::free_bytes_on(dir.clone())().at("cannot read the free space on", &dir)?;
    ensure_room(volume_bytes, free_bytes, &dir)?;

    #[expect(
        clippy::disallowed_methods,
        reason = "a backup is named for when it was taken"
    )]
    let name = BackupName::new(Utc::now(), kind);
    let done = dir.join(name.to_string());
    ensure!(
        !done.exists(),
        Failure::of(
            BackupExistsError { path: done },
            Next::run("wait a second, then run ", "scry backup", " again"),
        )
    );
    let partial = dir.join(name.partial());
    files::create_new_private_dir(&partial)?;
    if let Err(error) = write_backup(site, name, &partial).await {
        if let Err(removing) = files::remove_dir_if_exists(&partial) {
            tracing::warn!(
                folder = %partial.display(),
                error = %format_args!("{removing:#}"),
                "cannot remove the unfinished backup"
            );
        }
        return Err(error);
    }
    fs::rename(&partial, &done).at("cannot rename the backup to", &done)?;
    files::sync_dir(&dir)?;
    Ok(name)
}

/// The size of ClickHouse's data volume without its snapshots, which `scry backup` copies whole,
/// from `du` in a one-off `clickhouse-files` container.
async fn measure_clickhouse_data(site: &Site) -> anyhow::Result<u64> {
    let (mut reader, writer) = io::pipe().context("cannot open a pipe")?;
    site.stores()
        .run_clickhouse_files(
            "du",
            &[
                "-sk",
                &format!("--exclude={CLICKHOUSE_SNAPSHOTS}"),
                CLICKHOUSE_DATA,
            ],
            Stdio::null(),
            writer.into(),
            ComposeLimit::Step,
        )
        .await
        .context("cannot measure ClickHouse's data")?;
    // The command dropped its end of the pipe once `du` exited, and its one line fits the pipe's
    // buffer, so this read ends at once.
    let mut text = String::new();
    reader
        .read_to_string(&mut text)
        .context("cannot read the size of ClickHouse's data")?;
    parse_du(&text).ok_or_else(|| Failure::of(NoSizeError { text }, Next::look_at_scry()).into())
}

/// The bytes of `du -sk`'s one line, `<KiB>\t<path>`.
fn parse_du(text: &str) -> Option<u64> {
    let kib: u64 = text.split_whitespace().next()?.parse().ok()?;
    Some(kib.saturating_mul(1024))
}

/// That the disk of `path`, the backups folder, has `free_bytes` free and a backup needs
/// `needed_tenths` tenths of a GiB.
#[derive(Debug, thiserror::Error)]
#[error(
    "a backup needs at least {}.{} GiB of free space in {}, which has {}: free some space, or \
     delete backups there you no longer need",
    needed_tenths / 10, needed_tenths % 10, path.display(), InGib(*free_bytes)
)]
struct NoRoomError {
    needed_tenths: u64,
    free_bytes: u64,
    path: PathBuf,
}

/// Refuses a backup of a ClickHouse volume of `volume_bytes`, and [`ROOM_MARGIN_TENTHS`] more,
/// into `dir`, whose disk has `free_bytes` free, unless ClickHouse's disk reserve
/// ([`CLICKHOUSE_DISK_RESERVE_BYTES`]) stays free after it: a backup that fills the disk fails
/// partway, and on a disk the stores share it would leave ClickHouse unable to store anything.
fn ensure_room(volume_bytes: u64, free_bytes: u64, dir: &Path) -> anyhow::Result<()> {
    let needed_bytes = volume_bytes
        .saturating_add(volume_bytes / 10 * ROOM_MARGIN_TENTHS)
        .saturating_add(CLICKHOUSE_DISK_RESERVE_BYTES);
    // Rounded up, unlike the free space, so a shortfall under a tenth of a GiB still reads as one.
    let needed_tenths = needed_bytes.saturating_mul(10).div_ceil(1 << 30);
    ensure!(
        free_bytes >= needed_bytes,
        Failure::of(
            NoRoomError {
                needed_tenths,
                free_bytes,
                path: dir.to_owned(),
            },
            Next::run("once there is room, run ", "scry backup", " again"),
        )
    );
    Ok(())
}

/// A byte count, shown in GiB to a tenth, rounded down.
pub(crate) struct InGib(pub(crate) u64);

impl fmt::Display for InGib {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let tenths = self.0.saturating_mul(10) >> 30;
        write!(f, "{}.{} GiB", tenths / 10, tenths % 10)
    }
}

/// The backups folder's size, and how many finished backups it holds.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct BackupsSize {
    pub(crate) bytes: u64,
    pub(crate) count: usize,
}

impl BackupsSize {
    /// The bytes in `site`'s backups folder and the finished backups it holds; zero of each when
    /// scry never took one.
    pub(crate) fn measure(site: &Site) -> anyhow::Result<Self> {
        let dir = backups_dir(site);
        if !dir.exists() {
            return Ok(Self { bytes: 0, count: 0 });
        }
        Ok(Self {
            bytes: folder_bytes(&dir)?,
            count: backup_names(&dir)?.len(),
        })
    }
}

/// The bytes of the files under `folder`, at any depth; symbolic links count as themselves.
fn folder_bytes(folder: &Path) -> anyhow::Result<u64> {
    let mut bytes = 0_u64;
    for entry in fs::read_dir(folder).at("cannot read", folder)? {
        let entry = entry.at("cannot read", folder)?;
        let metadata = fs::symlink_metadata(entry.path()).at("cannot read", &entry.path())?;
        bytes = bytes.saturating_add(if metadata.is_dir() {
            folder_bytes(&entry.path())?
        } else {
            metadata.len()
        });
    }
    Ok(bytes)
}

/// Takes the exclusive lock on [`BACKUP_LOCK`], waiting while another backup holds it.
pub(crate) async fn lock_backups(site: &Site) -> anyhow::Result<File> {
    let path = site.run_dir().join(BACKUP_LOCK);
    let lock = files::open_lock(&path)?;
    files::lock_exclusive(&lock, "waiting for another backup to end")
        .await
        .at("cannot lock", &path)?;
    Ok(lock)
}

/// The folders in `dir` that a backup was writing when it stopped.
fn partials(dir: &Path) -> anyhow::Result<Vec<String>> {
    Ok(entry_names(dir)?
        .into_iter()
        .filter(|name| {
            name.strip_suffix(PARTIAL)
                .is_some_and(|name| name.parse::<BackupName>().is_ok())
        })
        .collect())
}

/// Writes backup `name` into `folder`, which exists: Postgres's dump, `secrets.env` and, unless
/// ClickHouse's snapshots hold its files, the archive of its data folder, then its manifest, so a
/// backup that has one is whole on disk.
async fn write_backup(site: &Site, name: BackupName, folder: &Path) -> anyhow::Result<()> {
    let stores = site.stores();
    let database = site.database();
    let mut files = BTreeMap::new();
    let pg_dump = [
        "pg_dump",
        "--username",
        "scry",
        "--dbname",
        database.as_str(),
        "--format",
        "custom",
    ];
    let dump = save_output(&folder.join(POSTGRES_DUMP), |output| {
        stores.exec(Part::Postgres, &pg_dump, Stdio::null(), output)
    })
    .await
    .context("cannot dump Postgres")?;
    files.insert(POSTGRES_DUMP.to_owned(), dump);

    // A copy of ClickHouse's files is whole only while no server writes them, so the caller stops
    // it. `BACKUP` and `RESTORE` would renumber its parts, and core rows name raw rows by block
    // number.
    match name.kind {
        Kind::Asked => archive_clickhouse(site, &folder.join(CLICKHOUSE_TAR))
            .await
            .map(|archive| {
                files.insert(CLICKHOUSE_TAR.to_owned(), archive);
            }),
        Kind::PreMigration => run_clickhouse_snapshot(site, "take", &[name.to_string()]).await,
    }
    .context("cannot copy ClickHouse's data")?;

    Secrets::copy_store_passwords(&site.secrets_path(), &folder.join(SECRETS), None)?;
    files.insert(
        SECRETS.to_owned(),
        SavedFile::copy(File::open(folder.join(SECRETS))?, io::sink())?,
    );
    let list = site.deleted_sessions()?;
    let manifest = Manifest {
        format: Some(1),
        last_deletion: list.listed().last_number(),
        deletion_list: deletion_list::describe(site, &list)?,
        files,
    };
    let path = folder.join(MANIFEST);
    let mut file = create_private_file(&path)?;
    serde_json::to_writer(&mut file, &manifest)
        .map_err(anyhow::Error::from)
        .and_then(|()| Ok(file.sync_all()?))
        .at("cannot write", &path)?;
    files::sync_dir(folder)
}

/// Runs `print`, whose command prints to the `Stdio` it is given, into a new file at `path` that
/// only the user reads, and syncs it. Hashed on its way, so a backup reads no file twice while scry
/// is down.
async fn save_output<Printing>(
    path: &Path,
    print: impl FnOnce(Stdio) -> Printing,
) -> anyhow::Result<SavedFile>
where
    Printing: Future<Output = anyhow::Result<()>>,
{
    let file = create_private_file(path)?;
    let (reader, writer) = io::pipe().context("cannot open a pipe")?;
    let saving = tokio::task::spawn_blocking(move || {
        let saved = SavedFile::copy(reader, &file)?;
        file.sync_all()?;
        Ok::<_, io::Error>(saved)
    });
    // The command holds the pipe's only other end, so its exit ends the copy.
    print(writer.into()).await?;
    saving.await?.at("cannot write", path)
}

/// Writes ClickHouse's data folder, without its snapshots, to a new tar archive at `path`.
async fn archive_clickhouse(site: &Site, path: &Path) -> anyhow::Result<SavedFile> {
    let stores = site.stores();
    let without_snapshots = format!("--exclude=./{CLICKHOUSE_SNAPSHOTS}");
    let tar = ["-C", CLICKHOUSE_DATA, &without_snapshots, "-cf", "-", "."];
    save_output(path, |output| {
        stores.run_clickhouse_files("tar", &tar, Stdio::null(), output, ComposeLimit::Unbounded)
    })
    .await
}

/// Frees the room of each ClickHouse snapshot whose folder in the backups folder was deleted since
/// the last start.
pub(crate) async fn free_deleted_snapshots(site: &Site) -> anyhow::Result<()> {
    let dir = backups_dir(site);
    files::create_private_dir(&dir)?;
    let _lock = lock_backups(site).await?;
    prune_clickhouse_snapshots(site, &dir).await
}

/// Deletes each of ClickHouse's snapshots that no finished backup in `dir`, the backups folder,
/// names, but the one a restore keeps of what it replaced. ClickHouse may run: it never reads them.
pub(crate) async fn prune_clickhouse_snapshots(site: &Site, dir: &Path) -> anyhow::Result<()> {
    let kept: Vec<String> = backup_names(dir)?
        .iter()
        .map(BackupName::to_string)
        .chain(restore::kept_snapshot(site).map(str::to_owned))
        .collect();
    run_clickhouse_snapshot(site, "prune", &kept)
        .await
        .context("cannot delete ClickHouse's old snapshots")
}

/// Runs [`CLICKHOUSE_SNAPSHOT`]'s `command` for the snapshots `names` in a one-off
/// `clickhouse-files` container.
pub(crate) async fn run_clickhouse_snapshot(
    site: &Site,
    command: &str,
    names: &[String],
) -> anyhow::Result<()> {
    let command: Vec<&str> = [
        "-c",
        CLICKHOUSE_SNAPSHOT,
        "clickhouse-snapshot",
        command,
        CLICKHOUSE_DATA,
    ]
    .into_iter()
    .chain(names.iter().map(String::as_str))
    .collect();
    site.stores()
        .run_clickhouse_files(
            "bash",
            &command,
            Stdio::null(),
            Stdio::inherit(),
            ComposeLimit::Unbounded,
        )
        .await
}

/// Creates the file at `path`, which must not exist, readable only by the user.
fn create_private_file(path: &Path) -> anyhow::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .at("cannot create", path)
}

/// Prunes the older pre-migration snapshots, then takes one and names it in the run folder's
/// [`MIGRATING`] mark with the raw tables' fingerprint, unless the start before this one died while
/// migrating after a snapshot that lists each of `pending`, and no raw row came since: that
/// snapshot holds the stores from before them, and a restart loop would otherwise prune it.
/// ClickHouse must be running; a snapshot stops it before dumping Postgres and linking its files,
/// and starts it again after. Fails, with ClickHouse stopped, when the backups folder's disk
/// lacks the room for it.
pub(crate) async fn snapshot_before_migrating(
    site: &Site,
    secrets: &Secrets,
    clickhouse: &ClickHouse,
    pending: &[PendingMigration],
) -> anyhow::Result<()> {
    // A restart leaves the last start's collector running, and rows it still holds would move
    // the fingerprint of a start that only failed; `up` starts it again after migrating.
    site.collector()
        .run(&["--profile", "collector", "stop", "collector"], secrets)
        .await?;
    // Read while ClickHouse runs, just before the snapshot stops it.
    let fingerprint = read_raw_fingerprint(clickhouse).await?;
    snapshot_unless_interrupted(site, pending, fingerprint, || async {
        // Its files are copied cold; a failed snapshot fails `up` and leaves ClickHouse stopped.
        let stores = site.stores();
        stores.run(&["stop", "clickhouse"], secrets).await?;
        let name = take_backup(site, Kind::PreMigration).await?;
        stores
            .run(&["up", "--detach", "--wait", "clickhouse"], secrets)
            .await?;
        Ok(name)
    })
    .await
}

/// The raw tables' fingerprint: the sum of each raw table's head, its active parts' highest
/// `max_block_number`. Every insert into a raw table raises it, so it tells a start that follows a
/// failed one from one that follows a scry that ran and took in data.
async fn read_raw_fingerprint(clickhouse: &ClickHouse) -> anyhow::Result<u64> {
    let heads = clickhouse.read_heads().await?;
    Ok(RawTable::ALL
        .iter()
        .filter_map(|&table| heads.get(SourceTable::Raw(table))?.block_max)
        .sum())
}

/// [`snapshot_before_migrating`] with the raw tables' `fingerprint` read, taking the snapshot
/// with `take`, which returns its name.
async fn snapshot_unless_interrupted<Taken>(
    site: &Site,
    pending: &[PendingMigration],
    fingerprint: u64,
    take: impl FnOnce() -> Taken,
) -> anyhow::Result<()>
where
    Taken: Future<Output = anyhow::Result<BackupName>>,
{
    let dir = backups_dir(site);
    let mark = site.run_dir().join(MIGRATING);
    if let Some(snapshot) = interrupted_snapshot(&mark, &dir, pending, fingerprint)? {
        tracing::info!(
            folder = %snapshot.display(),
            "the start before this one died while migrating, after this snapshot"
        );
        return Ok(());
    }
    files::create_private_dir(&dir)?;
    prune(&dir)?;
    let name = take().await?;
    let snapshot = dir.join(name.to_string());
    let listed = snapshot.join(PENDING);
    fs::write(&listed, pending_list(pending)).at("cannot write", &listed)?;
    let marked = MigratingMark {
        snapshot: name,
        fingerprint,
    };
    fs::write(&mark, marked.to_string()).at("cannot write", &mark)?;
    tracing::info!(folder = %snapshot.display(), "took a snapshot before migrating");
    Ok(())
}

/// Runs `migrations`, the start's migrations and the record of its install id, then removes the
/// run folder's [`MIGRATING`] mark once they all ran, so the next pending migration takes a new
/// snapshot. A failure keeps the mark for the start that follows.
pub(crate) async fn while_migrating<T>(
    site: &Site,
    migrations: impl Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    let migrated = migrations.await?;
    clear_migrating(site)?;
    Ok(migrated)
}

/// Removes the run folder's [`MIGRATING`] mark: the start's migrations all ran, or a restore
/// replaced the stores the snapshot it names came from.
pub(crate) fn clear_migrating(site: &Site) -> anyhow::Result<()> {
    files::remove_file_if_exists(&site.run_dir().join(MIGRATING))
}

/// The text of a snapshot's [`PENDING`] file: one migration per line.
fn pending_list(pending: &[PendingMigration]) -> String {
    pending.iter().fold(String::new(), |mut text, migration| {
        writeln!(text, "{migration}").expect("writing to a String cannot fail");
        text
    })
}

/// The snapshot in `dir` that the [`MIGRATING`] mark at `mark` names, when its list holds each of
/// `pending` and the mark records `fingerprint`, the raw tables' fingerprint now. `None` when no
/// start died while migrating, raw rows came since the snapshot (scry ran in between, as an
/// older binary does after going back without a restore), or the snapshot the mark names lacks a
/// list or is gone.
fn interrupted_snapshot(
    mark: &Path,
    dir: &Path,
    pending: &[PendingMigration],
    fingerprint: u64,
) -> anyhow::Result<Option<PathBuf>> {
    let marked = match fs::read_to_string(mark) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        read => read.at("cannot read", mark)?,
    };
    // A mark that names no backup, or records no fingerprint, can vouch for none, so a new
    // snapshot is taken.
    let Ok(MigratingMark {
        snapshot,
        fingerprint: recorded,
    }) = marked.parse()
    else {
        return Ok(None);
    };
    if recorded != fingerprint {
        return Ok(None);
    }
    let folder = dir.join(snapshot.to_string());
    let listed = folder.join(PENDING);
    let text = match fs::read_to_string(&listed) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        read => read.at("cannot read", &listed)?,
    };
    let recorded: BTreeSet<&str> = text.lines().collect();
    let is_covered = pending
        .iter()
        .all(|migration| recorded.contains(migration.to_string().as_str()));
    Ok(is_covered.then_some(folder))
}

/// Deletes the pre-migration snapshots in `dir` that [`pruned`] names, before a new one is taken,
/// so the disk never holds more than [`PRE_MIGRATION_KEPT`] of them.
fn prune(dir: &Path) -> anyhow::Result<()> {
    for name in pruned(backup_names(dir)?) {
        let path = dir.join(name.to_string());
        fs::remove_dir_all(&path).at("cannot delete", &path)?;
    }
    Ok(())
}

/// The pre-migration snapshots among `names` that pruning deletes: all but the newest
/// [`PRE_MIGRATION_KEPT`] less one, which leaves room for the snapshot about to be taken.
fn pruned(mut names: Vec<BackupName>) -> Vec<BackupName> {
    names.retain(|name| name.is_pre_migration());
    names.sort_unstable();
    let pruned_count = names.len().saturating_sub(PRE_MIGRATION_KEPT - 1);
    names.truncate(pruned_count);
    names
}

/// The names of the finished backups in `dir`.
pub(crate) fn backup_names(dir: &Path) -> anyhow::Result<Vec<BackupName>> {
    Ok(entry_names(dir)?
        .iter()
        .filter_map(|name| name.parse().ok())
        .collect())
}

/// The folders of the backups someone took with `scry backup`, oldest first; none when the folder
/// of backups doesn't exist.
pub(crate) fn asked_folders(site: &Site) -> anyhow::Result<Vec<PathBuf>> {
    let dir = backups_dir(site);
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut names = backup_names(&dir)?;
    names.retain(|name| !name.is_pre_migration());
    names.sort_unstable();
    Ok(names
        .into_iter()
        .map(|name| dir.join(name.to_string()))
        .collect())
}

fn entry_names(dir: &Path) -> anyhow::Result<Vec<String>> {
    fs::read_dir(dir)
        .at("cannot read", dir)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<io::Result<Vec<String>>>()
        .at("cannot read", dir)
}

/// Whether `folder` holds a whole backup of `kind`: the dump, `secrets.env` and, unless
/// ClickHouse's snapshots hold its files, the archive.
pub(crate) fn is_whole(folder: &Path, kind: Kind) -> bool {
    fs::symlink_metadata(folder).is_ok_and(|entry| entry.is_dir())
        && backup_files(kind)
            .iter()
            .all(|file| fs::symlink_metadata(folder.join(file)).is_ok_and(|entry| entry.is_file()))
}

fn backup_files(kind: Kind) -> &'static [&'static str] {
    match kind {
        Kind::Asked => &[POSTGRES_DUMP, SECRETS, CLICKHOUSE_TAR],
        Kind::PreMigration => &[POSTGRES_DUMP, SECRETS],
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use tempfile::tempdir;

    use chrono::NaiveDate;

    use super::*;
    use crate::config::Config;

    /// The Unix second of `year`'s first second, UTC.
    fn first_second_of(year: i32) -> i64 {
        NaiveDate::from_ymd_opt(year, 1, 1)
            .and_then(|day| day.and_hms_opt(0, 0, 0))
            .expect("a valid date")
            .and_utc()
            .timestamp()
    }

    proptest! {
        // A backup's name comes from the command line: it parses to a name or an error.
        #[test]
        fn backup_name_parse_never_panics(text in any::<String>()) {
            drop(text.parse::<BackupName>());
        }

        // `du`'s output comes from another program: it reads as a size or as none.
        #[test]
        fn parse_du_never_panics(text in any::<String>()) {
            let _ = parse_du(&text);
        }

        // The migrating mark is a file anything may have written: it parses to a mark or an error.
        #[test]
        fn migrating_mark_parse_never_panics(text in any::<String>()) {
            drop(text.parse::<MigratingMark>());
        }

        // Every second a four-digit year holds names a backup of either kind that parses back.
        #[test]
        fn a_backup_name_parses_as_it_prints(
            second in first_second_of(0)..first_second_of(10_000),
            is_pre_migration in any::<bool>(),
        ) {
            let time = DateTime::from_timestamp(second, 0).expect("in chrono's range");
            let kind = if is_pre_migration { Kind::PreMigration } else { Kind::Asked };
            let name = BackupName::new(time, kind);
            prop_assert_eq!(name.to_string().parse::<BackupName>().ok(), Some(name));
        }
    }

    #[test]
    fn a_backup_name_is_its_utc_time_and_kind() {
        for accepted in [
            "20261109030836",
            "20261109030836-pre-migration",
            "20240229235959",
        ] {
            let name: BackupName = accepted.parse().expect(accepted);
            assert_eq!(name.to_string(), accepted);
        }
        for rejected in [
            "",
            "a'b",
            "2026110903083",
            "202611090308361",
            "+2026110903083",
            "20261109030836.partial",
            "20261109030836-pre-migration.partial",
            "20261109030836-pre-migration-pre-migration",
            "20261332030836",
            "20230229000000",
            "../20261109030836",
            "20261109030836/",
            " 20261109030836",
            "-pre-migration",
        ] {
            assert!(rejected.parse::<BackupName>().is_err(), "{rejected:?}");
        }
        let taken = DateTime::parse_from_rfc3339("2026-11-09T03:08:36.9Z")
            .expect("valid")
            .to_utc();
        let name = BackupName::new(taken, Kind::PreMigration);
        assert_eq!(name.to_string(), "20261109030836-pre-migration");
        assert_eq!(name.partial(), "20261109030836-pre-migration.partial");
        assert_eq!(
            name.to_string().parse::<BackupName>().expect("parses"),
            name
        );
    }

    #[test]
    fn pruning_before_a_snapshot_keeps_the_newest_one_and_every_asked_backup() {
        let names = [
            "20261109010000-pre-migration",
            "20261108000000",
            "20261109030000-pre-migration",
            "20261109020000-pre-migration",
        ]
        .map(|name| name.parse::<BackupName>().expect(name));
        assert_eq!(pruned(names.to_vec()), [names[0], names[3]]);
        assert_eq!(pruned(names[..3].to_vec()), [names[0]]);
        assert_eq!(pruned(names[1..3].to_vec()), []);
    }

    #[test]
    fn a_backup_is_refused_unless_the_volume_a_tenth_more_and_clickhouses_reserve_fit() {
        let dir = Path::new("/backups");
        let gib = 1_u64 << 30;
        let reserve = CLICKHOUSE_DISK_RESERVE_BYTES;
        assert!(ensure_room(10 * gib, 11 * gib + reserve, dir).is_ok());
        assert!(ensure_room(0, reserve, dir).is_ok());
        assert!(
            ensure_room(0, reserve - 1, dir).is_err(),
            "an empty volume still keeps the reserve"
        );
        let refused =
            ensure_room(10 * gib, 11 * gib + reserve - 1, dir).expect_err("short by a byte");
        assert_eq!(
            refused.to_string(),
            "a backup needs at least 16.0 GiB of free space in /backups, which has 15.9 GiB: \
             free some space, or delete backups there you no longer need"
        );
        // A shortfall under a tenth of a GiB still shows more needed than free.
        let refused = ensure_room(10 * gib + 1, 11 * gib + reserve, dir).expect_err("short");
        assert!(
            refused.to_string().starts_with(
                "a backup needs at least 16.1 GiB of free space in /backups, which has 16.0 GiB"
            ),
            "{refused}"
        );
    }

    #[test]
    fn du_reads_as_bytes() {
        assert_eq!(parse_du("13631488\t/var/lib/clickhouse\n"), Some(13 << 30));
        assert_eq!(parse_du(""), None);
        assert_eq!(parse_du("du: cannot read\n"), None);
    }

    #[test]
    fn a_folder_measures_as_the_bytes_of_every_file_under_it() {
        let dir = tempdir().expect("a temporary folder");
        let folder = dir.path().join("20261109010000-pre-migration");
        fs::create_dir_all(folder.join("nested")).expect("creates");
        fs::write(folder.join(CLICKHOUSE_TAR), [0_u8; 100]).expect("writes");
        fs::write(folder.join("nested").join("x"), [0_u8; 20]).expect("writes");
        fs::write(dir.path().join("loose"), [0_u8; 3]).expect("writes");
        assert_eq!(folder_bytes(dir.path()).expect("measures"), 123);
    }

    #[test]
    fn only_the_folders_of_unfinished_backups_are_left_over() {
        let dir = tempdir().expect("tempdir");
        for name in [
            "20261109010000.partial",
            "20261109020000-pre-migration.partial",
            "20261109030000",
            "notes.partial",
        ] {
            fs::create_dir(dir.path().join(name)).expect("creates");
        }
        let mut left = partials(dir.path()).expect("lists");
        left.sort_unstable();
        assert_eq!(
            left,
            [
                "20261109010000.partial",
                "20261109020000-pre-migration.partial"
            ]
        );
    }

    #[test]
    fn only_a_start_after_one_that_died_while_migrating_reuses_its_snapshot() {
        const FINGERPRINT: u64 = 42;
        let dir = tempdir().expect("tempdir");
        let site = Site::new(None, Config::default(), dir.path().to_owned());
        let backups = backups_dir(&site);
        let mark = site.run_dir().join(MIGRATING);
        let migration = |owner: &str, name: &str| PendingMigration {
            owner: owner.parse().expect("valid id"),
            name: name.into(),
        };
        let failed_start = [
            migration("postgres", "20261109000000_failed"),
            migration("core", "20261109000000_failed"),
        ];
        let added = migration("core", "20261110000000_added");
        let rerun = &failed_start[1..];
        let snapshot = |name: &str, listed: Option<&[PendingMigration]>| {
            let folder = backups.join(name);
            fs::create_dir_all(&folder).expect("creates");
            if let Some(listed) = listed {
                fs::write(folder.join(PENDING), pending_list(listed)).expect("writes");
            }
            folder
        };
        let reused = |pending: &[PendingMigration]| {
            interrupted_snapshot(&mark, &backups, pending, FINGERPRINT).expect("reads")
        };
        let marked = |name: &str, fingerprint: u64| {
            let snapshot = name.parse().expect(name);
            MigratingMark {
                snapshot,
                fingerprint,
            }
            .to_string()
        };
        let taken = snapshot("20261109020000-pre-migration", Some(&failed_start));

        // A start that finished migrating, or a restore, left no mark: the next pending migration
        // takes a new snapshot, though the newest lists it, as after going back to an older
        // binary and upgrading again.
        assert_eq!(reused(&failed_start), None, "no mark");

        // A start died while migrating after its snapshot, as after the Postgres migration.
        fs::write(&mark, marked("20261109020000-pre-migration", FINGERPRINT)).expect("marks");
        assert_eq!(reused(&failed_start), Some(taken.clone()));
        assert_eq!(reused(rerun), Some(taken));
        // A newer binary adds a migration the snapshot doesn't predate.
        assert_eq!(reused(&[rerun[0].clone(), added]), None);

        // A mark of other raw tables than now's, as after an older binary that doesn't clear it
        // ran meanwhile; one without a fingerprint; one naming a snapshot without its list, a
        // deleted one, or no backup.
        snapshot("20261109050000-pre-migration", None);
        for text in [
            marked("20261109020000-pre-migration", FINGERPRINT - 1),
            "20261109020000-pre-migration\n".to_owned(),
            "20261109020000-pre-migration\nnotes\n".to_owned(),
            marked("20261109050000-pre-migration", FINGERPRINT),
            marked("20261109060000-pre-migration", FINGERPRINT),
            "notes\n42\n".to_owned(),
        ] {
            fs::write(&mark, &text).expect("marks");
            assert_eq!(reused(rerun), None, "{text:?}");
        }
    }

    #[tokio::test]
    async fn a_restart_loop_keeps_its_snapshot_until_the_migrations_ran_or_raw_rows_came() {
        let dir = tempdir().expect("tempdir");
        let site = Site::new(None, Config::default(), dir.path().to_owned());
        let backups = backups_dir(&site);
        let pending = [PendingMigration {
            owner: "core".parse().expect("valid id"),
            name: "20261110000000_added".into(),
        }];
        let name = |time: &str| {
            format!("{time}-pre-migration")
                .parse::<BackupName>()
                .expect(time)
        };
        // One start's snapshot step at `time`, with the raw tables at `fingerprint`: the snapshot
        // it took, `None` when it reused the one before.
        let start = async |time: &str, fingerprint: u64| {
            let mut took = None;
            snapshot_unless_interrupted(&site, &pending, fingerprint, || async {
                let taken = name(time);
                fs::create_dir_all(backups.join(taken.to_string()))?;
                took = Some(taken);
                Ok(taken)
            })
            .await
            .expect("snapshots");
            took
        };

        let first = name("20261110010000");
        assert_eq!(start("20261110010000", 10).await, Some(first));
        // Its migration fails, and systemd starts it again and again.
        assert_eq!(start("20261110020000", 10).await, None);
        assert_eq!(start("20261110030000", 10).await, None);
        assert_eq!(backup_names(&backups).expect("lists"), [first]);

        // An older binary that leaves the mark ran meanwhile and wrote raw rows.
        let fresh = name("20261110040000");
        assert_eq!(start("20261110040000", 11).await, Some(fresh));
        let failed: anyhow::Result<()> =
            while_migrating(&site, async { anyhow::bail!("a migration fails") }).await;
        assert!(failed.is_err());
        assert_eq!(start("20261110050000", 11).await, None, "still marked");

        // Once the migrations all ran, the next pending migration takes a new snapshot.
        let migrated = while_migrating(&site, async { Ok(7) }).await;
        assert_eq!(migrated.expect("migrates"), 7);
        let next = name("20261110060000");
        assert_eq!(start("20261110060000", 11).await, Some(next));
        let mut kept = backup_names(&backups).expect("lists");
        kept.sort_unstable();
        assert_eq!(kept, [fresh, next], "the oldest is pruned");
    }

    #[test]
    fn a_whole_backup_holds_the_dump_and_secrets_and_an_asked_one_clickhouses_archive() {
        let dir = tempdir().expect("tempdir");
        let folder = dir.path();
        let files = [POSTGRES_DUMP, CLICKHOUSE_TAR, SECRETS].map(|file| folder.join(file));
        for file in &files {
            fs::write(file, "").expect("writes");
        }
        assert!(is_whole(folder, Kind::Asked));
        for file in &files {
            fs::remove_file(file).expect("removes");
            assert!(
                !is_whole(folder, Kind::Asked),
                "{} is missing",
                file.display()
            );
            assert_eq!(
                is_whole(folder, Kind::PreMigration),
                file.ends_with(CLICKHOUSE_TAR),
                "{} is missing",
                file.display()
            );
            fs::write(file, "").expect("writes");
        }
    }

    // The script runs in ClickHouse's Linux image, whose `cp` and `xargs` macOS's differ from.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_missing_undo_snapshot_leaves_the_working_stores_alone() {
        let dir = tempdir().unwrap();
        let data = dir.path();
        let part = data.join("part");
        fs::write(&part, "kept").unwrap();
        let status = std::process::Command::new("bash")
            .args(["-c", CLICKHOUSE_SNAPSHOT, "snapshot", "restore"])
            .arg(data)
            .arg("before-restore")
            .status()
            .unwrap();
        assert!(!status.success());
        assert_eq!(fs::read_to_string(part).unwrap(), "kept");
    }

    #[test]
    fn a_snapshot_links_the_parts_and_restores_what_clickhouse_wrote_over_or_deleted() {
        use std::os::unix::fs::MetadataExt as _;

        const PART: &str = "store/0a1/0a1b/all_1_1_0";
        const PART_FILE: &str = "store/0a1/0a1b/all_1_1_0/a.bin";
        const PROJECTION_FILE: &str = "store/0a1/0a1b/all_1_1_0/p.proj/a.bin";
        const LOG: &str = "store/0a1/0a1b/deduplication_logs/deduplication_log_1.txt";
        const TABLE: &str = "metadata/scry/a table.sql";

        let dir = tempdir().expect("tempdir");
        let data = dir.path();
        let runs = |command: &str, names: &[&str]| {
            std::process::Command::new("bash")
                .args(["-c", CLICKHOUSE_SNAPSHOT, "clickhouse-snapshot", command])
                .arg(data)
                .args(names)
                .status()
                .expect("runs bash")
                .success()
        };
        let write = |file: &str, text: &str| {
            let path = data.join(file);
            fs::create_dir_all(path.parent().expect("in a folder")).expect("creates");
            fs::write(path, text).expect("writes");
        };
        let read = |file: &str| fs::read_to_string(data.join(file)).expect(file);
        let inode = |file: &str| fs::metadata(data.join(file)).expect(file).ino();
        let before = [PART_FILE, PROJECTION_FILE, LOG, TABLE, "status", ".hidden"];
        for file in before {
            write(file, file);
        }

        assert!(runs("prune", &[]), "there is no snapshot yet");
        assert!(runs("take", &["first"]));
        for file in before {
            let copied = format!("{CLICKHOUSE_SNAPSHOTS}/first/{file}");
            assert_eq!(read(&copied), file);
            assert_eq!(
                inode(&copied) == inode(file),
                file.starts_with(PART),
                "{file}"
            );
        }

        // ClickHouse appends to its log in place, replaces the table's definition, merges the
        // part away and writes a new one.
        write(LOG, "a later block");
        write(TABLE, "a migrated table");
        fs::remove_dir_all(data.join(PART)).expect("deletes the part");
        write("store/0a1/0a1b/all_1_2_1/a.bin", "a merged part");
        for _ in 0..2 {
            assert!(runs("restore", &["first"]));
            for file in before {
                assert_eq!(read(file), file);
            }
            assert!(!data.join("store/0a1/0a1b/all_1_2_1").exists());
            // The snapshot takes another restore after ClickHouse ran on the restored files.
            write(LOG, "a block after the restore");
        }

        assert!(runs("take", &["second"]));
        assert!(
            !data.join("scry-snapshots/second/scry-snapshots").exists(),
            "a snapshot holds no other"
        );
        // A folder where the copy puts the file `status` fails it.
        fs::create_dir_all(data.join("scry-snapshots/failed.partial/status")).expect("creates");
        assert!(!runs("take", &["failed"]));
        assert!(!data.join("scry-snapshots/failed").exists());
        assert!(runs("prune", &["20261109030836", "second"]));
        assert_eq!(
            entry_names(&data.join(CLICKHOUSE_SNAPSHOTS)).expect("lists"),
            ["second"]
        );
    }
}
