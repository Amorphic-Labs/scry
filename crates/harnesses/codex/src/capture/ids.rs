//! The native ids a Codex record carries: a thread is the session, `turn_id` the turn,
//! `response_id` the call, and `call_…` or `exec-…` the tool call.

use std::collections::BTreeMap;
use std::path::Path;

use scry_pipeline::envelope::FILE;
use scry_pipeline::{NativeIds, RawLog, RawRecord, RawSignal};
use scry_schema::NativeId;
use serde::Deserialize;

use crate::{HOOK, OTEL, ROLLOUT};

/// The ids of one record, by its stream; a record on another stream carries none.
pub(crate) fn ids(raw: &RawRecord) -> NativeIds {
    match (raw.stream.as_str(), &raw.signal) {
        (ROLLOUT, RawSignal::Log(log)) => rollout_ids(&log.body, &log.attributes),
        (HOOK, RawSignal::Log(log)) => hook_ids(&log.body),
        (OTEL, RawSignal::Log(log)) => otel_ids(&log.attributes),
        (OTEL, RawSignal::Span(span)) => otel_ids(&span.attributes),
        _ => NativeIds::default(),
    }
}

/// The id-bearing rollout lines. `id` is the thread only on `session_meta`: a
/// `response_item`'s `id` names the item.
#[derive(Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
enum IdLine {
    SessionMeta {
        id: Option<String>,
        parent_thread_id: Option<String>,
    },
    TokenUsageRecord {
        thread_id: Option<String>,
        turn_id: Option<String>,
        response_id: Option<String>,
    },
    TurnContext {
        turn_id: Option<String>,
    },
    EventMsg {
        thread_id: Option<String>,
        turn_id: Option<String>,
        /// An `item_completed`'s item.
        item: Option<Item>,
    },
    ResponseItem {
        call_id: Option<String>,
    },
    #[serde(other)]
    Other,
}

/// A turn item, which Codex tags with its `TurnItem` variant's name.
#[derive(Deserialize)]
struct Item {
    #[serde(rename = "type")]
    kind: ItemKind,
    id: Option<String>,
}

/// The turn items scry tells apart: the tool calls, whose `id` is the call's, an inner command's
/// `exec-…` or a model-level `call_…`, and a subagent's activity, whose `id` names the call that
/// spawned it only for a start. Messages, reasoning and the rest are `Other`.
#[derive(Deserialize)]
pub(crate) enum ItemKind {
    CommandExecution,
    FileChange,
    McpToolCall,
    DynamicToolCall,
    CollabAgentToolCall,
    WebSearch,
    ImageView,
    ImageGeneration,
    Extension,
    SubAgentActivity,
    #[serde(other)]
    Other,
}

/// A rollout line's ids. A line that names no thread belongs to its file's.
fn rollout_ids(body: &str, attributes: &BTreeMap<String, String>) -> NativeIds {
    let line = serde_json::from_str(body).unwrap_or(IdLine::Other);
    let ids = match line {
        IdLine::SessionMeta {
            id,
            parent_thread_id,
        } => NativeIds {
            session: native(id),
            parent_session: native(parent_thread_id),
            ..NativeIds::default()
        },
        IdLine::TokenUsageRecord {
            thread_id,
            turn_id,
            response_id,
        } => NativeIds {
            session: native(thread_id),
            turn: native(turn_id),
            call: native(response_id),
            ..NativeIds::default()
        },
        IdLine::TurnContext { turn_id } => NativeIds {
            turn: native(turn_id),
            ..NativeIds::default()
        },
        IdLine::EventMsg {
            thread_id,
            turn_id,
            item,
        } => NativeIds {
            session: native(thread_id),
            turn: native(turn_id),
            tool_call: item.and_then(|item| match item.kind {
                ItemKind::SubAgentActivity | ItemKind::Other => None,
                ItemKind::CommandExecution
                | ItemKind::FileChange
                | ItemKind::McpToolCall
                | ItemKind::DynamicToolCall
                | ItemKind::CollabAgentToolCall
                | ItemKind::WebSearch
                | ItemKind::ImageView
                | ItemKind::ImageGeneration
                | ItemKind::Extension => native(item.id),
            }),
            ..NativeIds::default()
        },
        IdLine::ResponseItem { call_id } => NativeIds {
            tool_call: native(call_id),
            ..NativeIds::default()
        },
        IdLine::Other => NativeIds::default(),
    };
    NativeIds {
        session: ids
            .session
            .or_else(|| attributes.get(FILE).and_then(|path| thread_of(path))),
        ..ids
    }
}

