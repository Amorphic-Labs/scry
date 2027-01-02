//! Sources capture records on named streams.

use std::collections::BTreeMap;
use std::error::Error;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use scry_schema::{AttributeKey, HookId, StreamName};
use thiserror::Error;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::{AgentCursor, SessionExpiry};

/// Something the agent reads records from: a harness's custom surface or a connector.
#[async_trait]
pub trait Source: Send + Sync {
    /// What the source produces.
    fn descriptor(&self) -> &SourceDescriptor;

    /// Captures records until `ctx` is cancelled, resuming from its cursors.
    async fn run(&self, ctx: SourceCtx) -> Result<(), SourceError>;
}

/// What a source declares about itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceDescriptor {
    /// The streams it emits on, each prefixed by its owner.
    pub streams: Box<[StreamName]>,
}

/// A source that stopped on an error it couldn't recover from.
#[derive(Debug, Error)]
#[error("source stopped")]
pub struct SourceError {
    #[source]
    source: Box<dyn Error + Send + Sync>,
}

impl SourceError {
    /// Wraps the cause.
    pub fn new(source: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self {
            source: source.into(),
        }
    }
}

/// One captured record, before the agent wraps it as OTLP.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Captured {
    /// Its stream.
    pub stream: StreamName,
    /// The original bytes, unchanged.
    pub body: Box<[u8]>,
    /// Where it was read, which becomes `scry.cursor` or `scry.hook_id`. Once the collector
    /// acknowledges the record, the agent builds its cursor from this alone.
    pub position: Position,
    /// Record-level attributes the source adds, prefixed by their owner. `scry.*` keys are the
    /// agent's to write; a hook record's `scry.hook_id` travels in [`Position::Hook`].
    pub attributes: BTreeMap<AttributeKey, String>,
}

/// Where a captured record came from. A file is never a source's: the agent tails the files a
/// harness declares as `JsonlTail` surfaces itself, with its own cursors and holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Position {
    /// A row watermark in a database.
    Database {
        /// Local resume key for independent sequences in one stream. Never sent over OTLP.
        partition: Option<Box<str>>,
        /// The watermark.
        watermark: Box<str>,
    },
    /// One hook invocation, which has no position to resume from. The agent writes its id as
    /// `scry.hook_id` ([`envelope::HOOK_ID`](crate::envelope::HOOK_ID)).
    Hook {
        /// The id scry's hook command minted for the invocation.
        hook_id: HookId,
    },
    /// A live event stream with no position to resume from (an event-stream tap).
    Live,
}

/// The agent's side of a running source: where to resume, where to send records, and when
/// to stop.
#[derive(Debug)]
pub struct SourceCtx {
    resume: Box<[AgentCursor]>,
    sink: mpsc::Sender<Captured>,
    cancel: CancellationToken,
    expiry: Option<SessionExpiry>,
    empty_folder: PathBuf,
}

/// The agent stopped receiving a source's records.
#[derive(Debug, Error)]
#[error("the agent stopped receiving records")]
pub struct SinkClosedError;

impl SourceCtx {
    /// Builds a context; the agent owns `sink`'s receiver and the cursors.
    pub fn new(
        resume: Box<[AgentCursor]>,
        sink: mpsc::Sender<Captured>,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            resume,
            sink,
            cancel,
            expiry: None,
            empty_folder: PathBuf::from("/"),
        }
    }

    /// Names the agent's own empty folder, in place of the root folder.
    #[must_use]
    pub fn with_empty_folder(mut self, folder: PathBuf) -> Self {
        self.empty_folder = folder;
        self
    }

    /// Has the source leave out sessions that have expired.
    #[must_use]
    pub const fn with_expiry(mut self, expiry: Option<SessionExpiry>) -> Self {
        self.expiry = expiry;
        self
    }

    /// The acknowledged positions to resume from.
    pub fn resume(&self) -> &[AgentCursor] {
        &self.resume
    }

    /// When sessions expire; `None` while every session is kept. A source that reads sessions
    /// from a harness's own files MUST NOT send one with no activity since its cutoff, which the
    /// server would only delete again.
    pub const fn expiry(&self) -> Option<SessionExpiry> {
        self.expiry
    }

    /// The folder a source MUST start a harness's program in: one that holds nothing. A program
    /// started in the folder scry happens to run in reads that project's settings, which may name a
    /// command to run.
    pub fn empty_folder(&self) -> &Path {
        &self.empty_folder
    }

    /// Sends one record, waiting while the agent's bounded queue is full.
    pub async fn emit(&self, record: Captured) -> Result<(), SinkClosedError> {
        self.sink.send(record).await.map_err(|_| SinkClosedError)
    }

    /// Cancelled when the source must stop.
    pub const fn cancellation(&self) -> &CancellationToken {
        &self.cancel
    }
}

/// Whether `start_error`, from starting a harness binary, will recur until scry restarts.
///
/// True when the binary isn't there or can't be executed, false when a passing condition failed
/// the start, as a limit on open files or a binary mid-update.
pub fn is_lasting_start_error(start_error: &io::Error) -> bool {
    matches!(
        start_error.kind(),
        ErrorKind::NotFound | ErrorKind::PermissionDenied
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_missing_or_not_executable_binary_is_a_lasting_start_error() {
        // The raw errors are POSIX numbers, the same on Linux and macOS.
        let cases = [
            (io::Error::from(ErrorKind::NotFound), true),
            (io::Error::from_raw_os_error(2), true), // ENOENT
            (io::Error::from(ErrorKind::PermissionDenied), true),
            (io::Error::from_raw_os_error(13), true), // EACCES
            (io::Error::from(ErrorKind::ExecutableFileBusy), false),
            (io::Error::from_raw_os_error(26), false), // ETXTBSY, a binary mid-update
            (io::Error::from_raw_os_error(24), false), // EMFILE, too many open files
            (io::Error::from_raw_os_error(23), false), // ENFILE
            (io::Error::from(ErrorKind::ResourceBusy), false),
            (io::Error::from(ErrorKind::OutOfMemory), false),
        ];
        for (start_error, lasts) in cases {
            assert_eq!(
                is_lasting_start_error(&start_error),
                lasts,
                "{start_error:?}"
            );
        }
    }
}
