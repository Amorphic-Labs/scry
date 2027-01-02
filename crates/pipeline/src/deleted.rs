//! The list of deleted sessions: a file outside the stores and their backups, which capture,
//! normalizing and a restore follow, so a deleted session stays deleted.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use chrono::{DateTime, Utc};
use scry_schema::{HarnessKind, SessionId, Sha256Hash};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use thiserror::Error;
use tokio::sync::watch;

use crate::NewerFormatError;

const ENTRY_FORMAT: u64 = 1;

/// A session to add to the list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletedSession {
    /// The session.
    pub session_id: SessionId,
    /// Its harness.
    pub harness: HarnessKind,
    /// When it was deleted.
    pub deleted_at: DateTime<Utc>,
    /// Why it was deleted.
    pub cause: DeletionCause,
    /// Whether its tokens and cost stay in the totals, without any of its text.
    pub keeps_usage: bool,
}

/// Why a session was deleted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeletionCause {
    /// A person asked. Only a person takes it back.
    Asked,
    /// It was idle for longer than sessions are kept. Once its harness writes to it again, it is
    /// idle no more and comes off the list.
    Expired,
}

/// One line of the file. A line is only ever added, so its number says what the list held when a
/// backup noted it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Line {
    number: u64,
    #[serde(flatten)]
    change: Change,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "change", rename_all = "snake_case")]
enum Change {
    /// The session was deleted.
    Deleted(DeletedSession),
    /// The session is recorded again.
    TakenBack {
        session_id: SessionId,
        taken_back_at: DateTime<Utc>,
    },
}

/// What the list holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listed {
    last_number: u64,
    sessions: Arc<BTreeMap<SessionId, (u64, DeletedSession)>>,
}

impl Listed {
    /// The number of the newest change, 0 while the list never held any.
    pub const fn last_number(&self) -> u64 {
        self.last_number
    }

    /// The deletion of `session`; `None` when it isn't deleted.
    pub fn get(&self, session: SessionId) -> Option<&DeletedSession> {
        self.sessions.get(&session).map(|(_, deleted)| deleted)
    }

    /// Whether no session is deleted.
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }

    /// The deleted sessions, by id.
    pub fn sessions(&self) -> impl Iterator<Item = &DeletedSession> {
        self.sessions.values().map(|(_, deleted)| deleted)
    }

    /// The sessions deleted after change `number`.
    pub fn since(&self, number: u64) -> impl Iterator<Item = &DeletedSession> {
        self.sessions
            .values()
            .filter(move |(at, _)| *at > number)
            .map(|(_, deleted)| deleted)
    }

    fn apply(&mut self, line: Line) {
        let Line { number, change } = line;
        self.last_number = number;
        match change {
            Change::Deleted(deleted) => {
                Arc::make_mut(&mut self.sessions).insert(deleted.session_id, (number, deleted));
            }
            Change::TakenBack { session_id, .. } => {
                Arc::make_mut(&mut self.sessions).remove(&session_id);
            }
        }
    }
}

/// The deleted sessions of one install, shared by the agent and the server. Its default keeps
/// them in memory alone.
#[derive(Debug, Default)]
pub struct DeletedSessions {
    path: Option<PathBuf>,
    listed: watch::Sender<Listed>,
    /// Held while a change is numbered and written.
    writing: Mutex<Journal>,
}

const RECOVERY: &str = "Restore copies of deleted-sessions.jsonl and deleted-sessions.sha256, or \
    move both files aside and start scry again. Without them, scry rebuilds the list from completed \
    purges in its database. A restored database cannot tell which sessions you deleted after the \
    backup was taken.";

