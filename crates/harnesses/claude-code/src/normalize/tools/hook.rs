//! The times tool hooks fire and the permission waits `PermissionRequest` starts, from the hook
//! payloads `scry hook` sends.

use std::collections::BTreeMap;
use std::sync::Arc;

use scry_pipeline::envelope::HOOK_ID;
use scry_pipeline::{
    MapOutcome, MappedRows, Normalizer, RawInput, RawSignal, RowContext, RuleName, SkipRule,
    SkippedRecord,
};
use scry_schema::{
    ClaudeCodeToolHookEvent, ClaudeCodeToolHookRow, CoreRow, CoreTable, EventId, HookEvent, HookId,
    NormalizerId, Sha256Hash, ToolName, WaitKind, WaitRow,
};
use serde::Deserialize;
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};

use super::{OWNER, Place, TOOL_DIGEST_KEY, ToolHook, tool_call_id};
use crate::capture::{ids, lenient};
use crate::normalize::Identity;
use crate::normalize::inventory::{HOOK_KINDS, TOOLS_HOOK};

/// Maps each payload `scry hook` sent, keyed on the invocation's `scry.hook_id`: a tool event's
/// to a `core_claude_code_tool_hook` row of the tool call it names, which times the call for the
/// wait linker, and a `PermissionRequest`'s to a `core_wait`, which names no tool call, so the
/// linker finds it. Any other payload this normalizer reads writes nothing.
pub(super) struct HookNormalizer(Identity);

/// A payload of `scry hook`, scry's capture hook, that times no tool call and starts no wait: it
/// is no run of the user's hooks, and the hook sends it as it starts, so its own run has no
/// command, end or outcome.
const CAPTURE_HOOK_PAYLOAD: SkipRule = SkipRule {
    name: RuleName::new("capture_hook_payload"),
    source: "a capture hook is not a hook run: `scry hook` writes its stdin payload \
             before it exits (`crates/cli/src/hook.rs`); the user's hook runs are the \
             transcript's `hook_*` attachments and OTel `hook_execution_complete` (Claude Code \
             2.1.312)",
    record: SkippedRecord::NothingToWrite,
};

impl HookNormalizer {
    pub(super) fn new() -> Self {
        Self(Identity::new(TOOLS_HOOK, [Arc::clone(&HOOK_KINDS)]))
    }
}

/// The event and optional evidence for pairing a late permission request.
#[derive(Deserialize)]
struct Payload<'a> {
    hook_event_name: HookEvent,
    #[serde(default, deserialize_with = "lenient")]
    tool_name: Option<ToolName>,
    #[serde(borrow)]
    tool_input: Option<&'a RawValue>,
}

impl Payload<'_> {
    fn tool_digest(&self) -> Option<Sha256Hash> {
        let name = self.tool_name.as_ref()?.as_str();
        let input = self.tool_input?.get();
        // In valid JSON the first token of a nonempty object is a quoted key.
        if name.trim().is_empty() || !input.strip_prefix('{')?.trim_start().starts_with('"') {
            return None;
        }
        // A literal NUL cannot occur in the raw JSON, so the boundary is unambiguous.
        let digest = Sha256::new()
            .chain_update(name)
            .chain_update([0])
            .chain_update(input)
            .finalize();
        Some(Sha256Hash::from_bytes(digest.into()))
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
    // A status line runs without scry's hooks, so it is no sign that approvals would be seen.
    if payload.hook_event_name.as_str() == crate::status_line::STATUS_LINE {
        return None;
    }
    let key = id.as_str().parse().ok()?;
    let wait = EventId::derive_in(CoreTable::Wait, OWNER, &[&key]);
    let wakes = if payload.hook_event_name.as_str() == "Stop" {
        #[derive(Deserialize)]
        struct Stop {
            session_crons: Vec<serde::de::IgnoredAny>,
        }
        serde_json::from_str::<Stop>(body).map_or(0, |s| {
            u32::try_from(s.session_crons.len()).unwrap_or(u32::MAX)
        })
    } else {
        0
    };
    let fact = scry_pipeline::HookFact::from_event(
        payload.hook_event_name.as_str(),
        at,
        wait,
        ids.tool_call,
        payload.tool_digest(),
        wakes,
        payload.tool_name.as_ref().map(ToolName::as_str),
    );
    Some((session, fact))
}

