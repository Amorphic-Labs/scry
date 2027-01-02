//! The tools linking rules: a permission wait to its tool call and to its end.

use std::collections::{BTreeSet, HashSet};

use chrono::{DateTime, TimeDelta, Utc};
use scry_pipeline::{LinkInput, Linker, Related};
use scry_schema::{
    CLAUDE_CODE_WAIT_LINKER, ClaudeCodeToolHookEvent, CoreRow, CoreTable, EdgeKind, EventId, Link,
    LinkerId, RawRef, UnitKind, WaitKind, WaitRow,
};

use crate::normalize::tools::{TOOL_DIGEST_KEY, is_user_decision, wait_end_id};

pub(crate) fn linkers() -> Vec<Box<dyn Linker>> {
    vec![Box::new(PermissionWait::new())]
}

/// Links each permission wait of a settled turn to its tool call. A wait starts at a
/// `PermissionRequest` hook, which names no tool call; the `PreToolUse` hook before it in the
/// turn does, since Claude Code checks one tool's permission right after that tool's
/// `PreToolUse` hooks. Each tool hook's time is when scry's agent received the capture hook's
/// payload (`core_claude_code_tool_hook`). A wait pairs when exactly one tool call is open at it:
/// past its `PreToolUse`, and not yet past its `PostToolUse` or `PostToolUseFailure`, its end, or
/// an earlier wait, which closes every call open at it. With none open, the request may have
/// arrived after its call ended, so it pairs only with the one call whose `PreToolUse` and user
/// decision identify it. A paired wait's end gets an `end_of` link unless competing decisions
/// make it ambiguous.
///
/// A hook record is lost only when the agent is down as the hook fires. A wait whose own
/// `PreToolUse` record was lost, while exactly one other call of the turn runs without a prompt,
/// pairs with that call: nothing in the rows tells the two apart.
pub(crate) struct PermissionWait {
    id: LinkerId,
}

impl PermissionWait {
    pub(crate) fn new() -> Self {
        Self {
            id: CLAUDE_CODE_WAIT_LINKER.parse().expect("a valid linker id"),
        }
    }
}

/// A change to the turn's open tool calls that pairing reads, in the order it happened.
#[derive(Clone, Copy)]
enum CallChange<'a> {
    /// A `PreToolUse` hook fired for the tool call it names.
    Opened(EventId),
    /// A `PostToolUse` or `PostToolUseFailure` hook fired for the call, or the call ended: a
    /// call denied without a prompt ends without a `PostToolUse`.
    Closed(EventId),
    /// A permission wait that names no tool call started, closing every call open at it.
    Wait(&'a WaitRow),
}

struct TimelineEntry<'a> {
    time: DateTime<Utc>,
    raw_ref: RawRef,
    change: CallChange<'a>,
}

impl<'a> TimelineEntry<'a> {
    fn from_row(row: &'a CoreRow) -> Option<Self> {
        let (time, change) = match row {
            // A transcript hook attachment records when Claude Code wrote it, not when the
            // hook fired.
            CoreRow::ClaudeCodeToolHook(hook) => {
                let call = hook.tool_call_id;
                let change = match hook.event {
                    ClaudeCodeToolHookEvent::PreToolUse => CallChange::Opened(call),
                    ClaudeCodeToolHookEvent::PostToolUse
                    | ClaudeCodeToolHookEvent::PostToolUseFailure => CallChange::Closed(call),
                };
                (hook.fired_at, change)
            }
            CoreRow::ToolCallEnd(end) => (end.end_time, CallChange::Closed(end.header.event_id)),
            CoreRow::Wait(wait)
                if wait.kind == WaitKind::Permission && wait.step.parent_event_id.is_none() =>
            {
                (wait.step.start_time, CallChange::Wait(wait))
            }
            _ => return None,
        };
        Some(Self {
            time,
            raw_ref: row.header().raw_ref,
            change,
        })
    }
}

// A request's time is when scry's agent received its hook, so a quick decision can carry an earlier
// one. A longer gap leaves the request unlinked rather than risk pairing it with the wrong call. A
// decision before receipt proves no duration.
const RECEIPT_LAG: TimeDelta = TimeDelta::milliseconds(100);

