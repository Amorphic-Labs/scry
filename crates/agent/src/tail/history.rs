//! Read a listed file once, without a delivery queue, open-file budget or live state.

use std::io;
use std::time::SystemTime;

use scry_pipeline::{FileContext, FileFingerprint, Harness, JsonlTail, is_compressed};
use serde::{Deserialize, Serialize};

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
    offset: u64,
    newlines: u64,
    sample: u64,
    /// The attributes a caller must check before saving a position.
    pub context: FileContext,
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
        let previous = previous.filter(|p| p.fingerprint == self.fingerprint);
        if previous.is_some_and(|p| p.len == self.len && p.modified == self.modified) {
            return Ok(HistoryRead::Unchanged);
        }
        // A new line can finish a provisional reading at the old end. Revisit it with
        // its lookahead, just as on a cold read.
        let previous = previous.filter(|p| {
            !is_compressed(&self.path)
                && self.len > p.len
                && harness.following_line(&p.context).is_none()
        });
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
            modified: self.modified,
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
        let position = HistoryPosition {
            fingerprint: self.fingerprint,
            len: self.len,
            modified: self.modified,
            offset: tracked.offset,
            newlines: tracked.newlines.unwrap_or_default(),
            sample: tracked.seen.map_or(0, |seen| seen.sample),
            context: tracked.context,
        };
        Ok(
            if matches!(
                reader.destination,
                Destination::History { resumed: true, .. }
            ) {
                HistoryRead::Appended(position)
            } else {
                HistoryRead::Replaced(position)
            },
        )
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

    #[tokio::test]
    async fn a_scan_resumes_after_whole_records_and_forgets_a_rewritten_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("projects/one");
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("one.jsonl");
        fs::write(&path, b"{}{}\n{").unwrap();
        let harness = ClaudeCode::default();
        let surface = harness
            .def()
            .surfaces
            .iter()
            .find_map(|s| match s {
                SurfaceSpec::JsonlTail(t) => Some(t),
                _ => None,
            })
            .unwrap();
        let file = || {
            HistoryFiles::read(dir.path(), surface)
                .unwrap()
                .listed
                .pop()
                .unwrap()
        };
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
}