/// The fields of a hook payload that name ids.
#[derive(Deserialize)]
struct HookIds {
    turn_id: Option<String>,
    tool_use_id: Option<String>,
    /// The call whose command Codex ran as a patch, sent only for that patch. Its `tool_use_id` is
    /// then the hook's own (0.179.0: `core/src/tools/handlers/apply_patch.rs:533-546`).
    parent_tool_use_id: Option<String>,
    /// The thread's rollout, or a `SubagentStop`'s parent's rollout
    /// (`core/src/hook_runtime.rs:383-418`). The payload's `session_id` is the root of the
    /// thread's session tree, not the thread, so a root thread comes from the rollout's name.
    transcript_path: Option<String>,
    /// The root of the thread's session tree (`core/src/hook_runtime.rs:157`).
    session_id: Option<String>,
    /// A subagent's own thread, sent only from a spawned subagent
    /// (`core/src/hook_runtime.rs:1077-1126`).
    agent_id: Option<String>,
}

pub(crate) fn hook_ids(body: &str) -> NativeIds {
    let Ok(hook) = serde_json::from_str::<HookIds>(body) else {
        return NativeIds::default();
    };
    // A subagent's `agent_id` names its thread even where `transcript_path` is its parent's
    // rollout (SubagentStop). A root thread with no rollout (`codex exec --ephemeral`) sends no
    // `transcript_path`, and its `session_id` names it.
    let thread = native(hook.agent_id).or_else(|| {
        match hook.transcript_path.filter(|path| !path.is_empty()) {
            Some(path) => thread_of(&path),
            None => native(hook.session_id),
        }
    });
    NativeIds {
        session: thread,
        turn: native(hook.turn_id),
        tool_call: native(hook.parent_tool_use_id).or_else(|| native(hook.tool_use_id)),
        ..NativeIds::default()
    }
}

/// An OTel log event's name. Codex names each event in its `event.name` attribute; the record's
/// own event name may be empty.
pub(crate) fn event_name(log: &RawLog) -> &str {
    log.attributes
        .get("event.name")
        .map_or(log.event_name.as_str(), String::as_str)
}

/// OTel log events and spans carry the thread as `conversation.id`, the turn as `turn.id` or
/// `turn_id` (a try span's), and a tool call as `call_id`. A span's `thread.id` is usually a
/// tokio worker number, so it is never read.
pub(crate) fn otel_ids(attributes: &BTreeMap<String, String>) -> NativeIds {
    let id = |key: &str| attributes.get(key).and_then(|id| id.parse().ok());
    NativeIds {
        session: id("conversation.id"),
        turn: id("turn.id").or_else(|| id("turn_id")),
        tool_call: id("call_id"),
        ..NativeIds::default()
    }
}

fn native(id: Option<String>) -> Option<NativeId> {
    id?.parse().ok()
}

/// The length of the local time in a rollout's name, `2026-11-02T18-00-00`.
const NAME_TIME_LEN: usize = 19;

/// The thread a rollout's path names: `rollout-<local time>-<thread>.jsonl`, or
/// `…-<thread>_<rollout id>.jsonl` for a reverted thread, in either folder.
pub(crate) fn thread_of(path: &str) -> Option<NativeId> {
    let name = Path::new(path).file_name()?.to_str()?;
    let stem = name.strip_prefix("rollout-")?.split('.').next()?;
    let thread = stem.get(NAME_TIME_LEN..)?.strip_prefix('-')?;
    let thread = thread.split('_').next()?;
    thread.parse().ok()
}

#[cfg(test)]
pub(super) mod tests {
    use chrono::DateTime;
    use proptest::prelude::*;
    use scry_pipeline::{RawLog, RawSpan};
    use scry_schema::{SpanId, TraceId};

    use super::*;
    use crate::test_rows::{THREAD, pairs, record};

