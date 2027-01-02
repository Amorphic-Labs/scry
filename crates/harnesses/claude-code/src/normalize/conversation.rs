//! The conversation normalizers: transcript lines to sessions, turns, messages, calls,
//! request attempts, compactions and errors; OTel `api_request` events to the call's OTel facet and to
//! compaction calls, and `user_prompt` events to user messages, with failed requests and
//! compactions counted; hooks to turn and session ends; the OTel metrics no other surface
//! records to session metric points; and the usage cache to quota samples.

mod hook;
mod metric;
pub(crate) mod otel;
mod quota;
pub(crate) mod session_tokens;
pub(crate) mod transcript;
pub(crate) use transcript::live::follow;

use chrono::{DateTime, Utc};
use scry_pipeline::Normalizer;

pub(crate) use hook::READ_HOOKS;
pub(crate) use metric::ReadMetric;
#[cfg(test)]
pub(crate) use otel::DROPPED_PROMPT;
pub(crate) use otel::{REDACTED_PROMPT, ReadEvent};
use scry_schema::{
    ClaudeCodeApiRequestId, CoreTable, EventId, HarnessKind, LlmCallRow, NativeId, Owner,
    SessionId, StepHeader, StepStatus, TurnId,
};
pub(crate) use transcript::{
    EMPTY_ITERATIONS, EntryShape, FORK_COPY, NOT_RENDERED, ReadKind, RenderedAttachment,
    STREAM_CUT_CAUSE, ZERO_USAGE_COPY,
};

pub(crate) fn normalizers() -> Vec<Box<dyn Normalizer>> {
    vec![
        Box::new(transcript::TranscriptNormalizer::new()),
        Box::new(otel::OtelNormalizer::new()),
        Box::new(hook::HookNormalizer::new()),
        Box::new(metric::MetricNormalizer::new()),
        Box::new(quota::QuotaNormalizer::new()),
    ]
}

static KIND: HarnessKind = HarnessKind::ClaudeCode;

/// Who names every id these normalizers derive.
pub(crate) const fn owner() -> Owner<'static> {
    Owner::Harness(&KIND)
}

pub(crate) fn session_id(native: &NativeId) -> SessionId {
    SessionId::derive(owner(), &[native])
}

fn turn_id(native: &NativeId) -> TurnId {
    TurnId::derive(owner(), &[native])
}

/// The `event_id` of call `request_id`, which its end fact, OTel facet and iterations name.
pub(crate) fn call_id(request_id: &NativeId) -> EventId<LlmCallRow> {
    EventId::derive(owner(), &[request_id])
}

/// The `event_id` of the attempt row of `api-request` line `id`, which its call's
/// `claude_code_api_request_id` names.
pub(crate) fn attempt_id(id: &NativeId) -> ClaudeCodeApiRequestId {
    ClaudeCodeApiRequestId::derive(owner(), &[id])
}

/// The `event_id` of the message row of line `uuid`, which its children's `parent_event_id`
/// names.
fn message_id(uuid: &NativeId) -> EventId {
    EventId::derive_in(CoreTable::Message, owner(), &[uuid])
}

/// The step header of a step that starts at `start_time` and ends in a later record.
const fn open_step(
    session_id: SessionId,
    turn_id: Option<TurnId>,
    start_time: DateTime<Utc>,
) -> StepHeader {
    StepHeader {
        session_id,
        root_session_id: None,
        turn_id,
        parent_event_id: None,
        start_time,
        end_time: None,
        status: StepStatus::Unknown,
        trace_id: None,
        span_id: None,
    }
}

/// The step header of a step that ended well at `end_time`, `duration_ms` after it started,
/// which one record reports whole; it starts at `end_time` when the duration is unknown.
pub(crate) fn ended_step(
    session_id: SessionId,
    turn_id: Option<TurnId>,
    end_time: DateTime<Utc>,
    duration_ms: Option<u64>,
) -> StepHeader {
    let start_time = duration_ms
        .and_then(|ms| chrono::TimeDelta::try_milliseconds(i64::try_from(ms).ok()?))
        .and_then(|duration| end_time.checked_sub_signed(duration))
        .unwrap_or(end_time);
    StepHeader {
        end_time: Some(end_time),
        status: StepStatus::Ok,
        ..open_step(session_id, turn_id, start_time)
    }
}

/// A call's cache writes by lifetime (agentsview #1520), as both surfaces split them.
#[derive(Clone, Copy, Debug)]
struct CacheWrites {
    five_minutes: Option<u64>,
    one_hour: Option<u64>,
}

impl CacheWrites {
    /// The split of a reported `total` and its parts. Once either part is reported, a missing
    /// one is zero; a missing total is the parts' sum, unknown when that overflows; the 1-hour
    /// part is clamped to the total, and the rest is the 5-minute part. With no part reported,
    /// the total is a 5-minute write and the 1-hour part is unknown.
    fn split(total: Option<u64>, five_minutes: Option<u64>, one_hour: Option<u64>) -> Self {
        let parts = (five_minutes.is_some() || one_hour.is_some())
            .then(|| (five_minutes.unwrap_or(0), one_hour.unwrap_or(0)));
        let total = total.or_else(|| parts.and_then(|(five, one)| five.checked_add(one)));
        let one_hour = parts.map(|(_, one)| total.map_or(one, |total| one.min(total)));
        Self {
            five_minutes: total.map(|total| total - one_hour.unwrap_or(0)),
            one_hour,
        }
    }

    /// The split of `written` of these tokens, when it can only be one: they are all of them, or
    /// all of these last equally long.
    fn part(self, written: u64) -> Option<Self> {
        let (five_minutes, one_hour) = match (self.five_minutes?, self.one_hour?) {
            (five, one) if five + one == written => (five, one),
            (0, _) => (0, written),
            (_, 0) => (written, 0),
            _ => return None,
        };
        Some(Self {
            five_minutes: Some(five_minutes),
            one_hour: Some(one_hour),
        })
    }
}

#[cfg(test)]
pub(crate) mod records;
#[cfg(test)]
pub(crate) mod tests;
