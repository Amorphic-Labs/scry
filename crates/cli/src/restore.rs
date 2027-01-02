//! `scry restore`: puts a backup's two stores in place of the install's. It reads the whole backup
//! before it touches anything, and keeps what it replaces, ClickHouse's files as a snapshot in the
//! data volume and Postgres's database under another name, until scry has started on the restored
//! stores. Until then `scry restore --undo` puts that back.

use std::fmt;
use std::fs::{self, File};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, bail, ensure};
use chrono::{DateTime, Utc};
use scry_pipeline::DeletedSessions;
use scry_store::Postgres;
use serde::Serialize;

use crate::backup::{
    self, BackupName, CLICKHOUSE_DATA, CLICKHOUSE_SNAPSHOTS, CLICKHOUSE_TAR, InGib, Kind, Manifest,
    POSTGRES_DUMP, ROOM_MARGIN_TENTHS, SECRETS, SavedFile, run_clickhouse_snapshot,
};
use crate::deletion_list::Restored;
use crate::docker::{self, ComposeLimit, Part, Volume};
use crate::files::{self, CLICKHOUSE_DISK_RESERVE_BYTES};
use crate::secrets::Secrets;
use crate::site::Site;
use crate::terminal::{AtPath as _, Failure, Next, ShellPath};
use crate::{deletion_list, status, stdin, up};

#[derive(Debug, thiserror::Error)]
enum RestoreError {
    #[error("{} holds no whole backup", .0.display())]
    NotWhole(PathBuf),
    #[error(
        "ClickHouse's data volume doesn't hold snapshot {0}, as after `scry down --delete-data`"
    )]
    SnapshotGone(BackupName),
    #[error(
        "the restore needs {} of free space where Docker keeps its volumes, which has {}; \
         nothing was changed", InGib(*needed), InGib(*free))]
    NoRoom { needed: u64, free: u64 },
    #[error(
        "recover the matching store passwords in {} before restoring this snapshot. Deleting \
         the ClickHouse volume would destroy the snapshot", .0.display())]
    SnapshotPasswords(PathBuf),
    #[error(
        "the backup is damaged, so nothing was changed: {name} holds {held} of its {bytes} bytes"
    )]
    WrongSize { name: String, held: u64, bytes: u64 },
    #[error(
        "the backup is damaged, so nothing was changed: {0} doesn't hold what the backup wrote to it"
    )]
    Damaged(String),
}

fn another_backup(site: &Site) -> Next {
    Next::run(
        "",
        format!("ls {}", ShellPath(&backup::backups_dir(site))),
        " lists the backups",
    )
}

/// A shell script that empties the folder `$0`, except for [`CLICKHOUSE_SNAPSHOTS`], then extracts
/// the tar archive on stdin into it, keeping each file's owner and mode.
const CLICKHOUSE_EXTRACT: &str = r#"find "$0" -mindepth 1 -maxdepth 1 ! -name scry-snapshots -exec rm -rf {} + && tar -C "$0" --same-owner --numeric-owner -xpf -"#;

/// The ClickHouse snapshot of the files a restore replaced, and the file in the run folder that says
/// one is kept, with Postgres's database aside once the restore came to it.
const BEFORE_RESTORE: &str = "before-restore";
/// Once cleanup starts, restoring either half of the old pair would mix two installs.
const DROP_REPLACED: &str = "drop-replaced";

/// What a restore of one backup does, found without changing anything.
#[derive(Debug, Serialize)]
pub(crate) struct RestorePlan {
    /// The backup's name.
    backup: String,
    /// When it was taken.
    taken_at: DateTime<Utc>,
    /// Whether the install holds stores, which the restore replaces and keeps until the next start.
    pub(crate) replaces_stores: bool,
    /// The sessions deleted here since the backup, which scry deletes from it again.
    sessions_deleted_since: usize,
    /// Whether this machine's list of deleted sessions may lack some deleted after the backup, so
    /// scry hides the restored sessions until a person confirms that those can come back.
    is_deletion_list_older: bool,
    /// The room the backup's files take beside what they replace, with ClickHouse's reserve.
    needed_bytes: u64,
    /// The free room on the disk that holds Docker's volumes; null when it can't be read.
    free_bytes: Option<u64>,
}

