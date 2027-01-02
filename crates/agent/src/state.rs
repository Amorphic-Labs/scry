//! The agent's state folder: the host id and the cursor file, each written by rename.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::TryLockError;
use std::io::{self, Write as _};
use std::num::ParseIntError;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Mutex, PoisonError};

use rustc_hash::FxHashMap;
use scry_pipeline::{
    AgentCursor, DatabaseCursor, FileCursor, FileFingerprint, FileReading, Left, ReplacedReading,
};
use scry_schema::{HostId, InvalidUuidError};
use thiserror::Error;
use tokio::sync::watch;
use tracing::debug;
use uuid::Uuid;

use crate::tail::reading::{identity, latest, named, readings};
use crate::tail::unix_nanos_now;

const HOST_ID_FILE: &str = "host-id";
/// The file of acknowledged source positions in the agent's state folder.
pub(crate) const CURSOR_FILE: &str = "agent-cursors.json";

/// The state folder or a file in it couldn't be used.
#[derive(Debug, Error)]
pub enum StateError {
    /// Another agent runs on the state folder.
    #[error("another agent uses the state folder {0}")]
    InUse(PathBuf),
    /// A file couldn't be read.
    #[error("cannot read {path}")]
    Read {
        /// The file.
        path: PathBuf,
        /// The cause.
        #[source]
        source: io::Error,
    },
    /// A file couldn't be written.
    #[error("cannot write {path}")]
    Write {
        /// The file.
        path: PathBuf,
        /// The cause.
        #[source]
        source: io::Error,
    },
    /// The host id file doesn't hold a UUID.
    #[error("the host id in {path} is not a UUID")]
    ParseHostId {
        /// The file.
        path: PathBuf,
        /// The cause.
        #[source]
        source: InvalidUuidError,
    },
    /// The cursor file doesn't parse.
    #[error("the cursor file {path} is not valid")]
    ParseCursors {
        /// The file.
        path: PathBuf,
        /// The cause.
        #[source]
        source: serde_json::Error,
    },
}

/// Creates the state folder and keeps every other agent off it until the returned file closes:
/// two would overwrite each other's cursors. Every start runs this first.
pub(crate) async fn lock(state_dir: &Path) -> Result<std::fs::File, StateError> {
    let write_error = |source| StateError::Write {
        path: state_dir.to_owned(),
        source,
    };
    tokio::fs::create_dir_all(state_dir)
        .await
        .map_err(write_error)?;
    let folder = tokio::fs::File::open(state_dir)
        .await
        .map_err(write_error)?;
    let folder = folder.into_std().await;
    match folder.try_lock() {
        Err(TryLockError::WouldBlock) => Err(StateError::InUse(state_dir.to_owned())),
        Err(TryLockError::Error(error)) => {
            // A network file system may have no locks. The agent ran there before there was one.
            debug!(path = %state_dir.display(), %error, "the state folder isn't locked");
            Ok(folder)
        }
        Ok(()) => Ok(folder),
    }
}

/// Reads the host id the agent generated on its first start, or creates the state folder and
/// generates and writes one now. Every start runs this before any save, and only it and [`lock`]
/// create the folder.
pub(crate) async fn ensure_host_id(state_dir: &Path) -> Result<HostId, StateError> {
    let path = state_dir.join(HOST_ID_FILE);
    match tokio::fs::read_to_string(&path).await {
        Ok(text) => text
            .trim()
            .parse()
            .map_err(|source| StateError::ParseHostId { path, source }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            #[expect(
                clippy::disallowed_methods,
                reason = "the host id is random by design: one per host, kept in the state folder"
            )]
            let host = HostId::from_uuid(Uuid::new_v4());
            let write_error = |source| StateError::Write {
                path: path.clone(),
                source,
            };
            tokio::fs::create_dir_all(state_dir)
                .await
                .map_err(write_error)?;
            write_atomic(&path, host.to_string().into_bytes())
                .await
                .map_err(write_error)?;
            Ok(host)
        }
        Err(source) => Err(StateError::Read { path, source }),
    }
}