/// The file of deleted sessions couldn't be used.
#[derive(Debug, Error)]
pub enum DeletedSessionsError {
    /// A newer entry must never be mistaken for a torn append.
    #[error(transparent)]
    NewerFormat(#[from] NewerFormatError),
    /// A previously synced deletion is missing or changed.
    #[error("the list of deleted sessions {path} changed or lost entries. {RECOVERY}")]
    Damaged {
        /// The list.
        path: PathBuf,
    },
    /// It couldn't be read.
    #[error("cannot read the list of deleted sessions {path}")]
    Read {
        /// The file.
        path: PathBuf,
        /// The cause.
        #[source]
        source: io::Error,
    },
    /// A line of it is no change the list knows.
    #[error("line {line_number} of the list of deleted sessions {path} doesn't parse. {RECOVERY}")]
    Parse {
        /// The file.
        path: PathBuf,
        /// The line, counted from 1.
        line_number: usize,
        /// The cause.
        #[source]
        source: serde_json::Error,
    },
    /// A change couldn't be written.
    #[error("cannot write the list of deleted sessions {path}")]
    Write {
        /// The file.
        path: PathBuf,
        /// The cause.
        #[source]
        source: io::Error,
    },
}

impl DeletedSessions {
    /// The directory of derived call lists beside this journal. A deletion
    /// invalidates every list because one file can hold several sessions.
    pub fn report_dir(path: &Path) -> PathBuf {
        path.with_file_name("report")
    }

    /// Remove unused call lists and interrupted writes while holding the journal
    /// directory lock. Leave other files in the folder alone.
    pub fn retain_report_lists(folder: &Path, keep: impl Fn(&Path) -> bool) -> io::Result<()> {
        for entry in fs::read_dir(folder)? {
            let file = entry?.path();
            if matches!(
                file.extension().and_then(|s| s.to_str()),
                Some("calls" | "new")
            ) && file.file_stem().is_some_and(|s| {
                s.len() == 64 && s.as_encoded_bytes().iter().all(u8::is_ascii_hexdigit)
            }) && !keep(&file)
            {
                fs::remove_file(file)?;
            }
        }
        Ok(())
    }

    /// Checks every entry before startup changes any files. The list itself must still be
    /// loaded after any previous writer has stopped.
    pub fn check_format(path: &Path) -> Result<(), DeletedSessionsError> {
        Self::read(path).map(drop)
    }

    fn read(path: &Path) -> Result<String, DeletedSessionsError> {
        // The next first append replaces a previous writer's interrupted first write.
        Self::read_entries(&path.with_extension("jsonl.new"))?;
        Self::read_entries(path)
    }

    fn read_entries(path: &Path) -> Result<String, DeletedSessionsError> {
        let text = match fs::read_to_string(path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(String::new()),
            Err(source) => {
                return Err(DeletedSessionsError::Read {
                    path: path.to_owned(),
                    source,
                });
            }
            Ok(text) => text,
        };
        // Include even an unterminated last entry, which append would otherwise truncate.
        for line in text.lines() {
            NewerFormatError::check(path, line.as_bytes(), ENTRY_FORMAT)?;
        }
        Ok(text)
    }

    /// Reads the list at `path`, which the first deletion creates. A last line cut short by a
    /// crash is left out: its deletion never counted as done.
    pub fn load(path: PathBuf) -> Result<Self, DeletedSessionsError> {
        let text = Self::read(&path)?;
        let parse_list = |text: &str| {
            parse(text).map_err(|(line_number, source)| DeletedSessionsError::Parse {
                path: path.clone(),
                line_number,
                source,
            })
        };
        let mut listed = parse_list(&text)?;
        let journal = Journal::read(&path, &text)
            .map_err(|source| DeletedSessionsError::Read {
                path: path.clone(),
                source,
            })?
            .ok_or_else(|| DeletedSessionsError::Damaged { path: path.clone() })?;
        // A crash can leave a whole line on disk before the receipt was replaced. In
        // particular, never apply a take-back whose caller got a write error.
        if journal.bytes < text.len() {
            let prefix = text
                .get(..journal.bytes)
                .ok_or_else(|| DeletedSessionsError::Damaged { path: path.clone() })?;
            listed = parse_list(prefix)?;
        }
        Ok(Self {
            path: Some(path),
            listed: watch::Sender::new(listed),
            writing: Mutex::new(journal),
        })
    }

    /// What the list holds now.
    pub fn listed(&self) -> watch::Ref<'_, Listed> {
        self.listed.borrow()
    }

    /// The list, which wakes the caller at each change.
    pub fn subscribe(&self) -> watch::Receiver<Listed> {
        self.listed.subscribe()
    }

