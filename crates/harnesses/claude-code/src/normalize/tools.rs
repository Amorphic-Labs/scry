//! The tools normalizers: tool calls, their ends, session events and artifacts from transcript
//! lines, hook runs and the permission waits they start from hook payloads, and the waits' ends
//! from OTel.

mod category;
mod hook;
pub(crate) use hook::hook_fact;
mod otel;
mod transcript;

pub(crate) use otel::ReadEvent;
pub(crate) use transcript::{ReadKind, stored_results};

use chrono::{DateTime, Utc};
use scry_pipeline::{NativeIds, Normalizer};
use scry_schema::{
    ClaudeCodeToolHookEvent, CoreTable, DecisionSource, EventId, HarnessKind, HookEvent, NativeId,
    Owner, SessionId, StepHeader, StepStatus, TurnId,
};

pub(crate) fn normalizers() -> Vec<Box<dyn Normalizer>> {
    vec![
        Box::new(transcript::TranscriptNormalizer::new()),
        Box::new(hook::HookNormalizer::new()),
        Box::new(otel::OtelNormalizer::new()),
    ]
}

/// Every id this harness derives is keyed by its kind.
pub(crate) const OWNER: Owner<'static> = Owner::Harness(&HarnessKind::ClaudeCode);

/// Attribute key for the SHA-256 digest of the tool name and raw input on a pre-hook
/// and a permission request that names no call.
pub(crate) const TOOL_DIGEST_KEY: &str = "claude-code.tool_digest";

/// Whether a Claude Code decision ends a permission wait.
pub(crate) fn is_user_decision(source: &DecisionSource) -> bool {
    source.as_str().starts_with("user_")
}

/// Claude Code renamed `Task` to `Agent`. Transcripts hold both names.
pub(crate) fn is_subagent_tool(name: &str) -> bool {
    matches!(name, "Task" | "Agent")
}

/// The session, session tree root and turn a record names.
#[derive(Clone, Copy)]
struct Place {
    session: SessionId,
    root_session: Option<SessionId>,
    turn: Option<TurnId>,
}

impl Place {
    /// The place `ids` name; `None` without a session. A subagent's parent session is its
    /// tree's root, since Claude Code's subagents start no subagents of their own.
    fn of(ids: &NativeIds) -> Option<Self> {
        let session = |id: &NativeId| SessionId::derive(OWNER, &[id]);
        Some(Self {
            session: session(ids.session.as_ref()?),
            root_session: ids.parent_session.as_ref().map(session),
            turn: ids.turn.as_ref().map(|id| TurnId::derive(OWNER, &[id])),
        })
    }

    /// The step header of a step here, with no parent, that starts at `start` and whose end
    /// comes in a later record.
    const fn step(self, start: DateTime<Utc>) -> StepHeader {
        StepHeader {
            session_id: self.session,
            root_session_id: self.root_session,
            turn_id: self.turn,
            parent_event_id: None,
            start_time: start,
            end_time: None,
            status: StepStatus::Unknown,
            trace_id: None,
            span_id: None,
        }
    }
}

/// The Claude Code hook events the tools normalizers and linker act on.
#[derive(Clone, Copy)]
pub(crate) enum ToolHook {
    /// A tool event, which times its tool call.
    Tool(ClaudeCodeToolHookEvent),
    /// Runs as a permission prompt opens.
    PermissionRequest,
    /// Any other hook event.
    Other,
}

impl From<&HookEvent> for ToolHook {
    fn from(event: &HookEvent) -> Self {
        match event.as_str() {
            "PermissionRequest" => Self::PermissionRequest,
            name => name.parse().map_or(Self::Other, Self::Tool),
        }
    }
}

/// The `event_id` of the tool call `tool_use_id` names, which is unique without its session.
pub(crate) fn tool_call_id(tool_use_id: &NativeId) -> EventId {
    EventId::derive_in(CoreTable::ToolCall, OWNER, &[tool_use_id])
}

/// The `event_id` of the one permission wait end stored per call. The linker leaves that
/// end unpaired when more than one decision could have produced it.
pub(crate) fn wait_end_id(call: EventId) -> EventId {
    // Keyed on the call's `event_id`, which a hook run names, so the linker needs no
    // `core_tool_call` row: that row's turn comes from a transcript line, which may name none.
    let call: NativeId = call
        .to_string()
        .parse()
        .expect("an event_id's hex is a valid native id");
    EventId::derive_in(CoreTable::WaitEnd, OWNER, &[&call])
}

#[cfg(test)]
pub(crate) mod tests {
    use chrono::DateTime;
    use scry_pipeline::envelope::HOOK_ID;