    pub(in crate::capture) fn log(
        stream: &str,
        body: &str,
        attributes: &[(&str, &str)],
    ) -> RawRecord {
        record(
            stream,
            1,
            BTreeMap::new(),
            RawSignal::Log(RawLog {
                timestamp: DateTime::UNIX_EPOCH,
                event_name: String::new(),
                body: body.to_owned(),
                attributes: pairs(attributes),
                trace_id: None,
                span_id: None,
            }),
        )
    }

    pub(in crate::capture) fn id(text: &str) -> Option<NativeId> {
        text.parse().ok()
    }

    fn rollout_path(folder: &str) -> String {
        format!("/users/u/.codex/{folder}/rollout-2026-11-02T18-00-00-{THREAD}.jsonl")
    }

    #[test]
    fn a_rollout_line_names_its_ids_or_else_its_files_thread() {
        let file = rollout_path("sessions/2026/11/02");
        let attributes = [(FILE, file.as_str())];
        let cases = [
            (
                r#"{"type":"session_meta","payload":{"id":"thread-9","parent_thread_id":"thread-8","cli_version":"0.169.0"}}"#,
                NativeIds {
                    session: id("thread-9"),
                    parent_session: id("thread-8"),
                    ..NativeIds::default()
                },
            ),
            (
                r#"{"type":"token_usage_record","payload":{"thread_id":"thread-9","turn_id":"turn-1","response_id":"resp-1"}}"#,
                NativeIds {
                    session: id("thread-9"),
                    turn: id("turn-1"),
                    call: id("resp-1"),
                    ..NativeIds::default()
                },
            ),
            (
                r#"{"type":"turn_context","payload":{"turn_id":"turn-1","model":"m"}}"#,
                NativeIds {
                    session: id(THREAD),
                    turn: id("turn-1"),
                    ..NativeIds::default()
                },
            ),
            (
                r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-1"}}"#,
                NativeIds {
                    session: id(THREAD),
                    turn: id("turn-1"),
                    ..NativeIds::default()
                },
            ),
            (
                r#"{"type":"event_msg","payload":{"type":"item_completed","thread_id":"thread-9","turn_id":"turn-1","item":{"type":"CommandExecution","id":"exec-1"}}}"#,
                NativeIds {
                    session: id("thread-9"),
                    turn: id("turn-1"),
                    tool_call: id("exec-1"),
                    ..NativeIds::default()
                },
            ),
            (
                r#"{"type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-1","item":{"type":"AgentMessage","id":"msg_1"}}}"#,
                NativeIds {
                    session: id(THREAD),
                    turn: id("turn-1"),
                    ..NativeIds::default()
                },
            ),
            (
                r#"{"type":"response_item","payload":{"type":"function_call","id":"fc_1","call_id":"call_1"}}"#,
                NativeIds {
                    session: id(THREAD),
                    tool_call: id("call_1"),
                    ..NativeIds::default()
                },
            ),
            (
                r#"{"type":"response_item","payload":{"type":"message","id":"msg_1"}}"#,
                NativeIds {
                    session: id(THREAD),
                    ..NativeIds::default()
                },
            ),
            (
                "not json",
                NativeIds {
                    session: id(THREAD),
                    ..NativeIds::default()
                },
            ),
        ];
        for (body, expected) in cases {
            assert_eq!(ids(&log(ROLLOUT, body, &attributes)), expected, "{body}");
        }
    }

    #[test]
    fn a_rollout_keeps_its_ids_when_archived() {
        let body = r#"{"type":"turn_context","payload":{"turn_id":"turn-1"}}"#;
        let live = rollout_path("sessions/2026/11/02");
        let archived = rollout_path("archived_sessions");
        assert_eq!(
            ids(&log(ROLLOUT, body, &[(FILE, &live)])),
            ids(&log(ROLLOUT, body, &[(FILE, &archived)])),
        );
    }