/// The acknowledged cursors, kept in one file per host.
#[derive(Debug)]
pub(crate) struct CursorFile {
    path: PathBuf,
    /// By file where its birth time is known, so a renamed file's late acknowledgement never
    /// replaces the cursor of the file that took its old path. The tailers read them live.
    files: watch::Sender<SavedCursors>,
    /// One per stream a source reads from a database.
    databases: Vec<DatabaseCursor>,
}

impl CursorFile {
    /// Reads the cursor file in `state_dir`; a missing file holds no cursors.
    pub(crate) async fn load(state_dir: &Path) -> Result<Self, StateError> {
        let path = state_dir.join(CURSOR_FILE);
        let cursors: Vec<AgentCursor> = match tokio::fs::read(&path).await {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|source| StateError::ParseCursors {
                    path: path.clone(),
                    source,
                })?
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(source) => return Err(StateError::Read { path, source }),
        };
        let mut files = SavedCursors::default();
        let mut databases = Vec::new();
        for cursor in cursors {
            match cursor {
                AgentCursor::File(file) => {
                    files.insert(file);
                }
                AgentCursor::Database(database) => databases.push(database),
            }
        }
        Ok(Self {
            path,
            files: watch::Sender::new(files),
            databases,
        })
    }

    /// A subscription to the acknowledged file cursors, kept current as acknowledgements
    /// advance them.
    pub(crate) fn subscribe_files(&self) -> watch::Receiver<SavedCursors> {
        self.files.subscribe()
    }

    /// The acknowledged database cursors, one per independent sequence.
    pub(crate) fn databases(&self) -> &[DatabaseCursor] {
        &self.databases
    }

    /// Records that the collector acknowledged each cursor's file up to it, in order, unless the
    /// file is already read anew. Returns whether one moved back, as when its file was truncated and
    /// read again from its start.
    pub(crate) fn advance(&self, cursors: impl IntoIterator<Item = FileCursor>) -> bool {
        let mut moved_back = false;
        self.files.send_modify(|files| {
            for cursor in cursors {
                if files.replaces(&cursor) {
                    continue;
                }
                let offset = cursor.offset;
                let replaced = files.insert(cursor);
                moved_back |= replaced.is_some_and(|replaced| replaced.offset > offset);
            }
        });
        moved_back
    }

    /// Notes that each of `files` no longer has its name.
    pub(crate) fn mark_left(&self, files: &[(PathBuf, FileFingerprint)]) {
        self.files.send_modify(|saved| saved.mark_left(files));
    }

    /// Notes before the first line of a new reading goes out that the file of `cursor` begins it,
    /// and that a file it replaces no longer has the name. Returns the reading as saved if it is new.
    pub(crate) fn begin(&self, cursor: FileCursor) -> Option<FileReading> {
        let mut begun = None;
        self.files.send_if_modified(|saved| {
            begun = saved.begin(cursor);
            begun.is_some()
        });
        begun
    }

    /// Notes that the collector acknowledged that the reading of the file at `path` is closed.
    pub(crate) fn close(&self, path: &Path, fingerprint: FileFingerprint) {
        self.files.send_modify(|saved| {
            if let Some(cursor) = saved.files.get_mut(&CursorKey::new(path, fingerprint))
                && let Some(reading) = &mut cursor.reading
            {
                reading.is_closed = true;
            }
        });
    }

    /// Replaces only the acknowledged sequence's last cursor: other stores of the
    /// same harness can finish earlier rows later.
    pub(crate) fn advance_database(&mut self, cursor: DatabaseCursor) {
        match self
            .databases
            .iter_mut()
            .find(|saved| saved.stream == cursor.stream && saved.partition == cursor.partition)
        {
            Some(saved) => *saved = cursor,
            None => self.databases.push(cursor),
        }
    }

    /// Writes every cursor: a temporary file, then a rename over the old one. A missing state
    /// folder was deleted with the data the cursors point into, so the save writes nothing and
    /// succeeds: recreating the folder would keep cursors past the deleted data.
    pub(crate) async fn save(&self) -> Result<(), StateError> {
        let cursors: Vec<AgentCursor> = self
            .files
            .borrow()
            .iter()
            .cloned()
            .map(AgentCursor::File)
            .chain(self.databases.iter().cloned().map(AgentCursor::Database))
            .collect();
        let bytes = serde_json::to_vec(&cursors)
            .expect("cursors serialize: their paths are UTF-8, because the tailer skips any other");
        match write_atomic(&self.path, bytes).await {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                debug!(path = %self.path.display(), "cursors not saved: the state folder is gone");
                Ok(())
            }
            written => written.map_err(|source| StateError::Write {
                path: self.path.clone(),
                source,
            }),
        }
    }
}