impl RestorePlan {
    /// Reads the whole of backup `name` and what the restore needs. Fails when the backup is
    /// missing a file, damaged, or larger than the free room, with nothing changed.
    pub(crate) async fn check(site: &Site, name: BackupName) -> anyhow::Result<Self> {
        ensure!(
            site.worktree().is_none(),
            Failure::new(
                "a worktree's stores are the dev stores, which take no restore",
                Next::run(crate::ON_THE_INSTALL, "scry restore <name>", "")
            )
        );
        let folder = folder_of(site, name);
        ensure!(
            backup::is_whole(&folder, name.kind),
            Failure::of(RestoreError::NotWhole(folder), another_backup(site))
        );
        let manifest = Manifest::read(&folder, name.kind)?;
        if let Some(manifest) = &manifest {
            check_files(&folder, manifest).await?;
        }
        check_dump(&folder).await?;
        let archive_bytes = match name.kind {
            Kind::Asked => check_archive(&folder).await?,
            // Its files are in the volume already.
            Kind::PreMigration => {
                ensure_clickhouse_snapshot(site, name).await?;
                0
            }
        };

        let needed_bytes = archive_bytes
            .saturating_add(archive_bytes / 10 * ROOM_MARGIN_TENTHS)
            .saturating_add(CLICKHOUSE_DISK_RESERVE_BYTES);
        let free_bytes = read_free_bytes().await;
        if let Some(free_bytes) = free_bytes {
            ensure!(
                free_bytes >= needed_bytes,
                Failure::of(
                    RestoreError::NoRoom {
                        needed: needed_bytes,
                        free: free_bytes
                    },
                    Next::run(
                        "once there is room, run ",
                        format!("scry restore {name} --dry-run"),
                        " again"
                    )
                )
            );
        }

        let taken_at = name.time.and_utc();
        let replaces_stores = check_stores(site, &folder, name.kind).await?;
        let list = site.deleted_sessions()?;
        let restored = restored(site, name, manifest.as_ref(), replaces_stores, &list)?;
        let is_covered = restored.is_covered_by(&list)?;
        let listed = list.listed().clone();
        // The clock can go back. Change numbers are comparable only on the same list.
        let sessions_deleted_since = match manifest.and_then(|manifest| manifest.deletion_list) {
            Some(backup) if list.holds(&backup.receipt)? => {
                listed.since(backup.receipt.last_number).count()
            }
            _ => listed
                .sessions()
                .filter(|deleted| deleted.deleted_at > taken_at)
                .count(),
        };
        Ok(Self {
            backup: name.to_string(),
            taken_at,
            replaces_stores,
            sessions_deleted_since,
            is_deletion_list_older: !is_covered,
            needed_bytes,
            free_bytes,
        })
    }
}

