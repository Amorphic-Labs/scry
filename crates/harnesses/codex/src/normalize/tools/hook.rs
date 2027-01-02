//! Hook payloads to the tool call each `PreToolUse` names, a permission wait for each
//! `PermissionRequest` and a session event for each `SessionStart` that isn't a fresh start.

use std::collections::BTreeMap;
use std::sync::Arc;

use scry_pipeline::envelope::HOOK_ID;
use scry_pipeline::{
    MapOutcome, MappedRows, Normalizer, RawInput, RawSignal, RowContext, RuleName, SkipRule,
    SkippedRecord,
};
use scry_schema::{
    CodexToolHookRow, CoreRow, CoreTable, HookEvent, NativeId, NormalizerId, SessionEventRow,
    Sha256Hash, StepHeader, StepStatus, WaitKind, WaitRow,
};
use serde::Deserialize;

use super::{keyed, session, step, tool_call, turn};
use crate::capture;
use crate::normalize::{Identity, inventory};

/// The payload's event, its tool and `SessionStart`'s `source`. The ids come from `capture::ids`.
#[derive(Deserialize)]
struct Payload {
    hook_event_name: HookEvent,
    source: Option<StartSource>,
    tool_name: Option<String>,
    tool_input: Option<serde_json::Value>,
}

impl Payload {
    fn tool_attributes(&self) -> BTreeMap<String, String> {
        self.tool_name
            .as_deref()
            .zip(self.tool_input.as_ref())
            .map(|(name, input)| {
                let digest = tool_digest(name, input).to_string();
                (super::TOOL_DIGEST_KEY.to_owned(), digest)
            })
            .into_iter()
            .collect()
    }

    /// The call a prompt about input to a running command names. No other prompt names its call,
    /// and this one's call fires no `PreToolUse` (0.179.0: `core/src/tools/approvals.rs:223-249`,
    /// `core/src/tools/handlers/unified_exec/write_stdin.rs:150-155`).
    fn asking_call(&self) -> Option<NativeId> {
        if self.tool_name.as_deref() != Some("write_stdin") {
            return None;
        }
        let id = self.tool_input.as_ref()?.get("approval_id")?;
        id.as_str()?.parse().ok()
    }
}

/// The digest a call's `PreToolUse` and `PermissionRequest` share. Codex gives both the same tool
/// name and input, except that a command's prompt adds fields beside `command`
/// (0.179.0: `core/src/tools/approvals.rs:203-300`).
fn tool_digest(name: &str, input: &serde_json::Value) -> Sha256Hash {
    let input = match input.get("command") {
        Some(command) if name == "Bash" => command,
        _ => input,
    };
    Sha256Hash::of(format!("{name}\0{input}").as_bytes())
}

/// The hook events whose payload writes a row.
enum EventName {
    PreToolUse,
    PermissionRequest,
    SessionStart,
    Other,
}

impl From<&HookEvent> for EventName {
    fn from(event: &HookEvent) -> Self {
        match event.as_str() {
            "PreToolUse" => Self::PreToolUse,
            "PermissionRequest" => Self::PermissionRequest,
            "SessionStart" => Self::SessionStart,
            _ => Self::Other,
        }
    }
}

/// What started a session, as a `SessionStart` names it.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StartSource {
    Startup,
    Resume,
    Clear,
    Compact,
    Fork,
    /// A source Codex 0.169.0 doesn't send.
    #[serde(other)]
    Other,
}

impl StartSource {
    /// The `core_session_event` kind of a session started from this source, as Codex names the
    /// source; `None` for a fresh start, which is the session itself, and for an unknown source.
    const fn event_kind(self) -> Option<&'static str> {
        match self {
            Self::Resume => Some("resume"),
            Self::Clear => Some("clear"),
            Self::Compact => Some("compact"),
            Self::Fork => Some("fork"),
            Self::Startup | Self::Other => None,
        }
    }
}

/// Maps a `PreToolUse` payload to a `core_codex_tool_hook`, a `PermissionRequest` to a
/// `core_wait` and a `SessionStart` from anything but `startup` to a `core_session_event`, keyed
/// on its `scry.hook_id`; a source Codex doesn't send is unmapped, and any other payload this
/// normalizer reads writes nothing. A `PermissionRequest` names no tool call, save for
/// `write_stdin`, so a linker finds it. The conversation normalizer also maps every
/// `SessionStart`, to the session's hook facet.
pub(super) struct HookNormalizer(Identity);