/// Acknowledged file cursors, each under the key its file finds it by.
#[derive(Clone, Debug, Default)]
pub(crate) struct SavedCursors {
    files: BTreeMap<CursorKey, FileCursor>,
    /// The names each file lost since the agent started. A line read under one of them can be
    /// acknowledged after that, and doesn't give the name back.
    left: FxHashMap<FileFingerprint, BTreeSet<PathBuf>>,
    /// The files that another took the name of before a line of theirs was acknowledged, so before
    /// they had a cursor to say so.
    replaced: BTreeSet<FileId>,
}

/// What a saved cursor is found by. Where the file system keeps birth times, hard links to one
/// inode share a key, so they share one cursor.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum CursorKey {
    /// A file with a birth time: its identity, so the cursor follows a rename, a move to another
    /// of the harness's folders, and a device number that changed at a reboot.
    Born(FileId),
    /// A file without one: its path, so a renamed file starts from 0 and the last cursor
    /// acknowledged at a path replaces the one before.
    Placed(PathBuf),
}

impl CursorKey {
    fn new(path: &Path, fingerprint: FileFingerprint) -> Self {
        FileId::of(fingerprint).map_or_else(|| Self::Placed(path.to_owned()), Self::Born)
    }
}

/// A file's identity across renames and moves: its inode and birth time, without the device
/// number, which can change at a reboot. Its text, `<inode>:<birth_unix_nanos>`, is what the
/// file's raw lines carry as `scry.file_id`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct FileId {
    inode: u64,
    birth_unix_nanos: u64,
}

impl FileId {
    /// The identity of the file `fingerprint`; `None` where the file system keeps no birth time.
    pub(crate) fn of(fingerprint: FileFingerprint) -> Option<Self> {
        Some(Self {
            inode: fingerprint.inode,
            birth_unix_nanos: fingerprint.birth_unix_nanos?,
        })
    }

    /// Its fingerprint as [`identity`] gives it.
    pub(crate) fn fingerprint(self) -> FileFingerprint {
        FileFingerprint {
            device: 0,
            inode: self.inode,
            birth_unix_nanos: Some(self.birth_unix_nanos),
        }
    }
}

impl FromStr for FileId {
    type Err = ParseIntError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (inode, birth_unix_nanos) = text.split_once(':').unwrap_or((text, ""));
        Ok(Self {
            inode: inode.parse()?,
            birth_unix_nanos: birth_unix_nanos.parse()?,
        })
    }
}

impl fmt::Display for FileId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.inode, self.birth_unix_nanos)
    }
}

impl SavedCursors {
    /// Saves `cursor`, replacing the one its file had, which it returns. What is saved of its reading
    /// stays, and so does that the file lost its name, when lines read before are acknowledged.
    pub(crate) fn insert(&mut self, mut cursor: FileCursor) -> Option<FileCursor> {
        let key = CursorKey::new(&cursor.path, cursor.fingerprint);
        let left = self.left.get(&identity(cursor.fingerprint));
        if left.is_some_and(|names| names.contains(&cursor.path)) {
            cursor.left = Some(Left::Gone);
        }
        if FileId::of(cursor.fingerprint).is_some_and(|id| self.replaced.remove(&id)) {
            cursor.left = Some(Left::Replaced);
        }
        if let Some(saved) = self.files.get(&key) {
            let is_same = saved.fingerprint.inode == cursor.fingerprint.inode;
            if is_same && (saved.path == cursor.path || saved.left == Some(Left::Replaced)) {
                cursor.left = saved.left.or(cursor.left);
            }
            if let Some(reading) = &mut cursor.reading
                && let Some(saved) = &saved.reading
                && saved.id == reading.id
            {
                reading.clone_from(saved);
            }
        }
        self.files.insert(key, cursor)
    }