impl fmt::Display for RestorePlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            backup,
            taken_at,
            replaces_stores,
            sessions_deleted_since,
            is_deletion_list_older,
            needed_bytes,
            free_bytes,
        } = self;
        let taken_at = taken_at.format("%Y-%m-%d %H:%M UTC");
        writeln!(f, "Backup {backup}, taken {taken_at}, is whole.")?;
        if *replaces_stores {
            writeln!(
                f,
                "- Its sessions, settings and monitors replace those scry holds now. Telemetry \
                 recorded since then is lost; saved sessions are read again."
            )?;
        }
        if *is_deletion_list_older {
            writeln!(
                f,
                "- scry can't tell which sessions were deleted after {taken_at}, so it keeps all of \
                 them hidden until you run `scry purge confirm-list`. Then they come back, except \
                 those on this machine's list of deleted sessions. If the backup's machine has a \
                 newer list, copy it here first."
            )?;
        }
        if *sessions_deleted_since > 0 {
            let sessions = if *sessions_deleted_since == 1 {
                "session"
            } else {
                "sessions"
            };
            writeln!(
                f,
                "- {sessions_deleted_since} {sessions} deleted since will be deleted from it again."
            )?;
        }
        writeln!(
            f,
            "- The sign-in key, config.toml and the list of deleted sessions stay as they are."
        )?;
        if *sessions_deleted_since > 0 {
            let stalled = if *replaces_stores {
                "scry stays closed so you can undo the restore"
            } else {
                "scry doesn't open, and its service tries again in the background"
            };
            writeln!(
                f,
                "- On startup the web app and API wait for these deletions. If a purge fails or stalls, {stalled}."
            )?;
        }
        write!(f, "- It needs {} of free space", InGib(*needed_bytes))?;
        match free_bytes {
            Some(free_bytes) => writeln!(f, "; {} are free.", InGib(*free_bytes))?,
            None => writeln!(f, ". How much is free can't be read.")?,
        }
        if *replaces_stores {
            writeln!(
                f,
                "- What it replaces is kept until scry has started on the backup. Until then \
                 `scry restore --undo` puts it back."
            )?;
        }
        Ok(())
    }
}

/// Shows `plan` on `prompt`, and fails unless the answer read from `input` is `yes`.
pub(crate) fn confirm(
    plan: &RestorePlan,
    input: impl BufRead,
    prompt: impl Write,
) -> anyhow::Result<()> {
    stdin::confirm(
        plan,
        "restore it",
        Failure::new(
            "nothing restored: the answer wasn't `yes`",
            Next::run(
                "to check the plan, run ",
                "scry restore <name> --dry-run",
                "",
            ),
        ),
        input,
        prompt,
    )
}

/// Replaces the install's store data with backup `name`'s, under `scry down`'s lock, once scry is
/// down and `confirm` agrees to the plan; the stores are left stopped. The agent's host id and
/// cursors are deleted, so the next `scry up` reads every file again and sends what the backup
/// lacks; its spool, whose records are newer than any backup, stays, and so does the list of deleted
/// sessions, which the next start deletes from the restored stores again.
///
/// The backup's `secrets.env` goes in place first, since ClickHouse's price dictionaries hold the
/// Postgres feature role's password. ClickHouse's data folder is emptied, except for its
/// snapshots, and filled from the backup's archive or snapshot; Postgres's database is made anew
/// and `pg_restore` fills it. A mark in the run folder blocks startup until both are done and
/// older versions until the server answers. What both held is kept until [`drop_replaced`].
pub(crate) async fn restore(
    site: &Site,
    name: BackupName,
    confirm: impl FnOnce(&RestorePlan) -> anyhow::Result<()> + Send,
) -> anyhow::Result<()> {
    // Taking the lock already writes.
    DeletedSessions::check_format(&site.deleted_sessions_path())?;
    let lock = up::DownLock::take_stopped(site).await?;
    let plan = RestorePlan::check(site, name).await?;
    confirm(&plan)?;
    let backup = folder_of(site, name);

    // On an empty install the first write of secrets.env also changes how the next
    // invocation recognizes a stopped install. A retry must still be possible.
    if !plan.replaces_stores {
        lock.mark_restoring()?;
    }
    put_secrets(site, &backup)?;
    let secrets = Secrets::read(&site.secrets_path())?;
    files::write(site)?;
    docker::ensure_network().await?;
    if plan.replaces_stores {
        keep_clickhouse(site, &secrets).await?;
        lock.mark_restoring()?;
    }
    let manifest = Manifest::read(&backup, name.kind)?;
    let list = site.deleted_sessions()?;
    let restored = restored(site, name, manifest.as_ref(), plan.replaces_stores, &list)?;
    deletion_list::ask_after(site, restored)?;
    replace_stores(site, name, &secrets)
        .await
        .map_err(|error| {
            if kept_snapshot(site).is_some() {
                error.context(Failure::new(
                    "the restore stopped partway",
                    Next::run("", "scry restore --undo", " puts back what was here before"),
                ))
            } else {
                error
            }
        })?;
    // Both stores hold the backup now, so the restore is whole even if the stop fails.
    lock.mark_restored()?;
    site.stores().run(&["stop", "postgres"], &secrets).await
}