    use super::test_support::{normalized, record};
    use super::*;
    use scry_schema::CoreRow;

    use crate::{HOOK, OTEL, TRANSCRIPT};

    /// The rows of the fixture session's transcript, a `Bash` call, two tool hooks, a
    /// permission request and a tool decision.
    pub(crate) fn fixture_rows() -> Vec<CoreRow> {
        let lines = include_str!(
            "../../tests/fixtures/config/projects/-work-demo/5e55a0e1-0000-4000-8000-000000000001.jsonl"
        )
        .lines()
        .map(|line| record(TRANSCRIPT, line, DateTime::UNIX_EPOCH, &[]));
        let bash = record(
            TRANSCRIPT,
            r#"{"type":"assistant","uuid":"u-bash","sessionId":"s-1","promptId":"p-1","timestamp":"2026-11-02T17:00:05Z","message":{"content":[{"type":"tool_use","id":"toolu_bash","name":"Bash","input":{"command":"git status"}}]}}"#,
            DateTime::UNIX_EPOCH,
            &[],
        );
        let hooks = [
            include_str!("../../tests/fixtures/hooks/03-PreToolUse.json"),
            include_str!("../../tests/fixtures/hooks/06-PostToolUse.json"),
            r#"{"hook_event_name":"PermissionRequest","session_id":"s-1","tool_name":"Bash"}"#,
        ]
        .map(|payload| record(HOOK, payload, DateTime::UNIX_EPOCH, &[(HOOK_ID, "h-1")]));
        let decision = record(
            OTEL,
            "claude_code.tool_decision",
            DateTime::UNIX_EPOCH,
            &[
                ("event.name", "tool_decision"),
                ("session.id", "s-1"),
                ("tool_use_id", "toolu_1"),
                ("decision", "accept"),
                ("source", "user_temporary"),
            ],
        );
        let records: Vec<_> = lines.chain([bash]).chain(hooks).chain([decision]).collect();
        normalized(&records)
    }

    #[test]
    fn the_fixture_writes_every_tools_table() {
        let tables: std::collections::BTreeSet<_> =
            fixture_rows().iter().map(CoreRow::table).collect();
        assert_eq!(
            tables.into_iter().collect::<Vec<_>>(),
            [
                CoreTable::SessionEvent,
                CoreTable::ToolCall,
                CoreTable::ToolCallEnd,
                CoreTable::ToolCallDecision,
                CoreTable::ToolCallShell,
                CoreTable::ContentToolIo,
                CoreTable::ContentToolResults,
                CoreTable::Wait,
                CoreTable::WaitEnd,
                CoreTable::HookRun,
                CoreTable::ClaudeCodeToolHook,
                CoreTable::ContentErrors,
                CoreTable::Artifact,
            ]
        );
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    //! Raw records built from fixture lines, and the rows the tools normalizers map them to.

    use chrono::{DateTime, Utc};
    use scry_pipeline::{MapOutcome, Normalizer, RawRecord, RowContext, test_util};
    use scry_schema::{CoreRow, NativeId};

    pub(crate) fn native(id: &str) -> NativeId {
        id.parse().expect("a valid id")
    }

    /// A raw log on `stream` with `body`, read at `read_at`, carrying `attributes`.
    pub(crate) fn record(
        stream: &str,
        body: &str,
        read_at: DateTime<Utc>,
        attributes: &[(&str, &str)],
    ) -> RawRecord {
        crate::capture::fixture::log_record(stream, body, attributes, read_at)
    }

    /// What `normalizer`'s `map` makes of `record`.
    pub(crate) fn map_outcome(normalizer: &dyn Normalizer, record: &RawRecord) -> MapOutcome {
        normalizer.map(RowContext::new(record, normalizer.version()))
    }

    /// The rows `normalizer`'s `map` gives `record`; empty when a rule skips the record, `None`
    /// when it is unmapped or malformed.
    pub(crate) fn rows(normalizer: &dyn Normalizer, record: &RawRecord) -> Option<Vec<CoreRow>> {
        match map_outcome(normalizer, record) {
            MapOutcome::Mapped(rows) => Some(rows.into_rows().into_vec()),
            MapOutcome::Skipped(_) => Some(Vec::new()),
            MapOutcome::Unmapped | MapOutcome::Malformed => None,
        }
    }

    /// The core rows every tools normalizer maps `records` to, routed as the loop routes them, in
    /// record order.
    pub(crate) fn normalized(records: &[RawRecord]) -> Vec<CoreRow> {
        let normalizers = super::normalizers();
        records
            .iter()
            .flat_map(|raw| test_util::rows(&normalizers, raw))
            .collect()
    }
}