    #[test]
    fn a_hook_names_its_thread_by_its_agent_id_else_by_its_rollout_or_session_id() {
        let body = format!(
            r#"{{"session_id":"root-1","turn_id":"turn-1","tool_use_id":"exec-1","transcript_path":"{}","hook_event_name":"PreToolUse"}}"#,
            rollout_path("sessions/2026/11/02")
        );
        assert_eq!(
            ids(&log(HOOK, &body, &[])),
            NativeIds {
                session: id(THREAD),
                turn: id("turn-1"),
                tool_call: id("exec-1"),
                ..NativeIds::default()
            }
        );
        let patch =
            r#"{"session_id":"root-1","tool_use_id":"hook-1","parent_tool_use_id":"exec-1"}"#;
        assert_eq!(ids(&log(HOOK, patch, &[])).tool_call, id("exec-1"));
        for no_rollout in [
            r#"{"session_id":"root-1","transcript_path":null}"#,
            r#"{"session_id":"root-1","transcript_path":""}"#,
            r#"{"session_id":"root-1"}"#,
        ] {
            assert_eq!(
                ids(&log(HOOK, no_rollout, &[])),
                NativeIds {
                    session: id("root-1"),
                    ..NativeIds::default()
                },
                "{no_rollout}"
            );
        }
        // A spawned subagent's hook names its own thread as `agent_id`.
        assert_eq!(
            ids(&log(
                HOOK,
                r#"{"session_id":"root-1","agent_id":"child-1","transcript_path":null}"#,
                &[]
            )),
            NativeIds {
                session: id("child-1"),
                ..NativeIds::default()
            }
        );
        // A SubagentStop names its parent's rollout as `transcript_path`, and its own thread as
        // `agent_id`, whether or not the parent's rollout was found.
        let parent_rollout = rollout_path("sessions/2026/11/02");
        for transcript_path in [format!(r#""{parent_rollout}""#), "null".to_owned()] {
            let subagent_stop = format!(
                r#"{{"session_id":"root-1","agent_id":"child-1","turn_id":"child-turn","transcript_path":{transcript_path},"agent_transcript_path":"/codex-home/sessions/child.jsonl","hook_event_name":"SubagentStop"}}"#
            );
            assert_eq!(
                ids(&log(HOOK, &subagent_stop, &[])),
                NativeIds {
                    session: id("child-1"),
                    turn: id("child-turn"),
                    ..NativeIds::default()
                },
                "{subagent_stop}"
            );
        }
        assert_eq!(
            ids(&log(HOOK, r#"{"transcript_path":null}"#, &[])),
            NativeIds::default()
        );
    }

    #[test]
    fn otel_records_name_their_thread_turn_and_tool_call() {
        let event = log(
            OTEL,
            "",
            &[("conversation.id", THREAD), ("call_id", "call_1")],
        );
        assert_eq!(
            ids(&event),
            NativeIds {
                session: id(THREAD),
                tool_call: id("call_1"),
                ..NativeIds::default()
            }
        );
        let span = record(
            OTEL,
            1,
            BTreeMap::new(),
            RawSignal::Span(Box::new(RawSpan {
                start: DateTime::UNIX_EPOCH,
                duration_ns: 1,
                trace_id: "0102030405060708090a0b0c0d0e0f10"
                    .parse::<TraceId>()
                    .expect("a valid trace id"),
                span_id: "0102030405060708"
                    .parse::<SpanId>()
                    .expect("a valid span id"),
                parent_span_id: None,
                name: "try_run_sampling_request".to_owned(),
                status_code: String::new(),
                attributes: pairs(&[("turn_id", "turn-1"), ("thread.id", "7")]),
                events: Box::new([]),
            })),
        );
        assert_eq!(
            ids(&span),
            NativeIds {
                turn: id("turn-1"),
                ..NativeIds::default()
            }
        );
    }

    #[test]
    fn a_rollout_name_names_its_thread() {
        let cases = [
            (
                format!("rollout-2026-11-02T18-00-00-{THREAD}.jsonl"),
                id(THREAD),
            ),
            (
                format!("rollout-2026-11-02T18-00-00-{THREAD}_rollout-2.jsonl"),
                id(THREAD),
            ),
            (
                format!("rollout-2026-11-02T18-00-00-{THREAD}.jsonl.zst"),
                id(THREAD),
            ),
            ("rollout-2026-11-02T18-00-00.jsonl".to_owned(), None),
            ("history.jsonl".to_owned(), None),
            (String::new(), None),
        ];
        for (name, expected) in cases {
            assert_eq!(
                thread_of(&format!("/h/sessions/{name}")),
                expected,
                "{name}"
            );
        }
    }

    proptest! {
        #[test]
        fn any_path_names_a_thread_or_none(path in any::<String>()) {
            let _ = thread_of(&path);
        }
    }
}