/// What restoring `name` over this install's stores, if it has any, asks about.
fn restored(
    site: &Site,
    name: BackupName,
    manifest: Option<&Manifest>,
    replaces_stores: bool,
    list: &DeletedSessions,
) -> anyhow::Result<Restored> {
    let replaced = if replaces_stores {
        deletion_list::find_replaced(site, list)?
    } else {
        None
    };
    Ok(Restored::new(name, manifest, replaced))
}

/// The replacing half of [`restore`], which leaves Postgres running.
async fn replace_stores(site: &Site, name: BackupName, secrets: &Secrets) -> anyhow::Result<()> {
    let backup = folder_of(site, name);
    forget_old_stores(site)?;
    let stores = site.stores();

    // ClickHouse isn't running: scry is down, or never started.
    match name.kind {
        Kind::Asked => extract_clickhouse(site, &backup.join(CLICKHOUSE_TAR)).await,
        Kind::PreMigration => run_clickhouse_snapshot(site, "restore", &[name.to_string()]).await,
    }
    .context("cannot restore ClickHouse")?;

    stores
        .run(&["up", "--detach", "--wait", "postgres"], secrets)
        .await?;
    let database = site.database();
    let config = up::postgres_config(site, secrets);
    if kept_snapshot(site).is_some() {
        Postgres::set_aside(&config, &database).await?;
    } else {
        Postgres::drop_database(&config, &database).await?;
    }
    let postgres = Postgres::connect(&config, database.clone()).await?;
    postgres.ensure_feature_role().await?;
    // Before the dump, so no crash leaves restored sessions that only this folder asks about.
    let asked = String::from_utf8(deletion_list::stored(site)?)?;
    Postgres::write_note(&config, &database, Some(&asked)).await?;
    let dump_path = backup.join(POSTGRES_DUMP);
    let dump = File::open(&dump_path).at("cannot open", &dump_path)?;
    let pg_restore = [
        "pg_restore",
        "--username",
        "scry",
        "--dbname",
        database.as_str(),
        "--exit-on-error",
        "--single-transaction",
    ];
    stores
        .exec(Part::Postgres, &pg_restore, dump.into(), Stdio::inherit())
        .await
        .context("cannot restore Postgres")?;
    // An older release reads neither the note nor, from another state folder, the mark, but it
    // refuses stores with a migration it doesn't know.
    Ok(postgres.migrate().await?)
}

/// `scry restore --undo`: puts back what the last restore replaced, once scry is down, and leaves
/// the stores stopped. Fails when no restore's replaced data is kept: none ran, or scry has started
/// on the restored stores since.
pub(crate) async fn undo(site: &Site) -> anyhow::Result<()> {
    let lock = up::DownLock::take_stopped(site).await?;
    let Some(snapshot) = kept_snapshot(site) else {
        bail!(Failure::new(
            "there is nothing to put back: what a restore replaced is kept until scry has started",
            Next::look_at_scry()
        ));
    };
    let secrets = Secrets::read(&site.secrets_path())?;
    files::write(site)?;
    docker::ensure_network().await?;
    lock.mark_restoring()?;
    forget_old_stores(site)?;
    run_clickhouse_snapshot(site, "restore", &[snapshot.to_owned()])
        .await
        .context("cannot put ClickHouse's data back")?;
    let stores = site.stores();
    stores
        .run(&["up", "--detach", "--wait", "postgres"], &secrets)
        .await?;
    Postgres::put_back(&up::postgres_config(site, &secrets), &site.database()).await?;
    let mark = kept_mark(site);
    let asked = fs::read(&mark).at("cannot read", &mark)?;
    deletion_list::put_back(site, &asked)?;
    if deletion_list::is_restore_pending(site)? {
        lock.mark_restored()?;
    } else {
        lock.clear_restoring()?;
    }
    forget_replaced(site)?;
    stores.run(&["stop", "postgres"], &secrets).await
}

