//! The tools normalizers: model-level tool calls (`call_…`) and the inner commands (`exec-…`)
//! that code mode runs inside them, permission waits and their decisions, tool hooks and session
//! events, and the code-mode cell each call ran in. Each reads one stream.

mod category;
mod hook;
pub(crate) use hook::hook_fact;
mod otel;
mod rollout;
mod span;

pub(crate) use otel::ReadEvent;
pub(crate) use rollout::ReadKind;

use chrono::{DateTime, Utc};
use scry_pipeline::Normalizer;
use scry_schema::{
    CoreTable, EventId, HarnessKind, NativeId, Owner, SessionId, StepHeader, StepStatus, ToolKind,
    TurnId,
};

pub(crate) fn normalizers() -> Vec<Box<dyn Normalizer>> {
    vec![
        Box::new(rollout::RolloutNormalizer::new()),
        Box::new(otel::OtelNormalizer::new()),
        Box::new(hook::HookNormalizer::new()),
        Box::new(span::CellNormalizer::new()),
    ]
}

static CODEX: HarnessKind = HarnessKind::Codex;

/// The session of Codex thread `thread`.
pub(crate) fn session(thread: &NativeId) -> SessionId {
    SessionId::derive(Owner::Harness(&CODEX), &[thread])
}

fn turn(id: &NativeId) -> TurnId {
    TurnId::derive(Owner::Harness(&CODEX), &[id])
}

/// The `event_id` of tool call `id`, a `call_…` or an `exec-…`; both are globally unique.
pub(crate) fn tool_call(id: &NativeId) -> EventId {
    keyed(CoreTable::ToolCall, id)
}

/// Whether tool call `id` is an inner command a code-mode cell ran, which Codex names `exec-…`
/// (`core/src/tools/code_mode/delegate.rs:323`).
fn is_inner_command(id: &NativeId) -> bool {
    id.as_str().starts_with("exec-")
}

/// The `core_wait_end` attribute that names the decided tool call: a decision names its call,
/// never its wait, so a linker pairs the two.
pub(crate) const CALL_ID: &str = "codex.call_id";

/// The attribute that holds the digest of a hook's tool and input, on `core_codex_tool_hook` and
/// `core_wait`: a prompt names no call, so a linker finds the call whose `PreToolUse` shares it.
pub(crate) const TOOL_DIGEST_KEY: &str = "codex.tool_digest";

/// The `event_id` of the end of a wait on tool call `id`, decided at `decided` (the decision's
/// `event.timestamp`): Codex can ask twice about one call.
fn wait_end_of(id: &NativeId, decided: &NativeId) -> EventId {
    EventId::derive_in(CoreTable::WaitEnd, Owner::Harness(&CODEX), &[id, decided])
}

/// The `event_id` of a decision on tool call `id`, decided at `decided` (the decision's
/// `event.timestamp`): Codex can decide one call twice, and readers take its latest.
fn decision_of(id: &NativeId, decided: &NativeId) -> EventId {
    EventId::derive_in(
        CoreTable::ToolCallDecision,
        Owner::Harness(&CODEX),
        &[id, decided],
    )
}

/// The `event_id` of a `table` row keyed on its own native id alone.
fn keyed(table: CoreTable, id: &NativeId) -> EventId {
    EventId::derive_in(table, Owner::Harness(&CODEX), &[id])
}

/// The step header of a step that starts at `start`, before a linker places it.
const fn step(
    session_id: SessionId,
    turn_id: Option<TurnId>,
    start_time: DateTime<Utc>,
    end_time: Option<DateTime<Utc>>,
    status: StepStatus,
) -> StepHeader {
    StepHeader {
        session_id,
        root_session_id: None,
        turn_id,
        parent_event_id: None,
        start_time,
        end_time,
        status,
        trace_id: None,
        span_id: None,
    }
}

/// Where a tool Codex called comes from, read once from the namespace it was called in.
#[derive(Debug, PartialEq, Eq)]
struct ToolOrigin {
    /// What the tool runs.
    kind: ToolKind,
    /// The MCP server that serves it, for an MCP tool.
    server: Option<Box<str>>,
    /// The namespace, when it is the tool's own: none for an MCP server's or Codex's default.
    namespace: Option<Box<str>>,
}

