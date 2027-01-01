//! Per-holder evidence for model calls and tools, without transcript text.

use crate::class::Column;
use crate::{
    EventId, InferenceGeo, ModelId, RowHeader, ServiceTier, SessionId, Speed, UsageSource,
};
use serde::{Deserialize, Serialize};

string_enum! {
    /// What one holder recorded.
    pub enum CallCopyKind {
        /// A provider request, possibly with a message tag.
        Request => "request",
        /// A message without a provider request id.
        Message => "message",
        /// A thread's running total, keyed by thread and cumulative buckets.
        RunningTotal => "running_total",
        /// A tool invocation.
        Tool => "tool",
        /// An unmarked line that can establish the session's age.
        Own => "own",
        /// A directive marking earlier lines as copies.
        CopiesEnd => "copies_end",
        /// A parent session.
        Parent => "parent",
        /// The tool that launched a subagent.
        LaunchedBy => "launched_by",
        /// A copied history missing its usage.
        CopiedWithoutCounts => "copied_without_counts",
        /// A running total already represented by a response record.
        CoveredTotal => "covered_total",
    }
}

string_enum! {
    /// The source and timing of a call observation.
    pub enum CallOrigin {
        /// A line written by the holder.
        Own => "own",
        /// A copy that kept its original timestamp.
        Copied => "copied",
        /// A copy stamped with the time of copying.
        Retimed => "retimed",
        /// A request's telemetry.
        Telemetry => "telemetry",
        /// Telemetry used when the session has no file call.
        SessionTelemetry => "session_telemetry",
        /// Telemetry used when the session has no file call of this model.
        ModelTelemetry => "model_telemetry",
    }
}

/// A version of a call in one session, or a fact needed to decide who owns it.
/// All six token counts are null when the record has no reading.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallCopyRow {
    /// The event id identifies this holder's version and part, even when the call id is shared.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session whose file or telemetry holds this record.
    pub session_id: SessionId,
    /// The version's id, shared by its base row and each ordered iteration.
    pub source_id: EventId,
    /// Which piece of evidence this row holds.
    pub kind: CallCopyKind,
    /// The shared call, message, total or tool id, or the launcher for a directive.
    pub call_id: Option<EventId>,
    /// A request's message tag. Zero means no message was recorded.
    pub message_key: u32,
    /// The original line's tag for a message without a request id.
    pub line_key: u32,
    /// The full byte offset in the holder's file, including repeated totals.
    pub source_offset: Option<u64>,
    /// Zero for the version itself. Iterations start at one.
    pub part: u32,
    /// Served model, falling back to the requested model.
    pub model: Option<ModelId>,
    /// Input outside the cache.
    pub input_uncached: Option<u64>,
    /// Input read from cache.
    pub cache_read: Option<u64>,
    /// Input written to the five-minute cache.
    pub cache_write_5m: Option<u64>,
    /// Input written to the one-hour cache.
    pub cache_write_1h: Option<u64>,
    /// Output, including reasoning.
    pub output: Option<u64>,
    /// Input written to a cache of unknown lifetime.
    pub cache_write_unspecified: Option<u64>,
    /// The reasoning part of output.
    pub output_reasoning: u64,
    /// Whether this reading was recorded or inferred from totals.
    pub source: UsageSource,
    /// Where the holder got this observation, including the reach of a telemetry fallback.
    pub origin: CallOrigin,
    /// Whether a reply reached its final block.
    pub is_finished: bool,
    /// The named source of a copy, or the parent for a parent record. A copied total belongs to this thread.
    pub copied_from: Option<SessionId>,
    /// Served speed or the requested speed.
    pub speed: Option<Speed>,
    /// Service tier as reported.
    pub service_tier: Option<ServiceTier>,
    /// Inference region as reported.
    pub region: Option<InferenceGeo>,
}

pub(super) const COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("source_id"),
    Column::meta("kind"),
    Column::meta("call_id"),
    Column::meta("message_key"),
    Column::meta("line_key"),
    Column::meta("source_offset"),
    Column::meta("part"),
    Column::meta("model"),
    Column::meta("input_uncached"),
    Column::meta("cache_read"),
    Column::meta("cache_write_5m"),
    Column::meta("cache_write_1h"),
    Column::meta("output"),
    Column::meta("cache_write_unspecified"),
    Column::meta("output_reasoning"),
    Column::meta("source"),
    Column::meta("origin"),
    Column::meta("is_finished"),
    Column::meta("copied_from"),
    Column::meta("speed"),
    Column::meta("service_tier"),
    Column::meta("region"),
];

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::CoreTable;
    use crate::entity::fixtures::{assert_round_trip, header, id, id_in};

    pub(crate) fn call_copy_row() -> CallCopyRow {
        CallCopyRow {
            header: header(CoreTable::CallCopy, "copy"),
            session_id: id("child"),
            source_id: id_in(CoreTable::CallCopy, "line"),
            kind: CallCopyKind::RunningTotal,
            call_id: Some(id_in(CoreTable::LlmCall, "total")),
            message_key: 0,
            line_key: 0,
            source_offset: Some(1 << 33),
            part: 0,
            model: Some("demo".parse().expect("model")),
            input_uncached: Some(4),
            cache_read: Some(0),
            cache_write_5m: None,
            cache_write_1h: None,
            output: Some(5),
            cache_write_unspecified: None,
            output_reasoning: 2,
            source: UsageSource::Recorded,
            origin: CallOrigin::Retimed,
            is_finished: true,
            copied_from: Some(id("parent")),
            speed: Some(Speed::Fast),
            service_tier: None,
            region: None,
        }
    }

    #[test]
    fn call_copy_round_trip() {
        assert_round_trip(CoreTable::CallCopy, &call_copy_row());
    }
}
