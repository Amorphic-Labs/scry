//! Capture, normalize and link seams: sources, raw records, normalizers, linkers, the agent
//! cursor, the OTLP envelope, and the harness and connector contracts.

pub mod envelope;

/// `#[async_trait]` for `Source` and `Harness` impls, so harness and connector crates depend
/// only on stem crates.
pub use async_trait::async_trait;

mod calls;
mod cursor;
mod deleted;
mod expiry;
mod failure;
mod fields;
pub mod fixture;
mod harness;
mod inventory;
mod link;
mod live;
mod normalize;
mod raw;
mod repair;
mod replaced;
mod shell;
mod source;
#[cfg(any(test, feature = "test-util"))]
pub mod test_util;
mod uncounted;
mod unread;

pub use calls::{CallReading, CallStream, billing_id, call_tokens};
pub use cursor::{
    AgentCursor, ClosedReading, DatabaseCursor, FileContext, FileCursor, FileFingerprint,
    FileReading, Left, LineFile, ReadingId, ReplacedReading,
};
pub use deleted::{DeletedSession, DeletedSessions, DeletedSessionsError, DeletionCause, Listed};
pub use expiry::{InvalidSessionExpiryError, SessionExpiry};
pub use failure::message_template;
pub use fields::{ExtraField, Field, FieldFate};
pub use harness::{
    Connector, Detection, DuplicateRangeStartError, Harness, HarnessDef, HookSurface, HostContext,
    Install, JsonlTail, NativeIds, OtlpSurface, RootSpec, Roots, SettingCheck, SurfaceSpec,
    TelemetryPlan, VersionRange, VersionRanges, is_compressed, milliseconds, record_session,
    record_text_session, seconds, token_count, version_output,
};
pub use inventory::{
    Counted, FlagCheck, KindDeclaration, Normalized, RecordOutcome, SetupFlag, StreamInventory,
    WriterOutcome, metric_kind, record_rows,
};
pub use link::{FileLine, LinkInput, Linker, RawLines, Related, SessionLines};
pub use live::{
    Answer, FileAsk, HookFact, HookFold, LiveReader, LiveReading, LiveStatus, Liveness,
    StartedWork, StateFacts, TurnEnding, TurnFold, session_state,
};
pub use normalize::{
    MapOutcome, MappedRows, Normalizer, RowContext, RuleName, SkipRule, SkippedRecord,
};
pub use raw::{
    RawInput, RawLog, RawMetric, RawRecord, RawSignal, RawSpan, RawSpanEvent,
    is_tracing_default_name,
};
pub use repair::repaired_line;
pub use replaced::{HostReading, LINE_KEYS, Marks, REPLACED_RULE, Replacement};
pub use shell::shell_row;
pub use source::{
    Captured, Position, SinkClosedError, Source, SourceCtx, SourceDescriptor, SourceError,
    is_lasting_start_error,
};
pub use unread::{UnreadPath, UnreadPathReason, UnreadPaths};