impl Normalizer for HookNormalizer {
    fn id(&self) -> &NormalizerId {
        &self.0.id
    }

    fn version(&self) -> u32 {
        4
    }

    fn inputs(&self) -> &[RawInput] {
        &self.0.inputs
    }

    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        let RawSignal::Log(log) = &record.raw().signal else {
            return MapOutcome::Malformed;
        };
        let native = ids(record.raw());
        let (Some(hook_id), Ok(payload), Some(place)) = (
            log.attributes
                .get(HOOK_ID)
                .and_then(|id| id.parse::<HookId>().ok()),
            serde_json::from_str::<Payload>(&log.body),
            Place::of(&native),
        ) else {
            return MapOutcome::Malformed;
        };
        let Ok(key) = hook_id.as_str().parse() else {
            return MapOutcome::Malformed;
        };
        // The payload has no time of its own; the agent received it as the hook ran.
        let ts = log.timestamp;
        let hook = ToolHook::from(&payload.hook_event_name);
        let mut attributes = BTreeMap::new();
        let can_pair = matches!(hook, ToolHook::Tool(ClaudeCodeToolHookEvent::PreToolUse))
            || (matches!(hook, ToolHook::PermissionRequest) && native.tool_call.is_none());
        if can_pair && let Some(digest) = payload.tool_digest() {
            attributes.insert(TOOL_DIGEST_KEY.to_owned(), digest.to_string());
        }
        let header =
            |table| record.header(EventId::derive_in(table, OWNER, &[&key]), ts, attributes);
        let row = match hook {
            ToolHook::Tool(event) => {
                // Claude Code names the tool call on every tool event's payload.
                let Some(call) = native.tool_call.as_ref() else {
                    return MapOutcome::Malformed;
                };
                CoreRow::ClaudeCodeToolHook(Box::new(ClaudeCodeToolHookRow {
                    header: header(CoreTable::ClaudeCodeToolHook),
                    session_id: place.session,
                    turn_id: place.turn,
                    tool_call_id: tool_call_id(call),
                    event,
                    fired_at: ts,
                }))
            }
            ToolHook::PermissionRequest => CoreRow::Wait(Box::new(WaitRow {
                header: header(CoreTable::Wait),
                step: place.step(ts),
                kind: WaitKind::Permission,
            })),
            ToolHook::Other => return MapOutcome::Skipped(CAPTURE_HOOK_PAYLOAD),
        };
        MapOutcome::Mapped(MappedRows::from(row))
    }
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, TimeZone, Utc};
    use proptest::prelude::*;
    use scry_schema::{SessionId, TurnId};

    use super::*;
    use scry_pipeline::{RawRecord, RecordOutcome, test_util};

    use crate::HOOK;
    use crate::normalize::conversation::records::{harness_normalizers, outcome};
    use crate::normalize::tools::test_support::{map_outcome, native, record, rows};

    fn at() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 2, 17, 0, 5)
            .single()
            .expect("a valid time")
    }

    fn payload(body: &str, hook_id: Option<&str>) -> RawRecord {
        let attributes: Vec<_> = hook_id.map(|id| (HOOK_ID, id)).into_iter().collect();
        record(HOOK, body, at(), &attributes)
    }

    fn map(body: &str, hook_id: Option<&str>) -> Option<Vec<CoreRow>> {
        rows(&HookNormalizer::new(), &payload(body, hook_id))
    }

    const MAIN_SESSION: &str = "5e55a0e1-0000-4000-8000-000000000001";
    const PROMPT: &str = "f1a7c000-0000-4000-8000-000000000001";

    #[test]
    fn a_pre_tool_use_without_input_still_opens_its_call() {
        let body = r#"{"hook_event_name":"PreToolUse","session_id":"s-1","tool_use_id":"a","tool_name":"Bash"}"#;
        let mapped = map(body, Some("pre"));
        let Some([CoreRow::ClaudeCodeToolHook(hook)]) = mapped.as_deref() else {
            panic!("the pre-hook alone");
        };
        assert_eq!(hook.event, ClaudeCodeToolHookEvent::PreToolUse);
        assert_eq!(hook.tool_call_id, tool_call_id(&native("a")));
        assert!(hook.header.attributes.is_empty());
    }

    #[test]
    fn a_status_line_is_no_evidence_that_hooks_see_approvals() {
        let fact = |event: &str| {
            let body = format!(r#"{{"hook_event_name":"{event}","session_id":"s-1"}}"#);
            let id = "h-1".parse().expect("an id");
            hook_fact(body.as_bytes(), &id, chrono::DateTime::UNIX_EPOCH).is_some()
        };
        assert!(fact("SessionStart"));
        assert!(!fact("StatusLine"));
    }

    #[test]
    fn only_a_nonempty_tool_name_and_input_supply_a_digest() {
        for fields in [
            r#""tool_name":"Bash""#,
            r#""tool_input":{"command":"make"}"#,
            r#""tool_name":"  ","tool_input":{"command":"make"}"#,
            r#""tool_name":42,"tool_input":{"command":"make"}"#,
            r#""tool_name":"Bash","tool_input":{ }"#,
            r#""tool_name":"Bash","tool_input":null"#,
            r#""tool_name":"Bash","tool_input":["make"]"#,
        ] {
            let body =
                format!(r#"{{"hook_event_name":"PermissionRequest","session_id":"s-1",{fields}}}"#);
            let mapped = map(&body, Some("ask"));
            let Some([CoreRow::Wait(wait)]) = mapped.as_deref() else {
                panic!("a wait without pairing evidence");
            };
            assert!(wait.header.attributes.is_empty(), "{fields}");
        }
    }

    #[test]
    fn a_permission_request_starts_a_wait_and_writes_no_hook_run() {
        let body = r#"{"hook_event_name":"PermissionRequest","session_id":"s-1","prompt_id":"p-1","tool_name":"Bash","tool_input":{"command":"ls"},"permission_suggestions":[]}"#;
        let mapped = map(body, Some("h-9"));
        let Some([CoreRow::Wait(wait)]) = mapped.as_deref() else {
            panic!("a wait alone");
        };
        assert_eq!(
            wait.header.event_id,
            EventId::derive_in(CoreTable::Wait, OWNER, &[&native("h-9")])
        );
        assert_eq!(wait.kind, WaitKind::Permission);
        assert_eq!(
            wait.header.attributes,
            BTreeMap::from([(
                TOOL_DIGEST_KEY.to_owned(),
                Sha256Hash::of(b"Bash\0{\"command\":\"ls\"}").to_string()
            )])
        );
        assert_eq!(
            (
                wait.step.session_id,
                wait.step.turn_id,
                wait.step.start_time,
                wait.step.parent_event_id,
                wait.step.end_time
            ),
            (
                SessionId::derive(OWNER, &[&native("s-1")]),
                Some(TurnId::derive(OWNER, &[&native("p-1")])),
                at(),
                None,
                None
            )
        );
        assert_eq!(outcome(&payload(body, Some("h-9"))), RecordOutcome::Mapped);
    }

    #[test]
    fn a_tool_event_times_the_tool_call_it_names_and_writes_no_hook_run() {
        for (body, event) in [
            (
                include_str!("../../../tests/fixtures/hooks/03-PreToolUse.json"),
                "PreToolUse",
            ),
            (
                include_str!("../../../tests/fixtures/hooks/06-PostToolUse.json"),
                "PostToolUse",
            ),
        ] {
            let raw = payload(body, Some("h-1"));
            let rows = test_util::rows(&harness_normalizers(), &raw);
            let [CoreRow::ClaudeCodeToolHook(hook)] = &rows[..] else {
                panic!("the tool hook time alone: {rows:?}");
            };
            assert_eq!(
                hook.header.event_id,
                EventId::derive_in(CoreTable::ClaudeCodeToolHook, OWNER, &[&native("h-1")])
            );
            assert_eq!(
                (
                    hook.session_id,
                    hook.turn_id,
                    hook.tool_call_id,
                    hook.event.as_str(),
                    hook.fired_at
                ),
                (
                    SessionId::derive(OWNER, &[&native(MAIN_SESSION)]),
                    Some(TurnId::derive(OWNER, &[&native(PROMPT)])),
                    tool_call_id(&native("toolu_fixture0001")),
                    event,
                    at()
                )
            );
            assert_eq!(outcome(&raw), RecordOutcome::Mapped, "{event}");
        }
    }

    #[test]
    fn a_subagents_tool_hook_time_and_permission_wait_land_in_the_subagent() {
        const AGENT: &str = "a5ub0000000000001";
        let subagent = SessionId::derive(OWNER, &[&native(AGENT)]);
        let root = SessionId::derive(OWNER, &[&native(MAIN_SESSION)]);
        let pre = format!(
            r#"{{"agent_id":"{AGENT}","hook_event_name":"PreToolUse","prompt_id":"{PROMPT}","session_id":"{MAIN_SESSION}","tool_input":{{"command":"ls"}},"tool_name":"Bash","tool_use_id":"toolu_sub1"}}"#
        );
        let timed = map(&pre, Some("h-1"));
        let Some([CoreRow::ClaudeCodeToolHook(hook)]) = timed.as_deref() else {
            panic!("the tool hook time alone");
        };
        assert_eq!(hook.session_id, subagent);
        let ask = format!(
            r#"{{"agent_id":"{AGENT}","hook_event_name":"PermissionRequest","prompt_id":"{PROMPT}","session_id":"{MAIN_SESSION}","tool_input":{{"command":"ls"}},"tool_name":"Bash"}}"#
        );
        let asked = map(&ask, Some("h-2"));
        let Some([CoreRow::Wait(wait)]) = asked.as_deref() else {
            panic!("a wait alone");
        };
        assert_eq!(
            (wait.step.session_id, wait.step.root_session_id),
            (subagent, Some(root))
        );
    }

    #[test]
    fn a_capture_hook_payload_that_times_no_call_and_starts_no_wait_is_skipped_once() {
        for body in [
            include_str!("../../../tests/fixtures/hooks/01-SessionStart.json"),
            include_str!("../../../tests/fixtures/hooks/02-UserPromptSubmit.json"),
            include_str!("../../../tests/fixtures/hooks/04-SubagentStart.json"),
            include_str!("../../../tests/fixtures/hooks/08-Notification.json"),
        ] {
            let raw = payload(body, Some("h-1"));
            assert_eq!(
                map_outcome(&HookNormalizer::new(), &raw),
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
    fn an_end_hook_keeps_its_end_and_writes_no_hook_run() {
        let raw = payload(
            include_str!("../../../tests/fixtures/hooks/07-Stop.json"),
            Some("h-4"),
        );
        let rows = test_util::rows(&harness_normalizers(), &raw);
        let [CoreRow::TurnEnd(end)] = &rows[..] else {
            panic!("the turn end alone: {rows:?}");
        };
        assert_eq!(
            (end.session_id, end.turn_id),
            (
                SessionId::derive(OWNER, &[&native(MAIN_SESSION)]),
                Some(TurnId::derive(OWNER, &[&native(PROMPT)]))
            )
        );
        assert_eq!(outcome(&raw), RecordOutcome::Mapped);
    }

    #[test]
    fn a_payload_without_its_hook_id_session_event_or_tool_call_is_malformed() {
        let start = include_str!("../../../tests/fixtures/hooks/01-SessionStart.json");
        let malformed = [
            payload(start, None),
            payload(start, Some("")),
            payload(r#"{"hook_event_name":"Stop"}"#, Some("h-1")),
            // Claude Code names the tool call on every tool event.
            payload(
                r#"{"hook_event_name":"PreToolUse","session_id":"s-1","tool_name":"Bash"}"#,
                Some("h-1"),
            ),
            payload(r#"{"session_id":"s-1"}"#, Some("h-1")),
            payload("not json", Some("h-1")),
            payload(start, Some("a\u{1f}b")),
        ];
        for raw in &malformed {
            assert_eq!(
                map_outcome(&HookNormalizer::new(), raw),
                MapOutcome::Malformed,
                "{raw:?}"
            );
            assert_eq!(outcome(raw), RecordOutcome::Malformed, "{raw:?}");
        }
    }

    proptest! {
        #[test]
        fn map_never_panics(body in any::<String>(), hook_id in any::<String>()) {
            let _ = map(&body, Some(&hook_id));
        }
    }
}
