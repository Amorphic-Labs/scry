//! `core_claude_code_span`: every Claude Code OTel span scry stores, one row each.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::RowHeader;
use crate::class::Column;
use crate::name::check_non_empty;
use crate::{DecisionSource, EventId, PermissionDecision, Provider, SessionId, SpanId, TraceId};

string_enum! {
    /// Which Claude Code span a `core_claude_code_span` row is, by its span name.
    pub enum ClaudeCodeSpanKind {
        /// `claude_code.llm_request`: one logical model request, naming its call.
        LlmRequest => "claude_code.llm_request",
        /// `claude_code.tool`: a tool call from its permission check to its result, naming the
        /// call.
        Tool => "claude_code.tool",
        /// `claude_code.tool.blocked_on_user`: a tool call's permission check, by a rule, a hook
        /// or the person; a child of the call's `claude_code.tool` span.
        PermissionCheck => "claude_code.tool.blocked_on_user",
        /// `claude_code.interaction`: a turn, from the prompt to the end of its `Stop` hooks; the
        /// parent of the turn's main-chain `llm_request` and `tool` spans.
        Interaction => "claude_code.interaction",
    }
}

string_newtype! {
    /// Claude Code's own class of a shell command (`vcs`, `file_search`, `shell_builtin`).
    pub struct BashCommandClass, checked by check_non_empty;
}

string_newtype! {
    /// Where a Claude Code interaction's trace parent came from, as sent (`event`, `env`,
    /// `none`).
    pub struct TraceParentSource, checked by check_non_empty;
}

/// A `core_claude_code_span` row: one Claude Code span, keyed on its span id. Claude Code sends
/// spans only with its enhanced telemetry on.
///
/// A permission check and an interaction name no step; `scry_query`'s Claude Code span relations
/// reach their tool call and turn through `parent_span_id`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeCodeSpanRow {
    /// The row header; `event_id` is derived from the span id.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session the span ran in: the subagent's when `gen_ai.conversation.id` names one, else
    /// `session.id`. It places the row in a link unit.
    pub session_id: SessionId,
    /// The span name it was sent under.
    pub kind: ClaudeCodeSpanKind,
    /// The OTel trace id; the span relations join a span to its parent only within one trace.
    pub trace_id: TraceId,
    /// The OTel span id, which a child span's `parent_span_id` names.
    pub span_id: SpanId,
    /// Its parent span; null for a root.
    pub parent_span_id: Option<SpanId>,
    /// When the span started.
    pub start_time: DateTime<Utc>,
    /// When it ended.
    pub end_time: DateTime<Utc>,
    /// The step the span names: the call of an `llm_request` span, the tool call of a `tool`
    /// span; null on the other kinds.
    pub step_event_id: Option<EventId>,
    /// The API provider that served an `llm_request` span's call, as sent
    /// (`gen_ai.provider.name`: `anthropic`, `aws.bedrock`, `gcp.vertex_ai`).
    pub provider: Option<Provider>,
    /// A `tool` span's shell command class, on a shell call.
    pub bash_command_class: Option<BashCommandClass>,
    /// A permission check's decision (`accept`, `reject`).
    pub permission_decision: Option<PermissionDecision>,
    /// Who made it (`config`, `hook`, `user_temporary`, `user_reject`).
    pub decision_source: Option<DecisionSource>,
    /// An interaction's number among its process's prompts, from 1.
    pub interaction_sequence: Option<u64>,
    /// How many prompts the person queued into the interaction while it ran.
    pub queued_send_count: Option<u64>,
    /// Where an interaction's trace parent came from, as sent (`parent.source`: `event` for an
    /// SDK host's trace context, `env` for `TRACEPARENT`, `none`).
    pub trace_parent_source: Option<TraceParentSource>,
}

pub(super) const COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("kind"),
    Column::meta("trace_id"),
    Column::meta("span_id"),
    Column::meta("parent_span_id"),
    Column::meta("start_time"),
    Column::meta("end_time"),
    Column::meta("step_event_id"),
    Column::meta("provider"),
    Column::meta("bash_command_class"),
    Column::meta("permission_decision"),
    Column::meta("decision_source"),
    Column::meta("interaction_sequence"),
    Column::meta("queued_send_count"),
    Column::meta("trace_parent_source"),
];

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::CoreTable;
    use crate::entity::fixtures::{assert_round_trip, header, id, id_in, time};

    pub(crate) fn claude_code_span_row() -> ClaudeCodeSpanRow {
        ClaudeCodeSpanRow {
            header: header(CoreTable::ClaudeCodeSpan, "b7ad6b7169203331"),
            session_id: id("s-1"),
            kind: ClaudeCodeSpanKind::PermissionCheck,
            trace_id: "0af7651916cd43dd8448eb211c80319c"
                .parse()
                .expect("valid trace id"),
            span_id: "b7ad6b7169203331".parse().expect("valid span id"),
            parent_span_id: Some("a1b2c3d4e5f60718".parse().expect("valid span id")),
            start_time: time(1),
            end_time: time(2),
            step_event_id: Some(id_in(CoreTable::ToolCall, "tool-1")),
            provider: Some("anthropic".parse().expect("a provider")),
            bash_command_class: Some("vcs".parse().expect("a class")),
            permission_decision: Some("accept".parse().expect("a decision")),
            decision_source: Some("config".parse().expect("a source")),
            interaction_sequence: Some(3),
            queued_send_count: Some(0),
            trace_parent_source: Some("none".parse().expect("a source")),
        }
    }

    #[test]
    fn claude_code_span_round_trip() {
        assert_round_trip(CoreTable::ClaudeCodeSpan, &claude_code_span_row());
    }
}
