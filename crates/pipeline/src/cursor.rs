//! The agent's read positions, kept in one local file per host.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use scry_schema::{AttributeKey, HarnessVersion, StreamName};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Where the agent has read up to in one source. It advances only after the collector
/// acknowledged every record behind it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentCursor {
    /// A tailed file.
    File(FileCursor),
    /// A polled database.
    Database(DatabaseCursor),
}

/// A tailed file's position and context.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileCursor {
    /// The file.
    pub path: PathBuf,
    /// The file's identity, so a renamed file keeps its cursor and a replaced one starts from 0.
    pub fingerprint: FileFingerprint,
    /// The byte offset after the last acknowledged record, in decompressed bytes for a
    /// compressed file.
    pub offset: u64,
    /// The context the harness module keeps for the file, as of `offset`.
    pub context: FileContext,
    /// The reading the offset belongs to, once the file was written anew; `None` in its first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reading: Option<FileReading>,
    /// How the file lost its name, if it did: a file that takes the name after that replaces nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<Left>,
}

/// How a file lost its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Left {
    /// It was deleted or moved.
    Gone,
    /// Another file took the name, so its records may be replaced: if it comes back, it is read
    /// again.
    Replaced,
}

/// The id of one reading of a file that was written anew, random so no two readings share one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ReadingId(Uuid);

impl ReadingId {
    /// Wraps a reading's UUID.
    pub const fn from_uuid(id: Uuid) -> Self {
        Self(id)
    }
}

impl fmt::Display for ReadingId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A reading of a file from its start because the file was written anew.
///
/// A file's first reading has none: its host and file id already name its lines, also those an
/// agent sent before readings had ids.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileReading {
    /// What its lines carry as `scry.reading`.
    pub id: ReadingId,
    /// When the agent found the file written anew. Every line of an earlier reading was read before.
    pub began_unix_nanos: u64,
    /// Every earlier reading the agent knows of.
    pub replaces: Arc<[ReplacedReading]>,
    /// Whether the collector acknowledged the reading's [`ClosedReading`].
    #[serde(default)]
    pub is_closed: bool,
}

/// A file as its lines name it. Its path is given only where nothing else names it, so it isn't kept
/// past its session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineFile {
    /// By `scry.file_id`.
    FileId(Box<str>),
    /// By `scry.file`, on a file system that keeps no birth times.
    Path(PathBuf),
}

/// An earlier reading of a file that was written anew, as its lines name it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplacedReading {
    /// The file.
    #[serde(flatten)]
    pub file: LineFile,
    /// The `scry.reading` of its lines; `None` for a file's first reading.
    pub reading: Option<ReadingId>,
    /// Each of its lines starts before this byte.
    pub end: u64,
}

/// What the agent says once the collector acknowledged every line of a file written anew: how
/// much the reading holds, so the server can tell that it stored all of it, and what it replaces.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClosedReading {
    /// The reading.
    pub reading: ReadingId,
    /// The stream of its lines.
    pub stream: StreamName,
    /// How many lines it sent, blank lines not counted.
    pub lines: u64,
    /// Each of those lines starts before this byte.
    pub bytes: u64,
    /// [`FileReading::began_unix_nanos`].
    pub began_unix_nanos: u64,
    /// [`FileReading::replaces`].
    pub replaces: Arc<[ReplacedReading]>,
}

/// A file's device, inode and birth time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FileFingerprint {
    /// The device number.
    pub device: u64,
    /// The inode number.
    pub inode: u64,
    /// When the file was created, in nanoseconds since the Unix epoch, so a new file that reuses
    /// a deleted file's inode is another file. `None` where the file system keeps no birth time.
    pub birth_unix_nanos: Option<u64>,
}

/// A polled database's position.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatabaseCursor {
    /// The stream the database feeds.
    pub stream: StreamName,
    /// Independently ordered source within the stream, or `None` for one sequence.
    pub partition: Option<Box<str>>,
    /// The last acknowledged row watermark, sent as `scry.cursor`.
    pub watermark: Box<str>,
}

/// What a harness module knows about a file from records already read in it.
///
/// The agent stamps it as resource attributes on every later record from the file: the
/// harness version as `scry.harness_version`, and harness-owned keys such as
/// `codex.thread_service_tier`. A harness can't set another `scry.*` key.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileContext {
    harness_version: Option<HarnessVersion>,
    entries: BTreeMap<AttributeKey, String>,
    // Keep the last time in the cursor. Sending it on every line would split every resource batch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_time: Option<chrono::DateTime<chrono::Utc>>,
}

