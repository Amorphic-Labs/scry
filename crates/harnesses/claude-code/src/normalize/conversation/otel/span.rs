//! Claude Code's OTel spans, as 2.1.312 sends them, to `core_claude_code_span` rows: a model
//! request, a tool call, its permission check and a turn's interaction, each keyed on its span.

use std::collections::BTreeMap;

use scry_pipeline::{MapOutcome, MappedRows, RawSpan, RowContext};
use scry_schema::{ClaudeCodeSpanKind, ClaudeCodeSpanRow, CoreRow, CoreTable, EventId, NativeId};

use super::Place;
use crate::normalize::conversation::{call_id, owner};
use crate::normalize::tools::tool_call_id;

/// A span's `core_claude_code_span` row, in the session or subagent it ran in
/// (`capture::ids`). An `llm_request` span names its call by `request_id`, and a `tool` span its
/// tool call by `tool_use_id`; a request the API gave no id has no `request_id`, and its row
/// names no call, while a failed one that has an id names a call no record writes. From 2.1.347
/// `gen_ai.response.id` is the message's id instead of a copy of `request_id`. A span without a
/// session, with a duration or end [`RawSpan::end`] can't compute, or with a count that isn't a
/// number is malformed.
pub(super) fn span_row(record: RowContext<'_>, span: &RawSpan) -> MapOutcome {
    let attribute = |key: &str| span.attributes.get(key).map(String::as_str);
    let native = |key: &str| attribute(key).and_then(|id| id.parse::<NativeId>().ok());
    let count = |key: &str| attribute(key).map(str::parse::<u64>).transpose();
    let Ok(kind) = span.name.parse::<ClaudeCodeSpanKind>() else {
        return MapOutcome::Unmapped;
    };
    let (Some(place), Some(end_time), Ok(interaction_sequence), Ok(queued_send_count)) = (
        Place::of(record.raw()),
        span.end(),
        count("interaction.sequence"),
        count("queued_sends"),
    ) else {
        return MapOutcome::Malformed;
    };
    let step_event_id = match kind {
        ClaudeCodeSpanKind::LlmRequest => {
            native("request_id").map(|request_id| call_id(&request_id).into())
        }
        ClaudeCodeSpanKind::Tool => native("tool_use_id").map(|id| tool_call_id(&id)),
        ClaudeCodeSpanKind::PermissionCheck | ClaudeCodeSpanKind::Interaction => None,
    };
    let mut attributes = BTreeMap::new();
    if kind == ClaudeCodeSpanKind::LlmRequest
        && let Some(output_type) = attribute("gen_ai.output.type").filter(|value| !value.is_empty())
    {
        attributes.insert("gen_ai.output.type".to_owned(), output_type.to_owned());
    }
    let row = ClaudeCodeSpanRow {
        header: record.header(
            EventId::for_span(
                CoreTable::ClaudeCodeSpan,
                owner(),
                &span.trace_id,
                &span.span_id,
            ),
            span.start,
            attributes,
        ),
        session_id: place.session,
        kind,
        trace_id: span.trace_id.clone(),
        span_id: span.span_id.clone(),
        parent_span_id: span.parent_span_id.clone(),
        start_time: span.start,
        end_time,
        step_event_id,
        provider: attribute("gen_ai.provider.name")
            .filter(|_| kind == ClaudeCodeSpanKind::LlmRequest)
            .and_then(|provider| provider.parse().ok()),
        bash_command_class: attribute("bash_command_class").and_then(|class| class.parse().ok()),
        permission_decision: attribute("decision").and_then(|decision| decision.parse().ok()),
        decision_source: attribute("source").and_then(|source| source.parse().ok()),
        interaction_sequence,
        queued_send_count,
        trace_parent_source: attribute("parent.source").and_then(|source| source.parse().ok()),
    };
    MapOutcome::Mapped(MappedRows::from(CoreRow::ClaudeCodeSpan(Box::new(row))))
}