/// A payload of `scry hook`, scry's capture hook, that names no starting tool call and starts no
/// wait or session event: it is no run of the user's hooks, and the hook sends it as it starts, so
/// its own run has no command, end or outcome.
pub(crate) const CAPTURE_HOOK_PAYLOAD: SkipRule = SkipRule {
    name: RuleName::new("capture_hook_payload"),
    source: "a capture hook is not a hook run: `scry hook` writes its stdin payload \
             before it exits (`crates/cli/src/hook.rs`); Codex never persists `hook_completed` \
             to the rollout (`rollout/src/policy.rs:214-215`)",
    record: SkippedRecord::NothingToWrite,
};

impl HookNormalizer {
    pub(super) fn new() -> Self {
        Self(Identity::new(
            inventory::TOOLS_HOOK,
            [Arc::clone(&inventory::HOOK_KINDS)],
        ))
    }
}

pub(crate) fn hook_fact(
    bytes: &[u8],
    id: &scry_schema::HookId,
    at: chrono::DateTime<chrono::Utc>,
) -> Option<(scry_schema::NativeId, scry_pipeline::HookFact)> {
    let body = std::str::from_utf8(bytes).ok()?;
    let ids = crate::capture::hook_ids(body);
    let session = ids.session?;
    let payload: Payload = serde_json::from_str(body).ok()?;
    let key = id.as_str().parse().ok()?;
    let wait = keyed(CoreTable::Wait, &key);
    let digest = payload
        .tool_name
        .as_deref()
        .zip(payload.tool_input.as_ref())
        .map(|(name, input)| tool_digest(name, input));
    let fact = scry_pipeline::HookFact::from_event(
        payload.hook_event_name.as_str(),
        at,
        wait,
        ids.tool_call.or_else(|| payload.asking_call()),
        digest,
        0,
        payload.tool_name.as_deref(),
    );
    Some((session, fact))
}

impl Normalizer for HookNormalizer {
    fn id(&self) -> &NormalizerId {
        &self.0.id
    }

    fn version(&self) -> u32 {
        6
    }

    fn inputs(&self) -> &[RawInput] {
        &self.0.inputs
    }

    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        let raw = record.raw();
        let RawSignal::Log(log) = &raw.signal else {
            return MapOutcome::Malformed;
        };
        // scry's hook command names every run it forwards.
        let Some(hook_id) = log.attributes.get(HOOK_ID) else {
            return MapOutcome::Malformed;
        };
        let (Ok(payload), Ok(key)) = (
            serde_json::from_str::<Payload>(&log.body),
            hook_id.parse::<NativeId>(),
        ) else {
            return MapOutcome::Malformed;
        };
        // A hook that names neither an `agent_id`, its rollout nor a `session_id` names no thread.
        let ids = capture::ids(raw);
        let Some(thread) = ids.session else {
            return MapOutcome::Unmapped;
        };
        let session_id = session(&thread);
        let turn_id = ids.turn.as_ref().map(turn);
        let step = step(
            session_id,
            turn_id,
            log.timestamp,
            None,
            StepStatus::Unknown,
        );
        let row = match (EventName::from(&payload.hook_event_name), payload.source) {
            (EventName::PreToolUse, _) => {
                let Some(call) = &ids.tool_call else {
                    return MapOutcome::Unmapped;
                };
                CoreRow::CodexToolHook(Box::new(CodexToolHookRow {
                    header: record.header(
                        keyed(CoreTable::CodexToolHook, &key),
                        log.timestamp,
                        payload.tool_attributes(),
                    ),
                    session_id,
                    turn_id,
                    tool_call_id: tool_call(call),
                }))
            }
            (EventName::PermissionRequest, _) => CoreRow::Wait(Box::new(WaitRow {
                header: record.header(
                    keyed(CoreTable::Wait, &key),
                    log.timestamp,
                    payload.tool_attributes(),
                ),
                step: StepHeader {
                    parent_event_id: payload.asking_call().as_ref().map(tool_call),
                    ..step
                },
                kind: WaitKind::Permission,
            })),
            (EventName::SessionStart, Some(StartSource::Other)) => return MapOutcome::Unmapped,
            (EventName::SessionStart, Some(source)) => {
                let Some(kind) = source.event_kind() else {
                    return MapOutcome::Skipped(CAPTURE_HOOK_PAYLOAD);
                };
                CoreRow::SessionEvent(Box::new(SessionEventRow {
                    header: record.header(
                        keyed(CoreTable::SessionEvent, &key),
                        log.timestamp,
                        BTreeMap::new(),
                    ),
                    session_id,
                    turn_id,
                    kind: kind.parse().expect("a valid kind"),
                    title: None,
                }))
            }
            (EventName::SessionStart, None) | (EventName::Other, _) => {
                return MapOutcome::Skipped(CAPTURE_HOOK_PAYLOAD);
            }
        };
        MapOutcome::Mapped(MappedRows::from(row))
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::HOOK;
    use scry_pipeline::RecordOutcome;

