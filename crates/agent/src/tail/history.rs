//! Read a listed file once, without a delivery queue, open-file budget or live state.

use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::time::SystemTime;

use scry_pipeline::{FileContext, FileFingerprint, Harness, JsonlTail, is_compressed};
use scry_schema::Sha256Hash;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tokio::io::AsyncReadExt as _;

use super::{Destination, FileReader, HistoryFile, ReadError, Seen, Tracked, open_as};

/// One complete record. The body borrows the read buffer for this visit only.
pub struct HistoryLine<'a> {
    /// Repaired JSON, absent for a body larger than the collector accepts.
    pub body: Option<&'a str>,
    /// Harness attributes to stamp on the record.
    pub context: &'a FileContext,
    /// Byte position in the uncompressed file.
    pub offset: u64,
    /// Physical line number, starting at one.
    pub number: u64,
}

/// Where a one-shot scan stopped, including the evidence needed to recognize a rewrite.
#[derive(Debug, Serialize, Deserialize)]
pub struct HistoryPosition {
    fingerprint: FileFingerprint,
    len: u64,
    modified: Option<SystemTime>,
    changed: (i64, i64),
    digest: Option<Sha256Hash>,
    offset: u64,
    newlines: u64,
    sample: u64,
    /// The attributes a caller must check before saving a position.
    pub context: FileContext,
}

// A rewrite followed by an append can preserve both samples the live tailer
// checks. Verify the consumed bytes before reusing any of the saved calls.
#[derive(Default)]
pub(super) struct Prefix {
    hash: Sha256,
    complete: bool,
}

impl Prefix {
    pub(super) fn add(&mut self, bytes: &[u8]) {
        self.hash.update(bytes);
        self.complete = bytes.ends_with(b"\n");
    }

    fn digest(&self) -> Option<Sha256Hash> {
        // Appending can turn an unterminated JSON object into a damaged line.
        self.complete
            .then(|| Sha256Hash::from_bytes(self.hash.clone().finalize().into()))
    }

    async fn matches(
        &mut self,
        file: &mut tokio::fs::File,
        old: &HistoryPosition,
    ) -> io::Result<bool> {
        let mut before = file.take(old.offset);
        let mut buffer = vec![0; 256 * 1024];
        while before.limit() != 0 {
            let n = before.read(&mut buffer).await?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            self.add(&buffer[..n]);
        }
        Ok(self.digest() == old.digest)
    }
}

/// How a scan changes the previous list. Discard all visits on a read error.
#[derive(Debug)]
pub enum HistoryRead {
    /// No visits. Keep the list and its position.
    Unchanged,
    /// Keep the old list before the new records.
    Appended(HistoryPosition),
    /// Only the new records belong to this file.
    Replaced(HistoryPosition),
}