    /// Whether the saved reading of the file of `cursor` lists the cursor's as an earlier one.
    fn replaces(&self, cursor: &FileCursor) -> bool {
        let id = cursor.reading.as_ref().map(|reading| reading.id);
        let saved = self.get(&cursor.path, cursor.fingerprint);
        (saved.and_then(|saved| saved.reading.as_ref())).is_some_and(|saved| {
            Some(saved.id) != id && saved.replaces.iter().any(|old| old.reading == id)
        })
    }

    /// Saves `cursor` if it begins a new reading, and returns that reading with all it replaces:
    /// itself too, when it began before and another took its place since.
    fn begin(&mut self, mut cursor: FileCursor) -> Option<FileReading> {
        let new = cursor.reading.as_mut()?;
        let known = self.get(&cursor.path, cursor.fingerprint);
        if known
            .and_then(|known| known.reading.as_ref())
            .is_some_and(|known| known.id == new.id)
        {
            return None;
        }
        let own = FileId::of(cursor.fingerprint);
        let last = new.replaces.last().and_then(|old| named(&old.file));
        let files: BTreeSet<FileId> = last.into_iter().chain(own).collect();
        let mut replaces = new.replaces.to_vec();
        for file in files {
            let Some(saved) = self.files.get_mut(&CursorKey::Born(file)) else {
                if Some(file) == own {
                    self.replaced.remove(&file);
                } else {
                    self.replaced.insert(file);
                }
                continue;
            };
            saved.left = (Some(file) != own).then_some(Left::Replaced);
            // While a file moves, the tailers of both folders may each find it written anew, and
            // neither knows what the other began.
            let Some(known) = &saved.reading else {
                continue;
            };
            let is_listed = |old: &ReplacedReading| {
                let mut listed = new.replaces.iter();
                listed.any(|new| new.file == old.file && new.reading == old.reading)
            };
            let mut missing = readings(&saved.path, saved.fingerprint, Some(known), u64::MAX);
            missing.retain(|old| !is_listed(old));
            if missing.iter().any(|old| old.reading == Some(known.id)) {
                new.began_unix_nanos = unix_nanos_now();
            }
            replaces.splice(..0, missing);
        }
        new.replaces = latest(replaces);
        let begun = new.clone();
        self.insert(cursor);
        Some(begun)
    }

    /// Whether another file's lines carry `path` as their only name: a file system without birth
    /// times gives `fingerprint` none of its own, and a cursor of another file, or of one that
    /// left, is saved there.
    pub(crate) fn has_other_at(&self, path: &Path, fingerprint: FileFingerprint) -> bool {
        fingerprint.birth_unix_nanos.is_none()
            && self.files.contains_key(&CursorKey::Placed(path.to_owned()))
    }

    /// Notes that each of `files` no longer has its name.
    fn mark_left(&mut self, files: &[(PathBuf, FileFingerprint)]) {
        for (path, fingerprint) in files {
            let names = self.left.entry(identity(*fingerprint)).or_default();
            names.insert(path.clone());
            if let Some(cursor) = self.files.get_mut(&CursorKey::new(path, *fingerprint))
                && cursor.path == *path
                && cursor.fingerprint.inode == fingerprint.inode
            {
                cursor.left = cursor.left.or(Some(Left::Gone));
            }
        }
    }