/// Drops what only the stores about to be replaced explain. Cursors kept past the restored data
/// would skip every line captured since the backup; missing ones only replay files, which the event
/// ids deduplicate. The snapshot [`backup::clear_migrating`]'s mark names holds other stores than
/// the restored ones.
fn forget_old_stores(site: &Site) -> anyhow::Result<()> {
    backup::clear_migrating(site)?;
    files::remove_dir_if_exists(&site.agent_state_dir())
}

fn folder_of(site: &Site, name: BackupName) -> PathBuf {
    backup::backups_dir(site).join(name.to_string())
}

/// Whether the install's store volumes exist, which a restore then replaces.
async fn check_stores(site: &Site, folder: &Path, kind: Kind) -> anyhow::Result<bool> {
    ensure!(
        !site.run_dir().join(DROP_REPLACED).try_exists()?,
        Failure::new(
            "cleanup of the last restore didn't finish",
            Next::run(
                "start scry with ",
                "scry up",
                " to finish it before restoring again"
            )
        )
    );
    let stores = site.stores();
    let clickhouse = docker::volume_exists(&stores.volume(Volume::ClickHouseData)).await?;
    let postgres = docker::volume_exists(&stores.volume(Volume::PostgresData)).await?;
    // A first restore can stop after creating just one volume. Its partial contents
    // must never become the undo snapshot on a retry.
    let retry = site.run_dir().join(up::RESTORE_MARK).try_exists()?
        && !up::is_checking_deletions(site)?
        && kept_snapshot(site).is_none();
    ensure!(
        retry || clickhouse == postgres,
        Failure::new(
            "only one store volume exists: cannot keep a complete copy for undo, so nothing was changed",
            Next::look_at_scry()
        )
    );
    if clickhouse || postgres {
        let ours = site.secrets_path();
        let is_same =
            ours.try_exists()? && Secrets::have_same_store_passwords(&ours, &folder.join(SECRETS))?;
        ensure!(
            is_same || kind == Kind::Asked,
            Failure::of(
                RestoreError::SnapshotPasswords(ours),
                Next::run(
                    "after recovering the passwords, check the plan with ",
                    "scry restore <name> --dry-run",
                    ""
                )
            )
        );
        ensure!(
            is_same,
            Failure::new(
                "the store volumes exist under other passwords than the backup's",
                Next::run(
                    "delete the stores' data with ",
                    "scry down --delete-data",
                    " first"
                )
            )
        );
    }
    Ok(clickhouse && !retry)
}

/// Reads each file `manifest` names of the backup in `folder`, and fails unless it holds what the
/// backup wrote to it.
async fn check_files(folder: &Path, manifest: &Manifest) -> anyhow::Result<()> {
    for (name, &saved) in &manifest.files {
        let path = folder.join(name);
        let held = fs::metadata(&path).map_or(0, |metadata| metadata.len());
        let SavedFile { bytes, .. } = saved;
        ensure!(
            held == bytes,
            Failure::of(
                RestoreError::WrongSize {
                    name: name.to_owned(),
                    held,
                    bytes
                },
                Next::run(
                    "choose another backup with ",
                    "scry restore <name> --dry-run",
                    ""
                )
            )
        );
        let read = path.clone();
        let held = tokio::task::spawn_blocking(move || {
            SavedFile::copy(File::open(read)?, std::io::sink())
        })
        .await?
        .at("cannot read", &path)?;
        ensure!(
            held == saved,
            Failure::of(
                RestoreError::Damaged(name.to_owned()),
                Next::run(
                    "choose another backup with ",
                    "scry restore <name> --dry-run",
                    ""
                )
            )
        );
    }
    Ok(())
}