    use crate::normalize::inventory::tests::outcome;
    use crate::normalize::tools::TOOL_DIGEST_KEY;
    use crate::normalize::tools::tests::{at, log, rows};
    use crate::test_rows::{THREAD, native};

    fn payload(event: &str, extra: &str) -> String {
        format!(
            r#"{{"session_id":"root-1","transcript_path":"/codex-home/sessions/2026/10/01/rollout-2026-10-01T00-00-00-{THREAD}.jsonl","cwd":"/work","hook_event_name":"{event}"{extra}}}"#
        )
    }

    fn hook(body: &str) -> scry_pipeline::RawRecord {
        log(HOOK, at(3), "", body, &[], &[(HOOK_ID, "hook-1")])
    }

    #[test]
    fn a_permission_request_is_a_wait_in_its_turn_and_no_hook_run() {
        let body = payload(
            "PermissionRequest",
            r#","turn_id":"turn-1","tool_name":"exec_command","tool_input":{}"#,
        );
        let [CoreRow::Wait(wait)] = &rows(&HookNormalizer::new(), &hook(&body))[..] else {
            panic!("a wait alone");
        };
        assert_eq!(wait.kind, WaitKind::Permission);
        assert_eq!(
            wait.step.session_id,
            session(&native(THREAD)),
            "the thread, not the root"
        );
        assert_eq!(wait.step.turn_id, Some(turn(&native("turn-1"))));
        assert_eq!(wait.step.parent_event_id, None, "a linker's");
        assert_eq!(
            wait.header.event_id,
            keyed(CoreTable::Wait, &native("hook-1"))
        );
    }

    #[test]
    fn a_pre_tool_use_names_its_call_in_its_turn_and_no_hook_run() {
        let body = payload(
            "PreToolUse",
            r#","turn_id":"turn-1","tool_name":"exec_command","tool_input":{},"tool_use_id":"call_1""#,
        );
        let [CoreRow::CodexToolHook(row)] = &rows(&HookNormalizer::new(), &hook(&body))[..] else {
            panic!("a tool hook alone");
        };
        assert_eq!(
            (row.session_id, row.turn_id, row.tool_call_id),
            (
                session(&native(THREAD)),
                Some(turn(&native("turn-1"))),
                tool_call(&native("call_1"))
            )
        );
        assert_eq!(
            row.header.event_id,
            keyed(CoreTable::CodexToolHook, &native("hook-1"))
        );
    }

    #[test]
    fn a_prompt_about_input_to_a_running_command_names_its_call() {
        let body = payload(
            "PermissionRequest",
            r#","turn_id":"turn-1","tool_name":"write_stdin","tool_input":{"session_id":7,"chars":"y\n","parent_call_id":"call_1","approval_id":"call_2"}"#,
        );
        let [CoreRow::Wait(wait)] = &rows(&HookNormalizer::new(), &hook(&body))[..] else {
            panic!("a wait alone");
        };
        assert_eq!(
            wait.step.parent_event_id,
            Some(tool_call(&native("call_2")))
        );
    }

    /// The tool digest of the row `event` writes for `tool` and `input`.
    fn digest(event: &str, tool: &str, input: &str) -> Option<String> {
        let body = payload(
            event,
            &format!(
                r#","turn_id":"turn-1","tool_name":"{tool}","tool_input":{input},"tool_use_id":"call_1""#
            ),
        );
        let [row] = &rows(&HookNormalizer::new(), &hook(&body))[..] else {
            panic!("one row");
        };
        row.header().attributes.get(TOOL_DIGEST_KEY).cloned()
    }