    /// The cursor of the file `fingerprint` at `path`.
    pub(crate) fn get(&self, path: &Path, fingerprint: FileFingerprint) -> Option<&FileCursor> {
        let cursor = self.files.get(&CursorKey::new(path, fingerprint))?;
        match fingerprint.birth_unix_nanos {
            // Its key already matched the inode and birth time.
            Some(_) => Some(cursor),
            // Found by path, it may be the cursor of a file that was there before.
            None => (cursor.fingerprint.device == fingerprint.device
                && cursor.fingerprint.inode == fingerprint.inode)
                .then_some(cursor),
        }
    }

    /// Every cursor.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &FileCursor> {
        self.files.values()
    }
}

impl FromIterator<FileCursor> for SavedCursors {
    fn from_iter<I: IntoIterator<Item = FileCursor>>(cursors: I) -> Self {
        let mut saved = Self::default();
        for cursor in cursors {
            saved.insert(cursor);
        }
        saved
    }
}

/// Replaces `path` with `bytes` durably: once it returns Ok the new file survives a crash, a crash
/// before then leaves the old file or the new one, never a torn file the next start can't parse,
/// and an error from the write leaves the old file in place. The folder must exist.
///
/// One blocking task does it all, so a write whose caller is cancelled still runs to its end, and
/// the lock keeps the next one off its temporary file until then.
async fn write_atomic(path: &Path, bytes: Vec<u8>) -> io::Result<()> {
    static WRITING: Mutex<()> = Mutex::new(());
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        let _writing = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
        let mut temporary = path.as_os_str().to_owned();
        temporary.push(".tmp");
        let mut file = std::fs::File::create(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        std::fs::rename(&temporary, &path)?;
        // Sync the folder so the rename survives a crash.
        let folder = path.parent().expect("the file is in the state folder");
        std::fs::File::open(folder)?.sync_all()
    })
    .await
    .expect("writing a state file doesn't panic")
}

#[cfg(test)]
mod tests {
    use scry_pipeline::{FileContext, FileFingerprint, LineFile, ReadingId};

    use super::*;

    fn cursor(path: &str, inode: u64, birth_unix_nanos: Option<u64>, offset: u64) -> FileCursor {
        FileCursor {
            path: PathBuf::from(path),
            fingerprint: FileFingerprint {
                device: 1,
                inode,
                birth_unix_nanos,
            },
            offset,
            context: FileContext::default(),
            reading: None,
            left: None,
        }
    }

    #[tokio::test]
    async fn a_failed_write_keeps_the_old_file() {
        // The write must fail on the bytes, not on creating the temporary file, and the file-size
        // limit that makes it fail holds for a whole process, so the test runs itself in a child
        // under `ulimit -f 0`, with SIGXFSZ ignored so the write returns EFBIG.
        const TARGET: &str = "SCRY_TEST_WRITE_ATOMIC_TARGET";
        if let Some(target) = std::env::var_os(TARGET) {
            write_atomic(Path::new(&target), b"new".to_vec())
                .await
                .expect_err("the write exceeds the file-size limit");
            return;
        }
        let home = tempfile::tempdir().expect("tempdir");
        let target = home.path().join("cursors.json");
        std::fs::write(&target, b"old").expect("writes the old file");
        let status = std::process::Command::new("sh")
            .args([
                "-c",
                "trap '' XFSZ; ulimit -f 0; exec \"$0\" --exact \"$1\"",
            ])
            .arg(std::env::current_exe().expect("the test binary"))
            .arg("state::tests::a_failed_write_keeps_the_old_file")
            .env(TARGET, &target)
            .status()
            .expect("runs the child");
        assert!(status.success(), "write_atomic returned Ok: {status}");
        assert_eq!(std::fs::read(&target).expect("reads"), b"old");
        // Created before the write failed, so the child ran the write: a renamed test that matches
        // no test in the child would leave none.
        assert!(
            home.path().join("cursors.json.tmp").exists(),
            "the child ran write_atomic"
        );
    }