/// Reads the whole Postgres dump in `folder` as a restore would, writing nothing.
async fn check_dump(folder: &Path) -> anyhow::Result<()> {
    let path = folder.join(POSTGRES_DUMP);
    let dump = File::open(&path).at("cannot open", &path)?;
    docker::check_in_image(
        "postgres",
        None,
        "pg_restore",
        &["--file=/dev/null"],
        dump.into(),
    )
    .await
    .context("the backup's Postgres dump is damaged, so nothing was changed")
}

/// Reads the whole ClickHouse archive in `folder` and returns its bytes.
async fn check_archive(folder: &Path) -> anyhow::Result<u64> {
    let path = folder.join(CLICKHOUSE_TAR);
    let archive = File::open(&path).at("cannot open", &path)?;
    let bytes = archive.metadata().at("cannot read", &path)?.len();
    docker::check_in_image("clickhouse", None, "tar", &["-tf", "-"], archive.into())
        .await
        .context("the backup's ClickHouse archive is damaged, so nothing was changed")?;
    Ok(bytes)
}

/// The free room on the disk that holds Docker's volumes; `None` when Docker doesn't name its folder
/// or this machine can't read it, as with Docker Desktop.
async fn read_free_bytes() -> Option<u64> {
    let folder = docker::fetch_data_folder().await.ok()?;
    scry_agent::free_bytes_on(folder)().ok()
}

/// Fails unless ClickHouse's data volume holds snapshot `name`, which went with the volume when
/// `scry down --delete-data` ran since.
async fn ensure_clickhouse_snapshot(site: &Site, name: BackupName) -> anyhow::Result<()> {
    let missing = || {
        Failure::of(
            RestoreError::SnapshotGone(name),
            Next::run(
                "restore a backup that `scry backup` took; ",
                format!("ls {}", ShellPath(&backup::backups_dir(site))),
                " lists them",
            ),
        )
    };
    let volume = site.stores().volume(Volume::ClickHouseData);
    // Docker would create a missing volume to mount it.
    ensure!(docker::volume_exists(&volume).await?, missing());
    docker::check_in_image(
        "clickhouse",
        Some(&format!("{volume}:{CLICKHOUSE_DATA}")),
        "test",
        &[
            "-d",
            &format!("{CLICKHOUSE_DATA}/{CLICKHOUSE_SNAPSHOTS}/{name}"),
        ],
        Stdio::null(),
    )
    .await
    .with_context(missing)
}

fn kept_mark(site: &Site) -> PathBuf {
    site.run_dir().join(BEFORE_RESTORE)
}

/// The ClickHouse snapshot of what a restore replaced, while it is kept.
pub(crate) fn kept_snapshot(site: &Site) -> Option<&'static str> {
    kept_mark(site).exists().then_some(BEFORE_RESTORE)
}

/// Whether the stores are a restored backup's that scry hasn't served yet, whatever they replaced.
pub(crate) fn is_pending(site: &Site) -> anyhow::Result<bool> {
    Ok(kept_snapshot(site).is_some() || deletion_list::is_restore_pending(site)?)
}