fn only<T>(mut matches: impl Iterator<Item = T>) -> Option<T> {
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

/// A closed call whose pre-hook and user decision identify this late request in the turn.
fn late_call(rows: &[CoreRow], wait: &WaitRow) -> Option<EventId> {
    let digest = wait.header.attributes.get(TOOL_DIGEST_KEY)?;
    let turn = wait.step.turn_id?;
    let in_turn = || {
        rows.iter().filter(|row| {
            row.header().tenant_id == wait.header.tenant_id
                && row.session_id() == Some(wait.step.session_id)
                && row.turn_id() == Some(turn)
        })
    };

    // The request names no call, so the digest must identify a single pre-hook.
    let pre = only(in_turn().filter_map(|row| match row {
        CoreRow::ClaudeCodeToolHook(hook)
            if hook.event == ClaudeCodeToolHookEvent::PreToolUse
                && hook.header.attributes.get(TOOL_DIGEST_KEY) == Some(digest) =>
        {
            Some(hook)
        }
        _ => None,
    }))?;
    let call = pre.tool_call_id;

    // The first post-hook or transcript result closes the call, as in the open-call rule.
    // A later result cannot extend the interval in which the user could have decided.
    let closed = in_turn()
        .filter_map(TimelineEntry::from_row)
        .filter_map(|entry| match entry.change {
            CallChange::Closed(id) => (id == call).then_some(entry.time),
            CallChange::Opened(_) | CallChange::Wait(_) => None,
        })
        .min()?;
    let decision = only(in_turn().filter_map(|row| match row {
        CoreRow::ToolCallDecision(d) if d.tool_call_id == call => Some(d),
        _ => None,
    }))?;
    let end_id = wait_end_id(call);
    let end = only(in_turn().filter_map(|row| match row {
        CoreRow::WaitEnd(end) if end.header.event_id == end_id => Some(end),
        _ => None,
    }))?;
    let decided = end.end_time;

    // A second indistinguishable prompt or pre-hook leaves ownership ambiguous.
    for row in in_turn() {
        match row {
            CoreRow::Wait(other)
                if other.kind == WaitKind::Permission
                    && other.header.event_id != wait.header.event_id
                    && other.header.attributes.get(TOOL_DIGEST_KEY) == Some(digest) =>
            {
                return None;
            }
            CoreRow::ClaudeCodeToolHook(hook)
                if hook.tool_call_id == call
                    && hook.header.event_id != pre.header.event_id
                    && hook.event == ClaudeCodeToolHookEvent::PreToolUse =>
            {
                return None;
            }
            _ => {}
        }
    }

    // Only the same OTel record can prove which user decision ended this wait.
    let received = wait.step.start_time;
    (decision.header.raw_ref == end.header.raw_ref
        && decision.header.ts == decided
        && is_user_decision(&decision.decision_source)
        && end.decision_source.as_ref() == Some(&decision.decision_source)
        && end.permission_decision.as_ref() == Some(&decision.permission_decision)
        && pre.fired_at <= decided
        && decided <= closed
        && closed < received
        && received - decided <= RECEIPT_LAG)
        .then_some(call)
}

impl Linker for PermissionWait {
    fn id(&self) -> &LinkerId {
        &self.id
    }

    fn version(&self) -> u32 {
        4
    }

    fn unit(&self) -> UnitKind {
        UnitKind::Turn
    }

    // The turn's end settles the unit before the idle timeout.
    fn reads(&self) -> &[CoreTable] {
        &[
            CoreTable::Wait,
            CoreTable::ClaudeCodeToolHook,
            CoreTable::ToolCallEnd,
            CoreTable::ToolCallDecision,
            CoreTable::WaitEnd,
            CoreTable::TurnEnd,
        ]
    }

    fn related(&self) -> Related {
        Related::Nothing
    }

    fn link(&self, input: &LinkInput<'_>) -> Vec<Link> {
        // Hooks reach the agent in the order they fire; the raw position breaks a tie in time.
        let mut timeline: Vec<_> = input
            .rows
            .iter()
            .filter_map(TimelineEntry::from_row)
            .collect();
        timeline.sort_by_key(|entry| (entry.time, entry.raw_ref));

        // A turn can retain several decisions but only one wait end per call. The first
        // end stored cannot tell us when the person answered, even if the answers agree.
        let mut ends: HashSet<_> = input
            .rows
            .iter()
            .filter_map(|row| match row {
                CoreRow::WaitEnd(end) => Some((end.header.tenant_id, end.header.event_id)),
                _ => None,
            })
            .collect();
        let mut decided = HashSet::new();
        for row in input.rows {
            if let CoreRow::ToolCallDecision(decision) = row
                && !decided.insert((decision.header.tenant_id, decision.tool_call_id))
            {
                ends.remove(&(
                    decision.header.tenant_id,
                    wait_end_id(decision.tool_call_id),
                ));
            }
        }

        // Claude Code runs some tool calls in parallel, so with two calls open either could be
        // the one whose prompt opened, and none of them is left open to a later wait. A call
        // pairs with at most one wait.
        let mut links = Vec::new();
        let mut open = BTreeSet::new();
        let mut consumed = HashSet::new();
        for entry in timeline {
            match entry.change {
                CallChange::Opened(call) => {
                    open.insert(call);
                }
                CallChange::Closed(call) => {
                    open.remove(&call);
                }
                CallChange::Wait(wait) => {
                    let paired = if open.is_empty() {
                        late_call(input.rows, wait).filter(|call| !consumed.contains(call))
                    } else {
                        let paired = only(open.iter().copied());
                        consumed.extend(std::mem::take(&mut open));
                        paired
                    };
                    if let Some(call) = paired {
                        let tenant = wait.header.tenant_id;
                        let wait = wait.header.event_id;
                        links.push(Link::Edge {
                            kind: EdgeKind::ParentToolCall,
                            child: wait,
                            parent: call,
                        });
                        let end = wait_end_id(call);
                        if ends.contains(&(tenant, end)) {
                            links.push(Link::Edge {
                                kind: EdgeKind::EndOf,
                                child: end,
                                parent: wait,
                            });
                        }
                    }
                }
            }
        }
        links
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeDelta, TimeZone};
    use scry_pipeline::RawRecord;
    use scry_pipeline::envelope::HOOK_ID;
    use scry_schema::{SessionId, TableRows, ToolCallDecisionRow, TurnId, Unit};

    use super::*;
    use crate::normalize::tools::test_support::{native, normalized, record};
    use crate::normalize::tools::{OWNER, normalizers};
    use crate::{HOOK, OTEL, TRANSCRIPT};

    fn start() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 2, 17, 0, 0)
            .single()
            .expect("a valid time")
    }

    fn ms(offset: i64) -> DateTime<Utc> {
        start() + TimeDelta::milliseconds(offset)
    }

    /// A hook payload of `event` in session `s-1`'s turn `p-1`, received at `at`.
    fn hook(event: &str, tool_use_id: Option<&str>, hook_id: &str, at: DateTime<Utc>) -> RawRecord {
        let tool = tool_use_id.map_or(String::new(), |id| format!(r#","tool_use_id":"{id}""#));
        let body = format!(
            r#"{{"hook_event_name":"{event}","session_id":"s-1","prompt_id":"p-1","tool_name":"Bash","tool_input":{{"command":"make"}}{tool}}}"#
        );
        record(HOOK, &body, at, &[(HOOK_ID, hook_id)])
    }

    /// The assistant line that calls `tool_use_id`, written at `at`. Like Claude Code's, it
    /// names no prompt.
    fn call_line(tool_use_id: &str, at: DateTime<Utc>) -> RawRecord {
        let body = format!(
            r#"{{"type":"assistant","sessionId":"s-1","timestamp":"{}","message":{{"content":[{{"type":"tool_use","id":"{tool_use_id}","name":"Bash","input":{{"command":"make"}}}}]}}}}"#,
            at.to_rfc3339()
        );
        record(TRANSCRIPT, &body, at, &[])
    }

    /// The user line that ends `tool_use_id` refused, written at `at`.
    fn refusal(tool_use_id: &str, at: DateTime<Utc>) -> RawRecord {
        let body = format!(
            r#"{{"type":"user","uuid":"u-{tool_use_id}","sessionId":"s-1","promptId":"p-1","timestamp":"{}","message":{{"content":[{{"type":"tool_result","tool_use_id":"{tool_use_id}","content":"Permission denied","is_error":true}}]}}}}"#,
            at.to_rfc3339()
        );
        record(TRANSCRIPT, &body, at, &[])
    }

    /// The OTel `tool_decision` for `tool_use_id`, emitted at `at`.
    fn decision(tool_use_id: &str, answer: &str, source: &str, at: DateTime<Utc>) -> RawRecord {
        record(
            OTEL,
            "claude_code.tool_decision",
            at,
            &[
                ("event.name", "tool_decision"),
                ("session.id", "s-1"),
                ("prompt.id", "p-1"),
                ("tool_use_id", tool_use_id),
                ("decision", answer),
                ("source", source),
            ],
        )
    }

    /// The links of turn `p-1` of session `s-1`, from the rows of `rows` the store reads for
    /// that unit: the linker's tables, in that session and turn.
    fn link(rows: &[CoreRow]) -> Vec<Link> {
        let linker = PermissionWait::new();
        let session = SessionId::derive(OWNER, &[&native("s-1")]);
        let turn = TurnId::derive(OWNER, &[&native("p-1")]);
        let unit_rows: Vec<CoreRow> = rows
            .iter()
            .filter(|row| {
                linker.reads().contains(&row.table())
                    && row.session_id() == Some(session)
                    && row.turn_id() == Some(turn)
            })
            .cloned()
            .collect();
        linker.link(&LinkInput {
            unit: Unit::Turn { session, turn },
            rows: &unit_rows,
            related: &[],
            raw: scry_pipeline::RawLines::Read(&[]),
        })
    }

    fn tool_call_id(tool_use_id: &str) -> EventId {
        EventId::derive_in(CoreTable::ToolCall, OWNER, &[&native(tool_use_id)])
    }

    fn wait_id(hook_id: &str) -> EventId {
        EventId::derive_in(CoreTable::Wait, OWNER, &[&native(hook_id)])
    }

    fn edge(wait_hook: &str, tool_use_id: &str) -> Link {
        Link::Edge {
            kind: EdgeKind::ParentToolCall,
            child: wait_id(wait_hook),
            parent: tool_call_id(tool_use_id),
        }
    }

    fn end_of(wait_hook: &str, tool_use_id: &str) -> Link {
        Link::Edge {
            kind: EdgeKind::EndOf,
            child: wait_end_id(tool_call_id(tool_use_id)),
            parent: wait_id(wait_hook),
        }
    }

    /// A permission wait measured in a scripted session.
    struct MeasuredWait {
        /// How long the script waited before answering, in seconds.
        scripted_s: i64,
        /// The `PermissionRequest` hook's offset from the prompt opening, in milliseconds.
        request_ms: i64,
        /// The `tool_decision` event's offset from the answer, in milliseconds.
        decision_ms: i64,
        /// The person's decision.
        answer: &'static str,
        /// Who decided, as the `tool_decision` event's `source`.
        source: &'static str,
    }

    /// Ten permission waits measured in scripted sessions of Claude Code 2.1.312.
    const MEASURED: [MeasuredWait; 10] = [
        MeasuredWait {
            scripted_s: 3,
            request_ms: -144,
            decision_ms: 9,
            answer: "accept",
            source: "user_temporary",
        },
        MeasuredWait {
            scripted_s: 6,
            request_ms: -30,
            decision_ms: 19,
            answer: "accept",
            source: "user_temporary",
        },
        MeasuredWait {
            scripted_s: 9,
            request_ms: -53,
            decision_ms: 11,
            answer: "accept",
            source: "user_temporary",
        },
        MeasuredWait {
            scripted_s: 12,
            request_ms: -33,
            decision_ms: 13,
            answer: "accept",
            source: "user_temporary",
        },
        MeasuredWait {
            scripted_s: 5,
            request_ms: -3,
            decision_ms: 57,
            answer: "reject",
            source: "user_reject",
        },
        MeasuredWait {
            scripted_s: 2,
            request_ms: 14,
            decision_ms: 5,
            answer: "accept",
            source: "user_temporary",
        },
        MeasuredWait {
            scripted_s: 4,
            request_ms: 11,
            decision_ms: 2,
            answer: "accept",
            source: "user_temporary",
        },
        MeasuredWait {
            scripted_s: 6,
            request_ms: 36,
            decision_ms: 4,
            answer: "accept",
            source: "user_temporary",
        },
        MeasuredWait {
            scripted_s: 8,
            request_ms: 22,
            decision_ms: 1,
            answer: "accept",
            source: "user_temporary",
        },
        MeasuredWait {
            scripted_s: 3,
            request_ms: 9,
            decision_ms: 1,
            answer: "reject",
            source: "user_reject",
        },
    ];

    #[test]
    fn the_ten_measured_waits_pair_with_their_tool_calls() {
        // One tool call per wait, 20 s apart, each prompt opening 300 ms after its
        // `PreToolUse`; every record arrives in the order it happened.
        let records: Vec<RawRecord> = MEASURED
            .iter()
            .enumerate()
            .flat_map(
                |(
                    i,
                    &MeasuredWait {
                        scripted_s,
                        request_ms,
                        decision_ms,
                        answer,
                        source,
                    },
                )| {
                    let opened = 20_000 * i64::try_from(i).expect("a small index");
                    let tool = format!("toolu_{i}");
                    [
                        call_line(&tool, ms(opened - 400)),
                        hook(
                            "PreToolUse",
                            Some(&tool),
                            &format!("pre-{i}"),
                            ms(opened - 300),
                        ),
                        hook(
                            "PermissionRequest",
                            None,
                            &format!("ask-{i}"),
                            ms(opened + request_ms),
                        ),
                        decision(
                            &tool,
                            answer,
                            source,
                            ms(opened + scripted_s * 1000 + decision_ms),
                        ),
                    ]
                },
            )
            .collect();
        let rows = normalized(&records);

        let expected: Vec<Link> = (0..MEASURED.len())
            .flat_map(|i| {
                let (ask, tool) = (format!("ask-{i}"), format!("toolu_{i}"));
                [edge(&ask, &tool), end_of(&ask, &tool)]
            })
            .collect();
        assert_eq!(link(&rows), expected);

        // Each wait's end gives the wait's length and the person's answer.
        for (
            i,
            &MeasuredWait {
                scripted_s,
                request_ms,
                decision_ms,
                answer,
                source,
            },
        ) in MEASURED.iter().enumerate()
        {
            let started = rows.iter().find_map(|row| match row {
                CoreRow::Wait(w) if w.header.event_id == wait_id(&format!("ask-{i}")) => {
                    Some(w.step.start_time)
                }
                _ => None,
            });
            let end_id = wait_end_id(tool_call_id(&format!("toolu_{i}")));
            let ended = rows.iter().find_map(|row| match row {
                CoreRow::WaitEnd(end) if end.header.event_id == end_id => Some((
                    end.end_time,
                    end.permission_decision
                        .as_ref()
                        .map(|d| d.as_str().to_owned()),
                    end.decision_source.as_ref().map(|s| s.as_str().to_owned()),
                )),
                _ => None,
            });
            let (Some(started), Some((ended, decided, by))) = (started, ended) else {
                panic!("wait {i} has its start and end");
            };
            assert_eq!(
                (ended - started).num_milliseconds(),
                scripted_s * 1000 + decision_ms - request_ms,
                "wait {i}"
            );
            assert_eq!(
                (decided.as_deref(), by.as_deref()),
                (Some(answer), Some(source)),
                "wait {i}"
            );
        }
    }

    #[test]
    fn a_wait_nobody_answered_through_otel_has_no_end() {
        let rows = normalized(&[
            call_line("toolu_1", ms(0)),
            hook("PreToolUse", Some("toolu_1"), "pre-1", ms(100)),
            hook("PermissionRequest", None, "ask-1", ms(150)),
            decision("toolu_2", "accept", "user_temporary", ms(3_000)),
        ]);
        assert_eq!(link(&rows), [edge("ask-1", "toolu_1")]);
    }

    fn late_request() -> [RawRecord; 4] {
        [
            hook("PreToolUse", Some("a"), "pre", ms(10)),
            decision("a", "reject", "user_reject", ms(40)),
            refusal("a", ms(42)),
            hook("PermissionRequest", None, "ask", ms(50)),
        ]
    }

    #[test]
    fn a_late_request_links_the_matching_closed_call_without_moving_either_time() {
        let mut records = Vec::from(late_request());
        records.extend([
            record(
                HOOK,
                r#"{"hook_event_name":"PreToolUse","session_id":"s-1","prompt_id":"p-1","tool_use_id":"b","tool_name":"Bash","tool_input":{"command":"test"}}"#,
                ms(12),
                &[(HOOK_ID, "other")],
            ),
            refusal("b", ms(49)),
        ]);
        let expected = [edge("ask", "a"), end_of("ask", "a")];
        let rows = normalized(&records);
        assert_eq!(link(&rows), expected);
        assert!(rows.iter().any(|row| matches!(row, CoreRow::Wait(wait)
            if wait.step.start_time == ms(50) && wait.step.end_time.is_none())));
        assert!(rows.iter().any(|row| matches!(row, CoreRow::WaitEnd(end)
            if end.end_time == ms(40))));
        records.reverse();
        assert_eq!(link(&normalized(&records)), expected);
    }

    #[test]
    fn a_post_hook_can_close_the_call_before_its_transcript_result_arrives() {
        let expected = [edge("ask", "a"), end_of("ask", "a")];
        for event in ["PostToolUse", "PostToolUseFailure"] {
            let [pre, _, _, ask] = late_request();
            let mut records = vec![
                pre,
                hook("PostToolUse", Some("b"), "other", ms(25)),
                decision("a", "accept", "user_temporary", ms(40)),
                hook(event, Some("a"), "post", ms(42)),
                ask,
            ];
            assert_eq!(link(&stored_rows(&records)), expected, "{event}");
            records.push(refusal("a", ms(60)));
            records.reverse();
            assert_eq!(link(&stored_rows(&records)), expected, "{event}");
        }

        // A later hook cannot move the close past an earlier transcript result.
        let [pre, decision, _, ask] = late_request();
        let rows = stored_rows(&[
            pre,
            refusal("a", ms(39)),
            decision,
            hook("PostToolUseFailure", Some("a"), "post", ms(42)),
            ask,
        ]);
        assert_eq!(link(&rows), []);
    }

    #[test]
    fn a_late_request_needs_a_user_decision_during_the_call_and_within_the_receipt_limit() {
        for (decided_ms, closed_ms, received_ms) in [(9, 42, 50), (43, 42, 50), (40, 42, 141)] {
            let [pre, _, _, _] = late_request();
            let rows = normalized(&[
                pre,
                decision("a", "reject", "user_reject", ms(decided_ms)),
                refusal("a", ms(closed_ms)),
                hook("PermissionRequest", None, "ask", ms(received_ms)),
            ]);
            assert!(
                link(&rows).is_empty(),
                "decision at {decided_ms} ms, receipt at {received_ms} ms"
            );
        }
        let [pre, decision, close, _] = late_request();
        let boundary = hook("PermissionRequest", None, "ask", ms(140));
        assert_eq!(
            link(&normalized(&[pre, decision, close, boundary])),
            [edge("ask", "a"), end_of("ask", "a")]
        );
    }

    #[test]
    fn only_a_prompt_while_the_call_is_open_consumes_it() {
        let paired = [edge("ask-b", "b"), edge("ask", "a"), end_of("ask", "a")];
        for (opened_ms, requested_ms, expected) in [(15, 20, &[][..]), (43, 45, &paired[..])] {
            let mut records = Vec::from(late_request());
            records.extend([
                record(
                    HOOK,
                    r#"{"hook_event_name":"PreToolUse","session_id":"s-1","prompt_id":"p-1","tool_use_id":"b","tool_name":"Run","tool_input":{"command":"test"}}"#,
                    ms(opened_ms),
                    &[(HOOK_ID, "pre-b")],
                ),
                record(
                    HOOK,
                    r#"{"hook_event_name":"PermissionRequest","session_id":"s-1","prompt_id":"p-1","tool_name":"Run","tool_input":{"command":"test"}}"#,
                    ms(requested_ms),
                    &[(HOOK_ID, "ask-b")],
                ),
            ]);
            assert_eq!(link(&normalized(&records)), expected);
        }
    }

    fn stored_rows(records: &[RawRecord]) -> Vec<CoreRow> {
        TableRows::group(normalized(records))
            .into_iter()
            .flat_map(TableRows::into_rows)
            .collect()
    }

    #[test]
    fn stored_decisions_distinguish_competing_answers_from_retries() {
        for (answer, source, time, retry) in [
            ("accept", "user_temporary", 38, false),
            ("accept", "user_temporary", 40, false),
            ("reject", "user_abort", 40, false),
            ("accept", "user_reject", 40, false),
            ("accept", "config", 38, false),
            ("reject", "user_reject", 38, false),
            ("reject", "user_reject", 40, true),
        ] {
            let mut records = Vec::from(late_request());
            let mut extra = decision("a", answer, source, ms(time));
            extra.offset = 9;
            records.push(extra);
            for _ in 0..2 {
                let stored = stored_rows(&records);
                let decisions = stored
                    .iter()
                    .filter(|row| row.table() == CoreTable::ToolCallDecision)
                    .count();
                assert_eq!(decisions, if retry { 1 } else { 2 }, "{answer}/{source}");
                if retry {
                    assert_eq!(link(&stored), [edge("ask", "a"), end_of("ask", "a")]);
                } else {
                    assert!(link(&stored).is_empty(), "{answer}/{source}");
                }
                records.reverse();
            }
        }
    }

    #[test]
    fn another_tenants_decision_cannot_hide_a_unique_late_match() {
        let mut extra = decision("a", "accept", "user_temporary", ms(38));
        extra.tenant_id = "00000000-0000-0000-0000-000000000042"
            .parse()
            .expect("a tenant");
        let mut records = vec![extra];
        records.extend(late_request());
        assert_eq!(
            link(&stored_rows(&records)),
            [edge("ask", "a"), end_of("ask", "a")]
        );
    }

    #[test]
    fn an_open_call_keeps_its_prompt_but_conflicting_decisions_cannot_end_it() {
        let stored = stored_rows(&[
            hook("PreToolUse", Some("a"), "pre", ms(10)),
            hook("PermissionRequest", None, "ask", ms(20)),
            decision("a", "accept", "user_temporary", ms(38)),
            decision("a", "reject", "user_reject", ms(40)),
        ]);
        assert_eq!(link(&stored), [edge("ask", "a")]);
    }

    #[test]
    fn repeated_answers_at_different_times_cannot_prove_when_an_open_wait_ended() {
        let mut records = [
            hook("PreToolUse", Some("a"), "pre", ms(10)),
            hook("PermissionRequest", None, "ask", ms(20)),
            decision("a", "accept", "user_temporary", ms(38)),
            decision("a", "accept", "user_temporary", ms(40)),
        ];
        records[3].offset = 9;
        assert_eq!(link(&stored_rows(&records)), [edge("ask", "a")]);
        records.reverse();
        assert_eq!(link(&stored_rows(&records)), [edge("ask", "a")]);
    }

    #[test]
    fn a_late_request_cannot_reuse_a_call_or_choose_between_competing_records() {
        for extra in [
            hook("PermissionRequest", None, "again", ms(60)),
            hook("PreToolUse", Some("b"), "another", ms(5)),
            hook("PostToolUseFailure", Some("a"), "failed", ms(25)),
            decision("a", "accept", "user_temporary", ms(38)),
            decision("a", "accept", "config", ms(38)),
        ] {
            let mut records = Vec::from(late_request());
            records.extend([extra, refusal("b", ms(35))]);
            assert_eq!(link(&normalized(&records)), []);
        }
        let mut records = Vec::from(late_request());
        records.push(hook("PermissionRequest", None, "first", ms(20)));
        assert_eq!(
            link(&normalized(&records)),
            [edge("first", "a"), end_of("first", "a")]
        );
    }

    #[test]
    fn different_names_or_raw_inputs_cannot_identify_a_closed_call() {
        for fields in [
            r#""tool_name":"Run","tool_input":{"command":"make"}"#,
            r#""tool_name":"Bash","tool_input":{"command":"test"}"#,
            r#""tool_name":"Bash","tool_input":{ "command":"make"}"#,
            r#""tool_name":"Bash","tool_input":{}"#,
        ] {
            let [pre, decision, close, _] = late_request();
            let body = format!(
                r#"{{"hook_event_name":"PermissionRequest","session_id":"s-1","prompt_id":"p-1",{fields}}}"#
            );
            let ask = record(HOOK, &body, ms(50), &[(HOOK_ID, "ask")]);
            assert!(
                link(&normalized(&[pre, decision, close, ask])).is_empty(),
                "{fields}"
            );
        }
    }

    #[test]
    fn a_late_request_needs_the_same_decision_record_in_the_same_session_and_turn() {
        for table in [
            CoreTable::ToolCallDecision,
            CoreTable::WaitEnd,
            CoreTable::ClaudeCodeToolHook,
        ] {
            let mut missing = normalized(&late_request());
            missing.retain(|row| row.table() != table);
            assert!(link(&missing).is_empty(), "missing {table:?}");
        }
        let changes: [fn(&mut ToolCallDecisionRow); 6] = [
            |d| d.header.raw_ref.offset += 1,
            |d| {
                d.header.tenant_id = "00000000-0000-0000-0000-000000000042"
                    .parse()
                    .expect("a tenant");
            },
            |d| d.session_id = SessionId::derive(OWNER, &[&native("other")]),
            |d| d.turn_id = Some(TurnId::derive(OWNER, &[&native("other")])),
            |d| d.turn_id = None,
            |d| d.decision_source = "config".parse().expect("a source"),
        ];
        for change in changes {
            let mut changed = normalized(&late_request());
            for row in &mut changed {
                if let CoreRow::ToolCallDecision(decision) = row {
                    change(decision);
                }
            }
            let wait = changed
                .iter()
                .find_map(|row| match row {
                    CoreRow::Wait(wait) => Some(wait),
                    _ => None,
                })
                .expect("the request");
            assert_eq!(late_call(&changed, wait), None);
        }
    }

    #[test]
    fn a_wait_without_a_pre_tool_use_of_its_own_stays_unlinked() {
        let rows = normalized(&[
            hook("PermissionRequest", None, "ask-0", ms(0)),
            hook("PreToolUse", Some("toolu_1"), "pre-1", ms(1_000)),
            hook("PermissionRequest", None, "ask-1", ms(1_050)),
            hook("PermissionRequest", None, "ask-2", ms(2_000)),
        ]);
        assert_eq!(link(&rows), [edge("ask-1", "toolu_1")]);
    }

    #[test]
    fn a_transcripts_hook_run_opens_no_tool_call() {
        // A `PreToolUse` hook's attachment, written after the wait opened, as a later line.
        let attachment = format!(
            r#"{{"type":"attachment","uuid":"a-1","sessionId":"s-1","promptId":"p-1","timestamp":"{}","attachment":{{"type":"hook_success","hookEvent":"PreToolUse","toolUseID":"toolu_2","command":"./check.sh","exitCode":0}}}}"#,
            ms(200).to_rfc3339()
        );
        let rows = normalized(&[
            hook("PreToolUse", Some("toolu_1"), "pre-1", ms(100)),
            hook("PermissionRequest", None, "ask-1", ms(150)),
            record(TRANSCRIPT, &attachment, ms(200), &[]),
            hook("PermissionRequest", None, "ask-2", ms(300)),
        ]);
        assert!(rows.iter().any(|row| matches!(row, CoreRow::HookRun(_))));
        assert_eq!(link(&rows), [edge("ask-1", "toolu_1")]);
    }

    #[test]
    fn hooks_in_the_same_millisecond_pair_in_arrival_order() {
        let mut pre = hook("PreToolUse", Some("toolu_1"), "pre-1", ms(0));
        let mut ask = hook("PermissionRequest", None, "ask-1", ms(0));
        (pre.offset, ask.offset) = (4, 5);
        assert_eq!(link(&normalized(&[ask, pre])), [edge("ask-1", "toolu_1")]);
    }

    #[test]
    fn a_tool_call_allowed_without_a_prompt_leaves_the_next_wait_to_its_own_tool_call() {
        let rows = normalized(&[
            hook("PreToolUse", Some("toolu_1"), "pre-1", ms(0)),
            hook("PostToolUse", Some("toolu_1"), "post-1", ms(500)),
            hook("PreToolUse", Some("toolu_2"), "pre-2", ms(900)),
            hook("PermissionRequest", None, "ask-2", ms(950)),
        ]);
        assert_eq!(link(&rows), [edge("ask-2", "toolu_2")]);
    }

    #[test]
    fn a_tool_call_that_failed_leaves_the_next_wait_to_its_own_tool_call() {
        let rows = normalized(&[
            hook("PreToolUse", Some("toolu_1"), "pre-1", ms(0)),
            hook("PostToolUseFailure", Some("toolu_1"), "post-1", ms(500)),
            hook("PreToolUse", Some("toolu_2"), "pre-2", ms(900)),
            hook("PermissionRequest", None, "ask-2", ms(950)),
        ]);
        assert_eq!(link(&rows), [edge("ask-2", "toolu_2")]);
    }

    #[test]
    fn a_tool_call_that_failed_beside_another_leaves_the_wait_to_the_other() {
        let rows = normalized(&[
            hook("PreToolUse", Some("toolu_1"), "pre-1", ms(0)),
            hook("PreToolUse", Some("toolu_2"), "pre-2", ms(10)),
            hook("PostToolUseFailure", Some("toolu_1"), "post-1", ms(500)),
            hook("PermissionRequest", None, "ask-2", ms(550)),
        ]);
        assert_eq!(link(&rows), [edge("ask-2", "toolu_2")]);
    }

    #[test]
    fn a_tool_call_denied_without_a_prompt_leaves_the_next_wait_to_its_own_tool_call() {
        let rows = normalized(&[
            hook("PreToolUse", Some("toolu_1"), "pre-1", ms(0)),
            refusal("toolu_1", ms(200)),
            hook("PreToolUse", Some("toolu_2"), "pre-2", ms(900)),
            hook("PermissionRequest", None, "ask-2", ms(950)),
        ]);
        assert_eq!(link(&rows), [edge("ask-2", "toolu_2")]);
    }

    // Two permission-gated calls of one message run in parallel: both `PreToolUse` hooks run
    // before either prompt opens.
    #[test]
    fn a_wait_while_two_tool_calls_are_open_stays_unlinked() {
        let rows = normalized(&[
            call_line("toolu_a", ms(0)),
            call_line("toolu_b", ms(0)),
            hook("PreToolUse", Some("toolu_a"), "pre-a", ms(10)),
            hook("PreToolUse", Some("toolu_b"), "pre-b", ms(12)),
            hook("PermissionRequest", None, "ask-a", ms(40)),
            decision("toolu_a", "accept", "user_temporary", ms(3_000)),
            hook("PermissionRequest", None, "ask-b", ms(3_050)),
            decision("toolu_b", "reject", "user_reject", ms(6_000)),
        ]);
        assert_eq!(link(&rows), []);
    }

    // A hook record is lost when the agent is down as the hook fires.
    #[test]
    fn a_wait_whose_pre_tool_use_was_lost_stays_unlinked() {
        let rows = normalized(&[
            hook("PreToolUse", Some("toolu_1"), "pre-1", ms(0)),
            hook("PostToolUse", Some("toolu_1"), "post-1", ms(500)),
            hook("PermissionRequest", None, "ask-2", ms(950)),
        ]);
        assert_eq!(link(&rows), []);
    }

    // Wait c's `PreToolUse` was lost; toolu_a, whose own prompt was ask-a, must not take it.
    #[test]
    fn a_wait_with_two_tool_calls_open_leaves_neither_to_a_later_wait() {
        let rows = normalized(&[
            hook("PreToolUse", Some("toolu_a"), "pre-a", ms(10)),
            hook("PreToolUse", Some("toolu_b"), "pre-b", ms(12)),
            hook("PermissionRequest", None, "ask-a", ms(40)),
            decision("toolu_a", "accept", "user_temporary", ms(3_000)),
            hook("PostToolUse", Some("toolu_b"), "post-b", ms(3_020)),
            hook("PermissionRequest", None, "ask-c", ms(3_050)),
            decision("toolu_c", "reject", "user_reject", ms(6_000)),
        ]);
        assert_eq!(link(&rows), []);
    }

    // The cost of the rule above: ask-2 belongs to toolu_b, but toolu_b was open at ask-1.
    #[test]
    fn a_wait_after_one_with_two_tool_calls_open_stays_unlinked_even_when_one_call_ran() {
        let rows = normalized(&[
            hook("PreToolUse", Some("toolu_a"), "pre-a", ms(0)),
            hook("PreToolUse", Some("toolu_b"), "pre-b", ms(10)),
            hook("PermissionRequest", None, "ask-1", ms(40)),
            hook("PostToolUse", Some("toolu_a"), "post-a", ms(3_000)),
            hook("PermissionRequest", None, "ask-2", ms(3_050)),
        ]);
        assert_eq!(link(&rows), []);
    }

    // toolu_b's `PreToolUse` was lost while toolu_a ran without a prompt: the rows can't tell
    // ask-b from a prompt for toolu_a, so ask-b pairs with toolu_a.
    #[test]
    fn a_wait_whose_pre_tool_use_was_lost_pairs_with_the_one_call_running_without_a_prompt() {
        let rows = normalized(&[
            hook("PreToolUse", Some("toolu_a"), "pre-a", ms(0)),
            hook("PermissionRequest", None, "ask-b", ms(50)),
            decision("toolu_b", "accept", "user_temporary", ms(3_000)),
            hook("PostToolUse", Some("toolu_a"), "post-a", ms(4_000)),
        ]);
        assert_eq!(link(&rows), [edge("ask-b", "toolu_a")]);
    }

    #[test]
    fn a_hook_that_names_the_open_tool_call_without_ending_it_leaves_it_open() {
        let rows = normalized(&[
            hook("PreToolUse", Some("toolu_1"), "pre-1", ms(0)),
            hook("PermissionRequest", Some("toolu_1"), "ask-1", ms(50)),
        ]);
        assert_eq!(link(&rows), [edge("ask-1", "toolu_1")]);
    }

    #[test]
    fn only_a_permission_wait_without_its_tool_call_is_paired() {
        let mut rows = normalized(&[
            hook("PreToolUse", Some("toolu_1"), "pre-1", ms(0)),
            hook("PermissionRequest", None, "ask-1", ms(50)),
        ]);
        let Some(CoreRow::Wait(permission)) = rows
            .iter()
            .find(|row| matches!(row, CoreRow::Wait(_)))
            .cloned()
        else {
            panic!("the permission wait");
        };
        let other_wait = |kind, parent, id: &str| {
            let mut other = permission.clone();
            other.kind = kind;
            other.step.parent_event_id = parent;
            other.header.event_id = wait_id(id);
            CoreRow::Wait(other)
        };
        rows.insert(2, other_wait(WaitKind::UserInput, None, "question"));
        rows.insert(
            2,
            other_wait(WaitKind::Permission, Some(tool_call_id("toolu_0")), "named"),
        );
        assert_eq!(link(&rows), [edge("ask-1", "toolu_1")]);
    }

    #[test]
    fn the_tools_normalizers_and_linker_are_registered_at_their_versions() {
        let normalizers: Vec<_> = normalizers()
            .iter()
            .map(|normalizer| (normalizer.id().to_string(), normalizer.version()))
            .collect();
        assert_eq!(
            normalizers,
            [
                ("claude-code.tools.transcript".to_owned(), 15),
                ("claude-code.tools.hook".to_owned(), 4),
                ("claude-code.tools.otel".to_owned(), 7),
            ]
        );
        let linkers: Vec<_> = linkers()
            .iter()
            .map(|linker| (linker.id().to_string(), linker.version()))
            .collect();
        assert_eq!(linkers, [("claude-code.wait".to_owned(), 4)]);
    }
}