    #[test]
    fn a_files_id_is_its_inode_and_birth_time_and_a_file_without_a_birth_time_has_none() {
        let fingerprint = |device, birth_unix_nanos| FileFingerprint {
            device,
            inode: 7,
            birth_unix_nanos,
        };
        let text = |device, birth| FileId::of(fingerprint(device, birth)).map(|id| id.to_string());
        assert_eq!(text(1, Some(9)).as_deref(), Some("7:9"));
        // A device number renumbered at a reboot keeps the id, as it keeps the cursor.
        assert_eq!(text(2, Some(9)).as_deref(), Some("7:9"));
        assert_eq!(text(1, None), None);
    }

    #[tokio::test]
    async fn each_database_stream_keeps_its_latest_watermark() {
        let home = tempfile::tempdir().expect("tempdir");
        let mut cursors = CursorFile::load(home.path()).await.expect("loads");
        let cursor = |stream: &str, watermark: &str| DatabaseCursor {
            stream: stream.parse().expect("a valid stream"),
            partition: None,
            watermark: watermark.into(),
        };
        cursors.advance_database(cursor("test.a", "1"));
        cursors.advance_database(cursor("test.b", "5"));
        let other = DatabaseCursor {
            partition: Some("second".into()),
            ..cursor("test.a", "3")
        };
        cursors.advance_database(other.clone());
        cursors.advance_database(cursor("test.a", "2"));
        assert_eq!(
            cursors.databases(),
            [cursor("test.a", "2"), cursor("test.b", "5"), other]
        );
    }

    #[tokio::test]
    async fn a_late_acknowledgement_keeps_the_cursor_of_the_file_at_its_old_path() {
        let home = tempfile::tempdir().expect("tempdir");
        ensure_host_id(home.path()).await.expect("host id");
        let cursors = CursorFile::load(home.path()).await.expect("loads");
        // `a.jsonl` was renamed while held, a new file took its path, and the held file's lines
        // were acknowledged after the new file's.
        let new = cursor("/t/a.jsonl", 20, Some(2), 9);
        cursors.advance([new.clone(), cursor("/t/a.jsonl", 10, Some(1), 4)]);
        cursors.save().await.expect("saves");
        let loaded = CursorFile::load(home.path()).await.expect("loads");
        let files = loaded.subscribe_files();
        let files = files.borrow();
        assert_eq!(files.iter().count(), 2);
        assert_eq!(files.get(&new.path, new.fingerprint), Some(&new));
    }

    #[test]
    fn a_file_that_lost_its_name_stays_without_it_when_its_last_lines_are_acknowledged() {
        let left = cursor("/t/a.jsonl", 10, Some(1), 4);
        let mut cursors = SavedCursors::from_iter([left.clone()]);
        cursors.mark_left(&[(left.path.clone(), left.fingerprint)]);

        let last = cursor("/t/a.jsonl", 10, Some(1), 9);
        cursors.insert(last.clone());

        let saved = cursors.get(&last.path, last.fingerprint).expect("saved");
        assert_eq!((saved.offset, saved.left), (9, Some(Left::Gone)));
    }

    // As when two folders' tailers read the file's last lines, or nothing was acknowledged yet.
    #[test]
    fn a_late_acknowledgement_gives_no_file_a_name_back_that_it_lost() {
        let moved = cursor("/archive/a.jsonl", 10, Some(1), 9);
        for saved in [None, Some(moved)] {
            let mut cursors: SavedCursors = saved.into_iter().collect();
            let late = cursor("/t/a.jsonl", 10, Some(1), 9);
            cursors.mark_left(&[(late.path.clone(), late.fingerprint)]);
            cursors.insert(late.clone());
            let saved = cursors.get(&late.path, late.fingerprint).expect("saved");
            assert_eq!(saved.left, Some(Left::Gone));
        }
    }