impl ToolOrigin {
    /// The origin of tool `name` called in `namespace`. Codex namespaces an MCP tool
    /// `mcp__<server>`, spawns a subagent with `spawn_agent`, and writes its default namespace,
    /// `functions`, on OTel events for a tool called in none (`otel/src/events/shared.rs:6-12`).
    fn new(namespace: Option<&str>, name: &str) -> Self {
        let server = namespace.and_then(|namespace| namespace.strip_prefix("mcp__"));
        let kind = match server {
            Some(_) => ToolKind::Mcp,
            None if name == "spawn_agent" => ToolKind::Subagent,
            None => ToolKind::Builtin,
        };
        let own = namespace.filter(|namespace| {
            server.is_none() && !namespace.is_empty() && *namespace != "functions"
        });
        Self {
            kind,
            server: server.map(Box::from),
            namespace: own.map(Box::from),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    pub(crate) use super::hook::CAPTURE_HOOK_PAYLOAD;
    pub(crate) use super::span::tests::{dispatch, execute, span, wait};
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    use chrono::TimeZone as _;
    use scry_pipeline::envelope::{FILE, HOOK_ID};
    use scry_pipeline::{
        Harness as _, MapOutcome, RawLog, RawRecord, RawSignal, RowContext, test_util,
    };
    use scry_schema::CoreRow;

    use super::*;
    use crate::test_rows::{native, pairs};
    use crate::{Fixture, HOOK, ROLLOUT};

    pub(crate) fn at(second: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 1, 0, 0, second)
            .single()
            .expect("a valid time")
    }

    /// A record of `signal` on `stream`, with `resource`.
    pub(crate) fn record(stream: &str, resource: &[(&str, &str)], signal: RawSignal) -> RawRecord {
        crate::test_rows::record(stream, 1, pairs(resource), signal)
    }

    /// A log record on `stream` at `ts`, with `resource` and log `attributes`.
    pub(crate) fn log(
        stream: &str,
        ts: DateTime<Utc>,
        event_name: &str,
        body: &str,
        resource: &[(&str, &str)],
        attributes: &[(&str, &str)],
    ) -> RawRecord {
        let signal = RawSignal::Log(RawLog {
            timestamp: ts,
            event_name: event_name.to_owned(),
            body: body.to_owned(),
            attributes: pairs(attributes),
            trace_id: None,
            span_id: None,
        });
        record(stream, resource, signal)
    }

    pub(crate) fn rows(normalizer: &dyn Normalizer, raw: &RawRecord) -> Vec<CoreRow> {
        match normalizer.map(RowContext::new(raw, 1)) {
            MapOutcome::Mapped(rows) => rows.into_rows().into_vec(),
            outcome => panic!("not mapped: {outcome:?}"),
        }
    }

    /// The `event_id` of the wait the `PermissionRequest` hook run `hook_id` opened.
    pub(crate) fn hook_wait(hook_id: &str) -> EventId {
        keyed(CoreTable::Wait, &native(hook_id))
    }

    /// The `event_id` of tool call `id`.
    pub(crate) fn call_event(id: &str) -> EventId {
        tool_call(&native(id))
    }

    /// The `event_id` of the end of the wait that `call`'s decision at `decided` closed.
    pub(crate) fn decision_end(call: &str, decided: DateTime<Utc>) -> EventId {
        wait_end_of(&native(call), &native(&event_timestamp(decided)))
    }

    /// `time` as Codex writes an OTel event's `event.timestamp`.
    pub(crate) fn event_timestamp(time: DateTime<Utc>) -> String {
        time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    }

    pub(crate) fn map_outcome(normalizer: &dyn Normalizer, raw: &RawRecord) -> MapOutcome {
        normalizer.map(RowContext::new(raw, 1))
    }

    #[test]
    fn a_namespace_names_the_mcp_server_or_the_tools_own_namespace_and_spawn_agent_a_subagent() {
        let origin = |kind, server: Option<&str>, namespace: Option<&str>| ToolOrigin {
            kind,
            server: server.map(Box::from),
            namespace: namespace.map(Box::from),
        };
        let cases = [
            (
                (Some("mcp__linear"), "get_issue"),
                origin(ToolKind::Mcp, Some("linear"), None),
            ),
            (
                (Some("collaboration"), "spawn_agent"),
                origin(ToolKind::Subagent, None, Some("collaboration")),
            ),
            (
                (Some("collaboration"), "lookup"),
                origin(ToolKind::Builtin, None, Some("collaboration")),
            ),
            (
                (Some("functions"), "exec_command"),
                origin(ToolKind::Builtin, None, None),
            ),
            (
                (Some(""), "exec_command"),
                origin(ToolKind::Builtin, None, None),
            ),
            (
                (None, "exec_command"),
                origin(ToolKind::Builtin, None, None),
            ),
            (
                (None, "spawn_agent"),
                origin(ToolKind::Subagent, None, None),
            ),
        ];
        for ((namespace, name), expected) in cases {
            assert_eq!(
                ToolOrigin::new(namespace, name),
                expected,
                "{namespace:?} {name}"
            );
        }
    }

    #[test]
    fn the_tools_normalizers_are_registered_at_their_versions() {
        let normalizers: Vec<_> = normalizers()
            .iter()
            .map(|normalizer| (normalizer.id().to_string(), normalizer.version()))
            .collect();
        assert_eq!(
            normalizers,
            [
                ("codex.tools.rollout".to_owned(), 16),
                ("codex.tools.otel".to_owned(), 4),
                ("codex.tools.hook".to_owned(), 6),
                ("codex.tools.cell".to_owned(), 5),
            ]
        );
    }

    #[test]
    fn the_harness_normalizer_and_linker_ids_are_distinct() {
        let codex = crate::Codex::default();
        let normalizers = codex.normalizers();
        let normalizer_ids: BTreeSet<&str> = normalizers
            .iter()
            .map(|normalizer| normalizer.id().as_str())
            .collect();
        assert_eq!(
            normalizer_ids.len(),
            normalizers.len(),
            "{normalizer_ids:?}"
        );
        let linkers = codex.linkers();
        let linker_ids: BTreeSet<&str> =
            linkers.iter().map(|linker| linker.id().as_str()).collect();
        assert_eq!(linker_ids.len(), linkers.len(), "{linker_ids:?}");
    }

    /// The generator's rollout lines and hook payloads as raw records.
    pub(crate) fn fixture_records() -> Vec<RawRecord> {
        let fixture = Fixture::new(PathBuf::from("/codex-home"));
        let mut records = Vec::new();
        for (path, text) in &fixture.rollouts {
            let file = fixture.home.join(path).display().to_string();
            for line in text.lines() {
                records.push(log(ROLLOUT, at(0), "", line, &[], &[(FILE, &file)]));
            }
        }
        for (index, payload) in fixture.hooks.iter().enumerate() {
            let id = format!("hook-{index}");
            records.push(log(HOOK, at(0), "", payload, &[], &[(HOOK_ID, &id)]));
        }
        records
    }

    /// Every row the tools normalizers write from the generator's records, routed as the
    /// normalize loop routes them.
    pub(crate) fn fixture_rows() -> Vec<CoreRow> {
        let normalizers = normalizers();
        fixture_records()
            .iter()
            .flat_map(|raw| test_util::rows(&normalizers, raw))
            .collect()
    }

    #[test]
    fn every_generated_tool_call_inner_command_and_output_maps() {
        // Each tool call by its id's prefix and its name.
        let calls: Vec<(String, String)> = fixture_rows()
            .iter()
            .filter_map(|row| match row {
                CoreRow::ToolCall(call) => Some((
                    call.native_id.as_str()[..4].to_owned(),
                    call.name.as_str().to_owned(),
                )),
                _ => None,
            })
            .collect();
        let count = |prefix: &str, name: &str| {
            calls
                .iter()
                .filter(|call| (call.0.as_str(), call.1.as_str()) == (prefix, name))
                .count()
        };
        // Ten join check calls run a code-mode cell, each running one command, and the other
        // rollout runs a command and patches a file.
        assert_eq!(count("call", "exec"), 10);
        assert_eq!(count("exec", "exec_command"), 10);
        assert_eq!(count("call", "exec_command"), 1);
        assert_eq!(count("call", "apply_patch"), 1);
        assert_eq!(calls.len(), 22);
        // Each model-level call's output ends it, and each inner command's item ends it.
        let rows = fixture_rows();
        let ends = rows
            .iter()
            .filter(|row| matches!(row, CoreRow::ToolCallEnd(_)))
            .count();
        assert_eq!(ends, 22);
        // A cell's input is JavaScript, so only each command's `[shell, "-lc", line]` argv and
        // the `exec_command` call's `cmd` are parsed, once.
        let shell_ids: Vec<_> = rows
            .iter()
            .filter_map(|row| match row {
                CoreRow::ToolCallShell(shell) => Some(shell.header.event_id),
                _ => None,
            })
            .collect();
        let command_ids: Vec<_> = rows
            .iter()
            .filter_map(|row| match row {
                CoreRow::ToolCall(call) if call.name.as_str() == "exec_command" => {
                    Some(call.header.event_id)
                }
                _ => None,
            })
            .collect();
        assert_eq!(shell_ids, command_ids);
    }
}