/// Takes the snapshot of ClickHouse's files that a restore is about to replace. An earlier restore
/// whose stores never started already keeps the install's own, which stays.
async fn keep_clickhouse(site: &Site, secrets: &Secrets) -> anyhow::Result<()> {
    if kept_snapshot(site).is_some() {
        return Ok(());
    }
    // A restore from another state folder may wait for an answer. Undo must not put the database it
    // set aside beside the files kept here, and this restore must ask no less than that one.
    let stores = site.stores();
    stores
        .run(&["up", "--detach", "--wait", "postgres"], secrets)
        .await?;
    let set_aside = Postgres::set_aside_name(&site.database());
    let drop_set_aside = [
        "env",
        "PGOPTIONS=--client-min-messages=warning",
        "dropdb",
        "--username=scry",
        "--if-exists",
        "--force",
        &set_aside,
    ];
    stores
        .exec(
            Part::Postgres,
            &drop_set_aside,
            Stdio::null(),
            Stdio::null(),
        )
        .await?;
    let noted = backup::read_note(site).await?;
    if !noted.is_empty() {
        deletion_list::put_back(site, noted.as_bytes())?;
    }
    // A snapshot whose mark is gone would hold the name.
    backup::prune_clickhouse_snapshots(site, &backup::backups_dir(site)).await?;
    run_clickhouse_snapshot(site, "take", &[BEFORE_RESTORE.to_owned()])
        .await
        .context("cannot keep ClickHouse's data, so nothing was changed")?;
    let mark = kept_mark(site);
    // What these stores were themselves still asked about comes back with them.
    deletion_list::put(&mark, &deletion_list::stored(site)?)
}

/// Ends a restore once the server answers on the restored stores, and deletes what it replaced: a
/// start that fails on them, or still deletes sessions from them, leaves `scry restore --undo` a way
/// back.
pub(crate) async fn drop_replaced(site: &Site, secrets: &Secrets) -> anyhow::Result<()> {
    let dropping = site.run_dir().join(DROP_REPLACED);
    let is_kept = kept_mark(site).try_exists()?;
    if is_kept || deletion_list::is_restore_pending(site)? {
        if !status::answers_http_ok(site.config().server.port, "/api/v0/health").await {
            return Ok(());
        }
        // Last from the folder: a crash before that leaves an answered question.
        let config = up::postgres_config(site, secrets);
        Postgres::write_note(&config, &site.database(), None).await?;
        files::remove_file_if_exists(&site.run_dir().join(up::RESTORE_MARK))?;
        deletion_list::forget(site)?;
    }
    if is_kept {
        fs::rename(kept_mark(site), &dropping)?;
    } else if !dropping.try_exists()? {
        return Ok(());
    }
    files::sync_dir(&site.run_dir())?;
    Postgres::drop_set_aside(&up::postgres_config(site, secrets), &site.database()).await?;
    backup::free_deleted_snapshots(site).await?;
    forget_replaced(site)?;
    tracing::info!("scry started on the restored stores, so what they replaced is gone");
    Ok(())
}

/// Forgets what a restore replaced; the next prune frees its room.
pub(crate) fn forget_replaced(site: &Site) -> anyhow::Result<()> {
    files::remove_file_if_exists(&kept_mark(site))?;
    files::remove_file_if_exists(&site.run_dir().join(DROP_REPLACED))?;
    files::sync_dir(&site.run_dir())
}

/// Replaces ClickHouse's data folder, except for its snapshots, with the tar archive at `path`.
async fn extract_clickhouse(site: &Site, path: &Path) -> anyhow::Result<()> {
    let archive = File::open(path).at("cannot open", path)?;
    site.stores()
        .run_clickhouse_files(
            "sh",
            &["-c", CLICKHOUSE_EXTRACT, CLICKHOUSE_DATA],
            archive.into(),
            Stdio::null(),
            ComposeLimit::Unbounded,
        )
        .await
}