    /// Adds `deleted`, on disk before this returns. A session already on the list keeps its
    /// entry unless a person overrides expiry or drops usage. Blocks on the file's write.
    pub fn add(&self, mut deleted: DeletedSession) -> Result<(), DeletedSessionsError> {
        self.change(|listed| {
            if let Some(before) = listed.get(deleted.session_id) {
                deleted.keeps_usage &= before.keeps_usage;
                if before.cause == DeletionCause::Asked {
                    deleted.cause = DeletionCause::Asked;
                }
                if before.keeps_usage == deleted.keeps_usage && before.cause == deleted.cause {
                    return None;
                }
            }
            Some(Change::Deleted(deleted))
        })
        .map(drop)
    }

    /// Takes `session` off the list, so what its harness writes of it from `now` on is recorded
    /// again. Says whether it was on it. Blocks on the file's write.
    pub fn take_back(
        &self,
        session: SessionId,
        now: DateTime<Utc>,
    ) -> Result<bool, DeletedSessionsError> {
        self.change(|listed| {
            listed.get(session).map(|_| Change::TakenBack {
                session_id: session,
                taken_back_at: now,
            })
        })
    }

    /// Resumes an expired session only if a person hasn't deleted it in the meantime.
    pub fn resume_expired(
        &self,
        session: SessionId,
        now: DateTime<Utc>,
    ) -> Result<bool, DeletedSessionsError> {
        self.change(|listed| {
            (listed.get(session)?.cause == DeletionCause::Expired).then_some(Change::TakenBack {
                session_id: session,
                taken_back_at: now,
            })
        })
    }

    /// Imports the last purge of each session into a new list as one change. A partial
    /// import would make the next start skip every remaining session.
    pub fn seed(&self, deleted: Vec<DeletedSession>) -> Result<(), DeletedSessionsError> {
        self.change(|listed| {
            assert_eq!(listed.last_number, 0, "seeding an existing list");
            deleted.into_iter().map(Change::Deleted)
        })
        .map(drop)
    }

    /// Writes the changes `decide` picks from the list as it stands, then publishes them.
    fn change<C: IntoIterator<Item = Change>>(
        &self,
        decide: impl FnOnce(&Listed) -> C,
    ) -> Result<bool, DeletedSessionsError> {
        let mut journal = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let lines: Vec<Line> = {
            let listed = self.listed.borrow();
            (listed.last_number + 1..)
                .zip(decide(&listed))
                .map(|(number, change)| Line { number, change })
                .collect()
        };
        if lines.is_empty() {
            return Ok(false);
        }
        if let Some(path) = &self.path {
            journal
                .append(path, &lines)
                .map_err(|source| DeletedSessionsError::Write {
                    path: path.clone(),
                    source,
                })?;
        }
        self.listed.send_modify(|listed| {
            for line in lines {
                listed.apply(line);
            }
        });
        // Publish before another writer takes the next number.
        drop(journal);
        Ok(true)
    }
}

/// The list `text`'s lines make, or the number of the first line that doesn't parse. A last line
/// without its line break was cut short and is left out.
fn parse(text: &str) -> Result<Listed, (usize, serde_json::Error)> {
    let whole = text.rfind('\n').map_or("", |end| &text[..end]);
    let mut listed = Listed::default();
    for (line_number, line) in (1..).zip(whole.lines()) {
        if !line.trim().is_empty() {
            let entry: Line = serde_json::from_str(line).map_err(|e| (line_number, e))?;
            if entry.number != listed.last_number + 1 {
                return Err((line_number, serde::de::Error::custom("out of sequence")));
            }
            listed.apply(entry);
        }
    }
    Ok(listed)
}

/// A synced prefix distinguishes a torn append from the loss of a completed deletion.
/// Keep its digest state so an append never rereads the preceding records.
#[derive(Debug, Default)]
struct Journal {
    bytes: usize,
    digest: Sha256,
}

impl Journal {
    fn read(path: &Path, text: &str) -> io::Result<Option<Self>> {
        let bytes = &text.as_bytes()[..text.rfind('\n').map_or(0, |end| end + 1)];
        let committed = match fs::read(path.with_extension("sha256")) {
            Ok(saved) => {
                let (len, hash): (usize, Sha256Hash) = serde_json::from_slice(&saved)?;
                let Some(prefix) = bytes.get(..len) else {
                    return Ok(None);
                };
                if !prefix.ends_with(b"\n") || Sha256Hash::of(prefix) != hash {
                    return Ok(None);
                }
                prefix
            }
            Err(e) if e.kind() == ErrorKind::NotFound => bytes,
            Err(e) => return Err(e),
        };
        Ok(Some(Self {
            bytes: committed.len(),
            digest: Sha256::new_with_prefix(committed),
        }))
    }

