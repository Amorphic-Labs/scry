//! The agent's state folder: the host id and the cursor file, each written by rename.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::TryLockError;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use scry_pipeline::{AgentCursor, DatabaseCursor, FileCursor, FileFingerprint};
use scry_schema::{HostId, InvalidUuidError};
use thiserror::Error;
use tokio::sync::watch;
use tracing::debug;
use uuid::Uuid;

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

    /// Records that the collector acknowledged each cursor's file up to it, in order. Returns
    /// whether one moved back, as when its file was truncated and read again from its start.
    pub(crate) fn advance(&self, cursors: impl IntoIterator<Item = FileCursor>) -> bool {
        let mut moved_back = false;
        self.files.send_modify(|files| {
            for cursor in cursors {
                let offset = cursor.offset;
                let replaced = files.insert(cursor);
                moved_back |= replaced.is_some_and(|replaced| replaced.offset > offset);
            }
        });
        moved_back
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
pub(crate) struct SavedCursors(BTreeMap<CursorKey, FileCursor>);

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
}

impl fmt::Display for FileId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.inode, self.birth_unix_nanos)
    }
}

impl SavedCursors {
    /// Saves `cursor`, replacing the one its file had, which it returns.
    pub(crate) fn insert(&mut self, cursor: FileCursor) -> Option<FileCursor> {
        self.0
            .insert(CursorKey::new(&cursor.path, cursor.fingerprint), cursor)
    }

    /// The cursor of the file `fingerprint` at `path`.
    pub(crate) fn get(&self, path: &Path, fingerprint: FileFingerprint) -> Option<&FileCursor> {
        let cursor = self.0.get(&CursorKey::new(path, fingerprint))?;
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
        self.0.values()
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
    use scry_pipeline::{FileContext, FileFingerprint};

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