/// Puts the backup's `secrets.env` in place of the install's, unless the install's holds the
/// same store passwords, and adds the keys newer than the file it keeps. The install's sign-in key
/// stays either way. The plan has already checked the passwords of any existing stores.
fn put_secrets(site: &Site, backup: &Path) -> anyhow::Result<()> {
    let (theirs, ours) = (backup.join(SECRETS), site.secrets_path());
    if ours.exists() && Secrets::have_same_store_passwords(&ours, &theirs)? {
        return Secrets::add_missing(&ours);
    }
    files::create_private_dir(site.state_dir())?;
    copy_secrets(&theirs, &ours)
}

/// Copies the `secrets.env` at `theirs` to `ours`, private to the user, with `ours`' own sign-in key
/// and a new password for each key neither holds.
fn copy_secrets(theirs: &Path, ours: &Path) -> anyhow::Result<()> {
    Secrets::copy_store_passwords(theirs, ours, ours.exists().then_some(ours))?;
    Secrets::add_missing(ours)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use tempfile::tempdir;

    use super::*;
    use crate::config::Config;

    #[test]
    fn a_restored_secrets_file_gains_the_keys_added_since_its_backup() {
        let dir = tempdir().expect("tempdir");
        let theirs = dir.path().join("theirs.env");
        fs::write(
            &theirs,
            "SCRY_CLICKHOUSE_PASSWORD=synthetic-a\nSCRY_POSTGRES_PASSWORD=synthetic-b\n",
        )
        .expect("writes");
        let ours = dir.path().join("secrets.env");
        copy_secrets(&theirs, &ours).expect("copies");
        let secrets = Secrets::read(&ours).expect("every key is present");
        assert_eq!(secrets.postgres().expose(), "synthetic-b");
        let mode = fs::metadata(&ours).expect("exists").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn the_plan_only_promises_to_stay_closed_while_undo_is_possible() {
        let mut plan = RestorePlan {
            backup: "20261109030836".to_owned(),
            taken_at: DateTime::UNIX_EPOCH,
            replaces_stores: true,
            sessions_deleted_since: 1,
            is_deletion_list_older: false,
            needed_bytes: 1 << 30,
            free_bytes: None,
        };
        assert!(plan.to_string().contains("scry stays closed"));
        plan.replaces_stores = false;
        let shown = plan.to_string();
        assert!(!shown.contains("stays closed"), "{shown}");
        assert!(shown.contains("in the background"), "{shown}");
    }

    #[test]
    fn a_restore_is_pending_until_scry_serves_it_also_when_it_replaced_nothing() {
        let dir = tempdir().expect("tempdir");
        let site = Site::new(None, Config::default(), dir.path().to_owned());
        let is_pending = || is_pending(&site).expect("reads");
        assert!(!is_pending());
        let name = "20261109030836".parse().expect("a backup's name");
        deletion_list::ask_after(&site, Restored::new(name, None, None)).expect("asks");
        assert!(is_pending(), "on a fresh install");
        deletion_list::forget(&site).expect("forgets");
        assert!(!is_pending());
        fs::write(kept_mark(&site), "").expect("marks what it replaced");
        assert!(is_pending(), "a release before the question restored it");
    }

    #[test]
    fn a_restore_on_a_terminal_goes_on_only_after_a_yes() {
        let plan = RestorePlan {
            backup: "20261109030836".to_owned(),
            taken_at: DateTime::UNIX_EPOCH,
            replaces_stores: true,
            sessions_deleted_since: 0,
            is_deletion_list_older: false,
            needed_bytes: 1 << 30,
            free_bytes: None,
        };
        let mut shown = Vec::new();
        confirm(&plan, &b"yes\n"[..], &mut shown).expect("goes on");
        let shown = String::from_utf8(shown).expect("UTF-8");
        assert!(
            shown.contains("replace those scry holds now")
                && shown.ends_with("Type `yes` to restore it: "),
            "{shown}"
        );
        for answer in ["", "y\n", "no\n"] {
            let refused = confirm(&plan, answer.as_bytes(), Vec::new()).expect_err(answer);
            assert!(refused.to_string().starts_with("nothing restored"));
        }
    }
}