    fn append(&mut self, path: &Path, lines: &[Line]) -> io::Result<()> {
        // A report holds the same lock from reading the journal through saving
        // its lists. Clear even interrupted writes before committing a deletion.
        let dir = File::open(path.parent().unwrap_or(Path::new(".")))?;
        dir.lock()?;
        if lines.iter().any(|l| matches!(l.change, Change::Deleted(_))) {
            let folder = DeletedSessions::report_dir(path);
            if folder.try_exists()? && !folder.is_symlink() {
                DeletedSessions::retain_report_lists(&folder, |_| false)?;
                File::open(folder)?.sync_all()?;
            }
        }
        let first = path.with_extension("jsonl.new");
        let mut file = if self.bytes == 0 {
            new_file(&first)?
        } else {
            OpenOptions::new().append(true).open(path)?
        };
        if file.metadata()?.len() < self.bytes as u64 {
            return Err(io::Error::other(
                "the list of deleted sessions was truncated",
            ));
        }
        // Only this install's writer holds the lock. Discard a torn last write before retrying.
        file.set_len(self.bytes as u64)?;
        let mut json = Vec::new();
        for line in lines {
            serde_json::to_writer(&mut json, line)?;
            json.push(b'\n');
        }
        file.write_all(&json)?;
        file.sync_all()?;
        let bytes = self.bytes + json.len();
        let digest = self.digest.clone().chain_update(&json);
        let hash = Sha256Hash::from_bytes(digest.clone().finalize().into());
        let temp = path.with_extension("sha256.new");
        let mut saved = new_file(&temp)?;
        serde_json::to_writer(&mut saved, &(bytes, hash))?;
        saved.sync_all()?;
        if self.bytes == 0 {
            fs::rename(first, path)?;
        }
        fs::rename(temp, path.with_extension("sha256"))?;
        dir.sync_all()?;
        *self = Self { bytes, digest };
        Ok(())
    }
}