    #[test]
    fn a_prompt_shares_the_digest_of_its_calls_tool_and_input_alone() {
        const TOOL: &str = "mcp__issue_tracker__list";
        for (tool, run, asked) in [
            (
                "Bash",
                r#"{"command":"make"}"#,
                r#"{"command":"make","description":"Build it","sandbox_permissions":"require_escalated"}"#,
            ),
            (
                "apply_patch",
                r#"{"command":"*** Begin Patch"}"#,
                r#"{"command":"*** Begin Patch"}"#,
            ),
            (TOOL, r#"{"page":1}"#, r#"{"page":1}"#),
            (TOOL, "{}", "{}"),
        ] {
            let call = digest("PreToolUse", tool, run);
            assert!(call.is_some(), "{tool} {run}");
            assert_eq!(digest("PermissionRequest", tool, asked), call, "{tool}");
        }

        let call = digest("PreToolUse", TOOL, r#"{"page":1}"#);
        assert_ne!(digest("PermissionRequest", TOOL, r#"{"page":2}"#), call);
        assert_ne!(
            digest("PermissionRequest", "mcp__docs__list", r#"{"page":1}"#),
            call
        );
    }

    #[test]
    fn a_session_start_other_than_startup_is_a_session_event() {
        for source in ["resume", "clear", "compact", "fork"] {
            let body = payload("SessionStart", &format!(r#","source":"{source}""#));
            let [CoreRow::SessionEvent(event)] = &rows(&HookNormalizer::new(), &hook(&body))[..]
            else {
                panic!("a session event alone");
            };
            assert_eq!((event.kind.as_str(), event.turn_id), (source, None));
        }
    }

    #[test]
    fn a_capture_hook_payload_that_starts_nothing_is_skipped_once() {
        for body in [
            payload("SessionStart", r#","source":"startup""#),
            payload("SessionStart", ""),
            payload(
                "PostToolUse",
                r#","turn_id":"turn-1","tool_name":"exec_command","tool_input":{},"tool_use_id":"call_1""#,
            ),
            payload("Stop", r#","turn_id":"turn-1""#),
        ] {
            let raw = hook(&body);
            assert_eq!(
                HookNormalizer::new().map(RowContext::new(&raw, 1)),
                MapOutcome::Skipped(CAPTURE_HOOK_PAYLOAD),
                "{body}"
            );
            assert_eq!(
                outcome(&raw),
                RecordOutcome::Skipped(CAPTURE_HOOK_PAYLOAD),
                "{body}"
            );
        }
    }

    #[test]
    fn a_broken_payload_is_malformed_and_one_without_a_thread_call_or_known_source_unmapped() {
        let unnamed = log(HOOK, at(3), "", &payload("Stop", ""), &[], &[]);
        assert_eq!(
            outcome(&unnamed),
            RecordOutcome::Malformed,
            "no scry.hook_id"
        );
        let cases = [
            ("not json".to_owned(), RecordOutcome::Malformed),
            // A hook that names neither its rollout nor its session names no thread.
            (
                r#"{"hook_event_name":"Stop"}"#.to_owned(),
                RecordOutcome::Unmapped,
            ),
            (
                payload("SessionStart", r#","source":"teleport""#),
                RecordOutcome::Unmapped,
            ),
            (payload("PreToolUse", ""), RecordOutcome::Unmapped),
        ];
        for (body, expected) in cases {
            assert_eq!(outcome(&hook(&body)), expected, "{body}");
        }
    }

    #[test]
    fn an_ephemeral_sessions_wait_is_in_the_session_its_session_id_names() {
        let body = r#"{"session_id":"thread-9","transcript_path":null,"cwd":"/work","hook_event_name":"PermissionRequest","turn_id":"turn-1"}"#;
        let [CoreRow::Wait(wait)] = &rows(&HookNormalizer::new(), &hook(body))[..] else {
            panic!("a wait");
        };
        assert_eq!(
            (wait.step.session_id, wait.step.turn_id),
            (session(&native("thread-9")), Some(turn(&native("turn-1"))))
        );
    }

    proptest! {
        #[test]
        fn map_never_panics(body in any::<String>(), id in any::<String>()) {
            let raw = log(HOOK, at(3), "", &body, &[], &[(HOOK_ID, &id)]);
            let _ = HookNormalizer::new().map(RowContext::new(&raw, 1));
        }
    }
}