    /// As when a file's first lines and those of the file that took its name go out together.
    #[test]
    fn a_file_replaced_before_any_line_of_it_is_acknowledged_is_read_again_once_it_is_back() {
        let old = cursor("/t/a.jsonl", 10, Some(1), 9);
        let begins = |id: u128, file: &FileCursor, replaces: &str| FileCursor {
            reading: Some(FileReading {
                id: ReadingId::from_uuid(Uuid::from_u128(id)),
                began_unix_nanos: 1,
                replaces: [ReplacedReading {
                    file: LineFile::FileId(replaces.into()),
                    reading: None,
                    end: 9,
                }]
                .into(),
                is_closed: false,
            }),
            ..file.clone()
        };
        let new = begins(1, &cursor("/t/a.jsonl", 11, Some(2), 0), "10:1");
        let mut cursors = SavedCursors::default();
        assert!(cursors.begin(new).is_some());
        let mut later = cursors.clone();
        let left = |cursors: &SavedCursors| {
            let saved = cursors.get(&old.path, old.fingerprint);
            saved.expect("saved").left
        };
        cursors.insert(old.clone());
        assert_eq!(left(&cursors), Some(Left::Replaced));

        // Or it is back before that.
        later.begin(begins(2, &old, "11:2"));
        assert_eq!(left(&later), None);
    }

    #[tokio::test]
    async fn a_reading_replaces_the_one_its_file_had_where_it_was_before_it_moved() {
        let home = tempfile::tempdir().expect("tempdir");
        ensure_host_id(home.path()).await.expect("host id");
        let cursors = CursorFile::load(home.path()).await.expect("loads");
        let reading = |id: u128, replaces: &[ReplacedReading]| FileReading {
            id: ReadingId::from_uuid(Uuid::from_u128(id)),
            began_unix_nanos: 1,
            replaces: replaces.into(),
            is_closed: false,
        };
        let at = |path: &str, reading: &FileReading| FileCursor {
            reading: Some(reading.clone()),
            ..cursor(path, 10, Some(1), 0)
        };
        let first = ReplacedReading {
            file: LineFile::FileId("10:1".into()),
            reading: None,
            end: 4,
        };
        // Both tailers found the file written anew, and only the first line of each says so.
        let first_only = std::slice::from_ref(&first);
        let (here, there) = (reading(1, first_only), reading(2, first_only));
        let moved = at("/u/a.jsonl", &there);
        assert!(cursors.begin(at("/t/a.jsonl", &here)).is_some());
        let begun = cursors.begin(moved.clone()).expect("new");

        let last = ReplacedReading {
            reading: Some(here.id),
            end: u64::MAX,
            ..first.clone()
        };
        assert_eq!(*begun.replaces, [last, first]);
        assert!(
            begun.began_unix_nanos > there.began_unix_nanos,
            "the other tailer read until now"
        );
        let late = at("/t/a.jsonl", &here);
        cursors.advance([moved.clone(), late.clone()]);
        let files = cursors.subscribe_files();
        let saved = files.borrow().get(&moved.path, moved.fingerprint).cloned();
        let saved = saved.and_then(|saved| saved.reading).expect("saved");
        assert_eq!(saved, begun, "an acknowledged line knows less");
        assert_eq!(cursors.begin(moved), None, "it began before");

        let again = cursors.begin(late).expect("another took its place");
        let listed: Vec<_> = again.replaces.iter().map(|old| old.reading).collect();
        assert_eq!(listed, [Some(here.id), Some(there.id), None]);
    }

    #[tokio::test]
    async fn a_save_after_the_state_folder_is_deleted_writes_nothing() {
        let home = tempfile::tempdir().expect("tempdir");
        let state_dir = home.path().join("agent");
        ensure_host_id(&state_dir).await.expect("host id");
        let cursors = CursorFile::load(&state_dir).await.expect("loads");
        cursors.save().await.expect("saves");
        assert!(state_dir.join(CURSOR_FILE).exists());
        std::fs::remove_dir_all(&state_dir).expect("deletes the state folder");
        cursors
            .save()
            .await
            .expect("a save into a deleted folder succeeds");
        assert!(!state_dir.exists(), "the save recreated the state folder");
    }
}