fn new_file(path: &Path) -> io::Result<File> {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use tempfile::tempdir;

    use super::*;

    fn session(byte: u8) -> SessionId {
        SessionId::from_bytes([byte; 16])
    }

    fn deleted(byte: u8, keeps_usage: bool) -> DeletedSession {
        DeletedSession {
            session_id: session(byte),
            harness: HarnessKind::ClaudeCode,
            deleted_at: DateTime::UNIX_EPOCH,
            cause: DeletionCause::Asked,
            keeps_usage,
        }
    }

    proptest! {
        // A person can edit the file: it parses to a list or an error, never a panic.
        #[test]
        fn parse_never_panics(text in any::<String>()) {
            drop(parse(&text));
        }
    }

    #[test]
    fn a_newer_first_write_survives_until_a_reader_understands_it() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("deleted-sessions.jsonl");
        let pending = path.with_extension("jsonl.new");
        let bytes = b"{\"format\":2}\n";
        fs::write(&pending, bytes).unwrap();
        assert!(matches!(
            DeletedSessions::load(path),
            Err(DeletedSessionsError::NewerFormat(_))
        ));
        assert_eq!(fs::read(pending).unwrap(), bytes);
    }

    #[test]
    fn a_newer_entry_cannot_be_applied_or_truncated_even_when_the_change_is_known() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("deleted-sessions.jsonl");
        let entry = br#"{"format":2,"number":1,"change":"taken_back","session_id":"00000000000000000000000000000001","taken_back_at":"2026-01-01T00:00:00Z"}"#;
        for ending in [b"\n".as_slice(), b""] {
            let bytes = [entry.as_slice(), ending].concat();
            fs::write(&path, &bytes).expect("writes");
            assert!(matches!(
                DeletedSessions::load(path.clone()),
                Err(DeletedSessionsError::NewerFormat(_))
            ));
            assert_eq!(fs::read(&path).expect("reads"), bytes);
        }
    }

    #[test]
    fn the_list_outlives_its_process_and_numbers_every_change() {
        let dir = tempdir().expect("a temporary folder");
        let path = dir.path().join("deleted-sessions.jsonl");
        let list = DeletedSessions::load(path.clone()).expect("a missing file is an empty list");
        assert!(list.listed().is_empty() && !path.exists());
        list.add(deleted(1, true)).expect("adds");
        list.add(deleted(2, true)).expect("adds");
        // Deleting one again changes nothing, and dropping the usage it kept does.
        list.add(deleted(1, true)).expect("adds");
        assert_eq!(list.listed().last_number(), 2);
        list.add(deleted(1, false)).expect("adds");
        list.add(deleted(1, true)).expect("adds");
        assert!(
            list.take_back(session(2), DateTime::UNIX_EPOCH)
                .expect("takes back")
        );
        assert!(
            !list
                .take_back(session(2), DateTime::UNIX_EPOCH)
                .expect("isn't on the list")
        );

        let read = DeletedSessions::load(path).expect("reads");
        assert_eq!(*read.listed(), *list.listed());
        let listed = read.listed();
        assert_eq!(listed.last_number(), 4);
        assert_eq!(listed.sessions().collect::<Vec<_>>(), [&deleted(1, false)]);
        assert_eq!(listed.since(2).count(), 1);
        assert_eq!(listed.since(3).count(), 0);
    }

    #[test]
    fn a_numbering_gap_or_a_truncated_committed_line_cannot_erase_a_deletion() {
        let dir = tempdir().expect("a temporary folder");
        let path = dir.path().join("deleted-sessions.jsonl");
        let list = DeletedSessions::load(path.clone()).expect("loads");
        list.add(deleted(1, true)).expect("adds");
        list.add(deleted(2, true)).expect("adds");
        let text = fs::read_to_string(&path).expect("reads");
        let (first, second) = text.split_once('\n').expect("two lines");
        for damaged in [
            second,
            first,
            &format!("{first}\n"),
            &text.replace("asked", "expired"),
        ] {
            fs::write(&path, damaged).expect("writes");
            assert!(DeletedSessions::load(path.clone()).is_err(), "{damaged}");
        }
        fs::remove_file(&path).expect("removes");
        assert!(DeletedSessions::load(path).is_err());
    }

    #[test]
    fn a_failed_take_back_cannot_publish_itself_on_restart() {
        let dir = tempdir().expect("a temporary folder");
        let path = dir.path().join("deleted-sessions.jsonl");
        let list = DeletedSessions::load(path.clone()).unwrap();
        list.add(deleted(1, true)).unwrap();
        fs::create_dir(path.with_extension("sha256.new")).unwrap();
        assert!(list.take_back(session(1), DateTime::UNIX_EPOCH).is_err());
        let read = DeletedSessions::load(path).unwrap();
        assert_eq!(read.listed().get(session(1)), Some(&deleted(1, true)));
    }

    #[test]
    fn a_persons_deletion_overrides_expiry_without_restoring_dropped_usage() {
        let list = DeletedSessions::default();
        let mut expired = deleted(1, false);
        expired.cause = DeletionCause::Expired;
        list.add(expired).expect("expires");
        list.add(deleted(1, true)).expect("deletes");
        assert!(
            !list
                .resume_expired(session(1), DateTime::UNIX_EPOCH)
                .unwrap()
        );
        assert_eq!(list.listed().get(session(1)), Some(&deleted(1, false)));
    }

    #[test]
    fn a_line_cut_short_is_dropped_and_a_damaged_one_is_refused() {
        let dir = tempdir().expect("a temporary folder");
        let path = dir.path().join("deleted-sessions.jsonl");
        let list = DeletedSessions::load(path.clone()).expect("loads");
        list.add(deleted(1, true)).expect("adds");
        let whole = fs::read_to_string(&path).expect("reads");

        fs::write(&path, format!("{whole}{{\"number\":2,\"cha")).expect("writes");
        let list = DeletedSessions::load(path.clone()).expect("loads");
        list.add(deleted(2, true)).expect("adds");
        let read = DeletedSessions::load(path.clone()).expect("the cut line is gone");
        assert_eq!(read.listed().sessions().count(), 2);

        fs::write(&path, format!("not a change\n{whole}")).expect("writes");
        let refused = DeletedSessions::load(path).expect_err("refuses");
        assert!(
            matches!(refused, DeletedSessionsError::Parse { line_number: 1, .. }),
            "{refused}"
        );
    }
}