impl FileContext {
    /// Remember the file's latest timestamp. Stamp it only on lines that lack one.
    pub fn remember_time(&mut self, at: Option<chrono::DateTime<chrono::Utc>>, key: &AttributeKey) {
        self.remove(key);
        if let Some(at) = at.filter(|t| t.timestamp_nanos_opt().is_some()) {
            self.last_time = Some(at);
        } else if let Some(last) = self.last_time {
            self.set(key.clone(), last.to_rfc3339());
        }
    }

    /// Sets the harness version that wrote the file's later records.
    pub fn set_harness_version(&mut self, version: HarnessVersion) {
        self.harness_version = Some(version);
    }

    /// Sets one harness-owned attribute, replacing its previous value.
    pub fn set(&mut self, key: AttributeKey, value: String) {
        self.entries.insert(key, value);
    }

    /// Drops one harness-owned attribute, so the line whose context drops it and every later
    /// line carry none.
    pub fn remove(&mut self, key: &AttributeKey) {
        self.entries.remove(key);
    }

    /// The harness version, once a record named it.
    pub const fn harness_version(&self) -> Option<&HarnessVersion> {
        self.harness_version.as_ref()
    }

    /// One harness-owned attribute's value.
    pub fn get(&self, key: &AttributeKey) -> Option<&str> {
        self.entries.get(key).map(String::as_str)
    }

    /// Every harness-owned attribute, in key order.
    pub fn iter(&self) -> impl Iterator<Item = (&AttributeKey, &str)> {
        self.entries
            .iter()
            .map(|(key, value)| (key, value.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_removed_attribute_is_gone_and_the_others_stay() {
        let tier: AttributeKey = "codex.thread_service_tier".parse().expect("valid key");
        let mode: AttributeKey = "synthetic.mode".parse().expect("valid key");
        let mut context = FileContext::default();
        context.set(tier.clone(), "priority".to_owned());
        context.set(mode.clone(), "fast".to_owned());
        context.remove(&tier);
        assert_eq!(context.get(&tier), None);
        assert_eq!(context.get(&mode), Some("fast"));
    }

    #[test]
    fn a_cursor_without_a_timestamp_preserves_its_context_until_the_next_dated_line() {
        let saved = r#"{"harness_version":"1.0.0","entries":{"synthetic.mode":"fast"}}"#;
        let mut context: FileContext = serde_json::from_str(saved).expect("an older cursor");
        let key: AttributeKey = "synthetic.preceding_time".parse().expect("valid key");
        context.remember_time(None, &key);
        assert_eq!(serde_json::to_string(&context).expect("a cursor"), saved);
        let time = chrono::DateTime::UNIX_EPOCH;
        context.remember_time(Some(time), &key);
        assert_eq!(context.get(&key), None);
        let saved = serde_json::to_vec(&context).expect("a cursor");
        let mut resumed: FileContext = serde_json::from_slice(&saved).expect("a saved cursor");
        resumed.remember_time(None, &key);
        assert_eq!(resumed.get(&key), Some(time.to_rfc3339().as_str()));
    }

    #[test]
    fn cursor_file_round_trip() {
        let mut context = FileContext::default();
        context.set_harness_version("1.0.0".parse().expect("valid version"));
        context.set(
            "synthetic.mode".parse().expect("valid key"),
            "fast".to_owned(),
        );
        let cursors = vec![
            AgentCursor::File(FileCursor {
                path: PathBuf::from("/data/synthetic/s-1.jsonl"),
                fingerprint: FileFingerprint {
                    device: 64769,
                    inode: 1_234_567,
                    birth_unix_nanos: Some(1_767_323_045_000_000_000),
                },
                offset: 8192,
                context,
                reading: None,
                left: None,
            }),
            AgentCursor::Database(DatabaseCursor {
                stream: "atuin.history".parse().expect("valid stream"),
                partition: None,
                watermark: "1767323045000000000".into(),
            }),
        ];
        let json = serde_json::to_string(&cursors).expect("serializes");
        let back: Vec<AgentCursor> = serde_json::from_str(&json).expect("deserializes");
        assert_eq!(back, cursors);
    }
}