impl HistoryFile {
    /// Visit complete lines in file order. Pass the position for this path and reader version.
    pub async fn read(
        &self,
        harness: &dyn Harness,
        surface: &JsonlTail,
        previous: Option<&HistoryPosition>,
        mut visit: impl FnMut(HistoryLine<'_>) + Send,
    ) -> io::Result<HistoryRead> {
        // An unreadable file must disappear from totals even on a cache hit.
        let mut file = open_as(&self.path, self.fingerprint)
            .await
            .ok_or(io::ErrorKind::NotFound)?;
        // A writer can restore mtime or keep writing between the listing and open.
        let before = file.metadata().await?;
        let changed = (before.ctime(), before.ctime_nsec());
        let len = before.len();
        let modified = before.modified().ok();
        let mut previous = previous.filter(|p| p.fingerprint == self.fingerprint);
        if previous.is_some_and(|p| p.len == len && p.modified == modified && p.changed == changed)
        {
            return Ok(HistoryRead::Unchanged);
        }
        // A new line can finish a provisional reading at the old end. Revisit it with
        // its lookahead, just as on a cold read.
        previous = previous.filter(|p| {
            !is_compressed(&self.path)
                && len > p.len
                && p.digest.is_some()
                && harness.following_line(&p.context).is_none()
        });
        let mut prefix = Prefix::default();
        if let Some(old) = previous
            && !prefix.matches(&mut file, old).await?
        {
            previous = None;
        }
        let mut tracked = Tracked {
            session: None,
            path: self.path.clone(),
            offset: previous.map_or(0, |p| p.offset),
            newlines: Some(previous.map_or(0, |p| p.newlines)),
            partial_end: 0,
            seen: previous.map(|p| Seen {
                sample: p.sample,
                modified: p.modified,
            }),
            context: previous.map_or_else(FileContext::default, |p| p.context.clone()),
            reading: None,
            was_missing: false,
            modified,
            file: None,
            is_finished: false,
            read_failed: false,
        };
        let mut reader = FileReader {
            harness,
            surface,
            destination: Destination::History {
                visit: &mut visit,
                resumed: false,
                prefix: &mut prefix,
            },
        };
        match reader
            .read_lines(&mut file, self.fingerprint, &mut tracked)
            .await
        {
            Ok(_) => {}
            Err(ReadError::Read(error)) => return Err(error),
            Err(ReadError::Sink(_)) => unreachable!("a visit has no queue"),
        }
        let resumed = matches!(
            reader.destination,
            Destination::History { resumed: true, .. }
        );
        // Discard the visits if the path was replaced or the read spanned a write.
        let after = tokio::fs::metadata(&self.path).await?;
        if (before.dev(), before.ino()) != (after.dev(), after.ino())
            || len != after.len()
            || changed != (after.ctime(), after.ctime_nsec())
            || modified != after.modified().ok()
        {
            return Err(io::Error::other("history changed during the read"));
        }
        let position = HistoryPosition {
            fingerprint: self.fingerprint,
            len,
            modified,
            changed,
            digest: prefix.digest(),
            offset: tracked.offset,
            newlines: tracked.newlines.unwrap_or_default(),
            sample: tracked.seen.map_or(0, |seen| seen.sample),
            context: tracked.context,
        };
        Ok(if resumed {
            HistoryRead::Appended(position)
        } else {
            HistoryRead::Replaced(position)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HistoryFiles;
    use scry_harness_claude_code::ClaudeCode;
    use scry_pipeline::SurfaceSpec;
    use std::fs;
    use std::io::Write as _;

    fn surface(harness: &ClaudeCode) -> &JsonlTail {
        harness
            .def()
            .surfaces
            .iter()
            .find_map(|s| match s {
                SurfaceSpec::JsonlTail(t) => Some(t),
                _ => None,
            })
            .unwrap()
    }

    fn listed(dir: &tempfile::TempDir, surface: &JsonlTail) -> HistoryFile {
        HistoryFiles::read(dir.path(), surface)
            .unwrap()
            .listed
            .pop()
            .unwrap()
    }

    #[tokio::test]
    async fn a_scan_resumes_after_whole_records_and_forgets_a_rewritten_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("projects/one");
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("one.jsonl");
        fs::write(&path, b"{}{}\n{").unwrap();
        let harness = ClaudeCode::default();
        let surface = surface(&harness);
        let file = || listed(&dir, surface);
        let mut lines = Vec::new();
        let mut visit = |line: HistoryLine<'_>| lines.push((line.number, line.offset));
        let HistoryRead::Replaced(position) = file()
            .read(&harness, surface, None, &mut visit)
            .await
            .unwrap()
        else {
            panic!("first scan")
        };
        assert!(matches!(
            file()
                .read(&harness, surface, Some(&position), &mut visit)
                .await
                .unwrap(),
            HistoryRead::Unchanged
        ));
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"}\n")
            .unwrap();
        let HistoryRead::Appended(position) = file()
            .read(&harness, surface, Some(&position), &mut visit)
            .await
            .unwrap()
        else {
            panic!("the partial record finished")
        };
        fs::write(&path, b"{\"new\":true}\n").unwrap();
        assert!(matches!(
            file()
                .read(&harness, surface, Some(&position), &mut visit)
                .await
                .unwrap(),
            HistoryRead::Replaced(_)
        ));
        assert_eq!(lines, [(1, 0), (1, 2), (2, 5), (1, 0)]);
    }

    #[tokio::test]
    async fn changed_files_never_reuse_stale_calls_or_publish_mixed_reads() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("projects/one");
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("one.jsonl");
        let harness = ClaudeCode::default();
        let surface = surface(&harness);
        let file = || listed(&dir, surface);
        let ends = "{}\n".repeat(100);
        fs::write(&path, format!("{ends}1\n{ends}")).unwrap();
        let listed = file();
        let HistoryRead::Replaced(old) =
            listed.read(&harness, surface, None, |_| {}).await.unwrap()
        else {
            panic!("first scan")
        };
        let changed = || {
            let file = fs::metadata(&path).unwrap();
            (file.ctime(), file.ctime_nsec())
        };
        let before = changed();
        // The clock behind a file's change time can stand still for 10 ms.
        while changed() == before {
            fs::write(&path, format!("{ends}2\n{ends}")).unwrap();
        }
        fs::File::open(&path)
            .unwrap()
            .set_modified(old.modified.unwrap())
            .unwrap();
        assert!(matches!(
            listed
                .read(&harness, surface, Some(&old), |_| {})
                .await
                .unwrap(),
            HistoryRead::Replaced(_)
        ));
        fs::write(&path, format!("{ends}3\n{ends}4\n")).unwrap();
        assert!(matches!(
            file()
                .read(&harness, surface, Some(&old), |_| {})
                .await
                .unwrap(),
            HistoryRead::Replaced(_)
        ));
        let read = file()
            .read(&harness, surface, None, |line| {
                if line.number == 1 {
                    fs::write(&path, b"{}\n").unwrap();
                }
            })
            .await;
        assert!(read.is_err());
    }
}
