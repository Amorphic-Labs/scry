//! Rollouts as Codex wrote them before 0.153.0: a response's usage only in a `token_count`, items
//! without ids, and forks that copy their parent's lines. Every line has the shape its version's
//! `protocol/src/protocol.rs` and `protocol/src/models.rs` serialize.

use scry_schema::{ModelId, TurnId, USAGE_SOURCE_ATTRIBUTE, UncountedReason};
use serde_json::json;

use super::super::rollout::{REPEATED_USAGE, UNNAMED_TURN};
use super::*;

// Codex's thread and turn ids are `UUIDv7`s, which sort by the time they were made.
const PARENT: &str = "019c0000-0000-7000-8000-0000000000a0";
const PARENT_TURN: &str = "019c0000-1000-7000-8000-0000000000a1";
const THREAD: &str = "019c0000-2000-7000-8000-0000000000b0";
const TURN: &str = "019c0000-3000-7000-8000-0000000000b1";
const LATER_TURN: &str = "019c0000-4000-7000-8000-0000000000b2";

/// One response's or a running total's counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counts {
    input: u64,
    cached: u64,
    output: u64,
    reasoning: u64,
}

impl Counts {
    const fn new(input: u64, cached: u64, output: u64, reasoning: u64) -> Self {
        Self {
            input,
            cached,
            output,
            reasoning,
        }
    }

    const fn plus(self, other: Self) -> Self {
        Self {
            input: self.input + other.input,
            cached: self.cached + other.cached,
            output: self.output + other.output,
            reasoning: self.reasoning + other.reasoning,
        }
    }

    fn sum(counts: &[Self]) -> Self {
        counts.iter().copied().fold(Self::default(), Self::plus)
    }

    /// Codex's `TokenUsage`, whose total leaves out the reasoning, a part of the output.
    fn usage(self) -> Value {
        json!({
            "input_tokens": self.input,
            "cached_input_tokens": self.cached,
            "output_tokens": self.output,
            "reasoning_output_tokens": self.reasoning,
            "total_tokens": self.input + self.output,
        })
    }

    /// What `call` counts, back in Codex's own terms.
    fn of(call: &LlmCallRow) -> Self {
        let TokenBuckets {
            input_uncached,
            cache_read,
            cache_write_5m,
            cache_write_1h: _,
            output,
        } = call.tokens;
        let count = |bucket: Option<u64>| bucket.expect("a counted bucket");
        Self {
            input: count(input_uncached) + count(cache_read) + count(cache_write_5m),
            cached: count(cache_read),
            output: count(output),
            reasoning: count(call.output_reasoning),
        }
    }
}

const FIRST: Counts = Counts::new(9_000, 0, 200, 64);
const SECOND: Counts = Counts::new(9_400, 8_960, 120, 0);
const THIRD: Counts = Counts::new(9_800, 9_344, 80, 32);
const FOURTH: Counts = Counts::new(10_100, 9_728, 60, 0);

/// A line written `seconds` after the rollout's first.
fn line_at(seconds: u32, kind: &str, payload: &Value) -> String {
    json!({
        "timestamp": format!("2000-01-01T00:{:02}:{:02}.000Z", seconds / 60, seconds % 60),
        "type": kind,
        "payload": payload,
    })
    .to_string()
}

fn event(seconds: u32, payload: &Value) -> String {
    line_at(seconds, "event_msg", payload)
}

fn item(seconds: u32, payload: &Value) -> String {
    line_at(seconds, "response_item", payload)
}

fn meta(seconds: u32, version: &str, thread: &str, fork_of: Option<&str>) -> String {
    let mut payload = json!({
        "id": thread,
        "timestamp": "2000-01-01T00:00:00.000Z",
        "cwd": "/work/demo",
        "originator": "codex_cli_rs",
        "cli_version": version,
        "source": "cli",
        "model_provider": "openai",
    });
    if let Some(parent) = fork_of {
        payload["forked_from_id"] = json!(parent);
    }
    line_at(seconds, "session_meta", &payload)
}

/// The first line of a subagent that thread [`PARENT`] spawned, which names its parent there alone.
fn spawned_meta(version: &str) -> String {
    let payload = json!({
        "id": THREAD,
        "timestamp": "2000-01-01T00:00:00.000Z",
        "cwd": "/work/demo",
        "originator": "codex_cli_rs",
        "cli_version": version,
        "source": {"subagent": {"thread_spawn": {
            "parent_thread_id": PARENT, "depth": 1, "agent_path": "/root/helper",
            "agent_nickname": null, "agent_role": null,
        }}},
        "thread_source": "subagent",
        "model_provider": "openai",
    });
    line_at(0, "session_meta", &payload)
}

fn turn_started(seconds: u32, turn: &str) -> String {
    let payload = json!({"type": "task_started", "turn_id": turn, "model_context_window": 258_400});
    event(seconds, &payload)
}

fn turn_context(seconds: u32, model: &str, effort: &str) -> String {
    let payload = json!({
        "cwd": "/work/demo",
        "approval_policy": "on-request",
        "sandbox_policy": {"type": "read-only"},
        "model": model,
        "effort": effort,
        "summary": "auto",
    });
    line_at(seconds, "turn_context", &payload)
}

/// A prompt, as the model reads it and as the event that copies it.
fn prompt(seconds: u32, text: &str) -> [String; 2] {
    [
        item(
            seconds,
            &json!({"type": "message", "role": "user",
                "content": [{"type": "input_text", "text": text}]}),
        ),
        event(
            seconds,
            &json!({"type": "user_message", "message": text, "images": [], "local_images": []}),
        ),
    ]
}

/// A reply, as the model wrote it and as the event that copies it.
fn reply(seconds: u32, text: &str) -> [String; 2] {
    [
        event(seconds, &json!({"type": "agent_message", "message": text})),
        item(
            seconds,
            &json!({"type": "message", "role": "assistant",
                "content": [{"type": "output_text", "text": text}]}),
        ),
    ]
}

fn token_count(seconds: u32, total: Counts, last: Counts) -> String {
    usage_line(seconds, &total.usage(), &last.usage())
}

/// Codex's estimate of the context's tokens: no count but the total.
fn estimate(seconds: u32, total: Counts, tokens: u64) -> String {
    let mut last = Counts::default().usage();
    last["total_tokens"] = json!(tokens);
    usage_line(seconds, &total.usage(), &last)
}

fn usage_line(seconds: u32, total: &Value, last: &Value) -> String {
    let payload = json!({
        "type": "token_count",
        "info": {
            "total_token_usage": total,
            "last_token_usage": last,
            "model_context_window": 258_400,
        },
        "rate_limits": {
            "limit_id": "codex",
            "limit_name": null,
            "primary": {"used_percent": 2.0, "window_minutes": 300, "resets_at": 946_702_800},
            "secondary": null,
            "credits": null,
            "plan_type": "plus",
            "rate_limit_reached_type": null,
        },
    });
    event(seconds, &payload)
}

fn records(thread: &str, lines: &[String]) -> Vec<RawRecord> {
    let path =
        format!("/codex-home/sessions/2000/01/01/rollout-2000-01-01T00-00-00-{thread}.jsonl");
    rollout_records(Path::new(&path), &lines.join("\n"), 0)
}

fn readings(thread: &str, lines: &[String]) -> Vec<scry_count::ModelCallLine> {
    records(thread, lines)
        .iter()
        .enumerate()
        .flat_map(|(i, raw)| {
            (crate::calls::STREAMS[0].read)(raw)
                .unwrap_or_else(|error| panic!("line {i}: {error:?}"))
        })
        .filter_map(|line| match line.holds {
            scry_count::Held::Model(call) => Some(call),
            _ => None,
        })
        .collect()
}

#[test]
fn a_fork_of_a_fork_keeps_each_total_in_the_thread_that_produced_it() {
    let settings = |id| {
        event(
            0,
            &json!({"type":"thread_settings_applied", "thread_id":id,
        "thread_settings":{"model":"gpt-test"}}),
        )
    };
    let parent = meta(0, "0.150.0", PARENT, None);
    let first = token_count(0, FIRST, FIRST);
    let second = token_count(0, FIRST.plus(SECOND), SECOND);
    let root = readings(PARENT, &[parent.clone(), first.clone()]);
    let fork = meta(0, "0.150.0", THREAD, Some(PARENT));
    let child = readings(
        THREAD,
        &[
            fork.clone(),
            parent.clone(),
            first.clone(),
            settings(THREAD),
            second.clone(),
        ],
    );
    let nested = readings(
        "grandchild",
        &[
            meta(0, "0.150.0", "grandchild", Some(THREAD)),
            fork,
            parent,
            first.clone(),
            settings(THREAD),
            second,
        ],
    );
    assert_eq!(nested.len(), 2);
    assert_eq!(nested[0].id.event(), root[0].id.event());
    assert_eq!(nested[1].id.event(), child[1].id.event());
    let unrelated = readings("other", &[meta(0, "0.150.0", "other", None), first]);
    assert_ne!(unrelated[0].id.event(), root[0].id.event());
}

#[test]
fn a_damaged_running_total_leaves_the_recorded_response_intact() {
    let record = line_at(
        1,
        "token_usage_record",
        &json!({
            "thread_id": THREAD, "turn_id": TURN, "response_id": "response",
            "usage": FIRST.usage(), "thread_token_usage": {"total_tokens": 0}
        }),
    );
    let calls = readings(THREAD, &[meta(0, "0.170.0", THREAD, None), record]);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id.event(), call_id(&native("response")).into());
}

#[test]
fn a_repeated_turn_start_cannot_claim_another_turns_model() {
    let calls = readings(
        THREAD,
        &[
            meta(0, "0.170.0", THREAD, None),
            turn_started(1, TURN),
            line_at(
                2,
                "turn_context",
                &json!({"turn_id": TURN, "model":"earlier"}),
            ),
            turn_started(3, LATER_TURN),
            line_at(
                4,
                "token_usage_record",
                &json!({
                    "thread_id":THREAD,"turn_id":LATER_TURN,"response_id":"response","usage":FIRST.usage()
                }),
            ),
        ],
    );
    assert_eq!(calls[0].model, None);
}

#[test]
fn a_response_moved_across_turns_does_not_take_the_other_turns_model() {
    let record = line_at(
        3,
        "token_usage_record",
        &json!({
            "thread_id": THREAD, "turn_id": TURN, "response_id": "response",
            "usage": FIRST.usage()
        }),
    );
    let calls = readings(
        THREAD,
        &[
            meta(0, "0.170.0", THREAD, None),
            turn_started(1, LATER_TURN),
            turn_context(2, "other", "high"),
            record,
        ],
    );
    assert_eq!(calls[0].model, None);
}

/// Each call's counts, turn and end, in seconds after the rollout's first line, in order.
fn counted(rows: &[CoreRow]) -> Vec<(Counts, Option<TurnId>, i64)> {
    let first = Utc
        .with_ymd_and_hms(2000, 1, 1, 0, 0, 0)
        .single()
        .expect("a valid time");
    calls(rows)
        .into_iter()
        .map(|call| {
            let end = call.step.end_time.expect("a call's line ends it");
            assert_eq!(call.step.session_id, session_id(&native(THREAD)));
            (
                Counts::of(call),
                call.step.turn_id,
                (end - first).num_seconds(),
            )
        })
        .collect()
}

/// The model and the effort each call asked for, in order.
fn asked(rows: &[CoreRow]) -> Vec<String> {
    calls(rows)
        .into_iter()
        .map(|call| {
            let model = call.requested_model.as_ref().expect("a model");
            let effort = call.reasoning_effort.as_ref().expect("an effort");
            format!("{model} {effort}")
        })
        .collect()
}

/// Each message's text, in order.
fn texts(rows: &[CoreRow]) -> Vec<String> {
    rows.iter()
        .filter_map(|row| match row {
            CoreRow::ContentMessages(content) => Some(content.text.to_string()),
            _ => None,
        })
        .collect()
}

fn assert_nothing_is_lost(records: &[RawRecord]) {
    for record in records {
        let outcome = outcome(record);
        assert!(
            !matches!(outcome, RecordOutcome::Unmapped | RecordOutcome::Malformed),
            "{outcome:?}: {record:?}"
        );
    }
}

/// 0.130.0: two responses in one turn, the first with a tool call, and one in the next. A new
/// rate limit rewrites the last count, once even in the next turn.
fn two_turns() -> Vec<String> {
    let mut lines = vec![
        meta(0, "0.130.0", THREAD, None),
        turn_started(1, TURN),
        turn_context(1, "gpt-test-codex", "high"),
    ];
    lines.extend(prompt(1, "Rename the helper."));
    lines.extend([
        event(
            2,
            &json!({"type": "token_count", "info": null, "rate_limits": null}),
        ),
        event(
            4,
            &json!({"type": "agent_reasoning", "text": "Find it first."}),
        ),
        item(
            4,
            &json!({"type": "reasoning", "encrypted_content": "c2VhbGVk",
                "summary": [{"type": "summary_text", "text": "Find it first."}]}),
        ),
        item(
            5,
            &json!({"type": "function_call", "name": "exec_command", "call_id": "call_1",
                "arguments": "{\"cmd\":\"rg helper\"}"}),
        ),
        token_count(5, FIRST, FIRST),
        item(
            6,
            &json!({"type": "function_call_output", "call_id": "call_1", "output": "lib.rs"}),
        ),
        token_count(7, FIRST, FIRST),
    ]);
    lines.extend(reply(8, "Renamed."));
    let total = FIRST.plus(SECOND);
    lines.extend([
        token_count(9, total, SECOND),
        event(
            9,
            &json!({"type": "task_complete", "turn_id": TURN, "last_agent_message": "Renamed."}),
        ),
        turn_started(20, LATER_TURN),
        turn_context(20, "gpt-test-mini", "low"),
    ]);
    lines.extend(prompt(20, "Rename the helper."));
    lines.push(token_count(21, total, SECOND));
    lines.extend(reply(23, "Already done."));
    lines.push(token_count(24, total.plus(THIRD), THIRD));
    lines
}

#[test]
fn a_rollout_without_usage_records_counts_each_response_once_with_its_turn_and_model() {
    let records = records(THREAD, &two_turns());
    assert_nothing_is_lost(&records);
    let rows = normalize(&records);
    let (turn, later) = (turn_id(&native(TURN)), turn_id(&native(LATER_TURN)));
    let expected = [
        (FIRST, Some(turn), 5),
        (SECOND, Some(turn), 9),
        (THIRD, Some(later), 24),
    ];
    assert_eq!(counted(&rows), expected);
    assert_eq!(
        asked(&rows),
        [
            "gpt-test-codex high",
            "gpt-test-codex high",
            "gpt-test-mini low"
        ]
    );
    // A later pass meets the same lines again.
    let resent: Vec<_> = records.iter().chain(&records).cloned().collect();
    assert_eq!(normalize(&resent), rows);
    // Raw stored before the agent looked for older versions maps the same: nothing it stamps for
    // them is on these lines.
    let stamps: BTreeSet<&str> = records
        .iter()
        .flat_map(|record| record.resource.keys().map(String::as_str))
        .collect();
    let always_stamped = [
        "codex.effort",
        "codex.model",
        "codex.turn_id",
        envelope::HARNESS_VERSION,
    ];
    assert_eq!(stamps, BTreeSet::from(always_stamped));
}

#[test]
fn a_repeated_count_is_a_known_copy_not_a_duplicate() {
    let copies = records(THREAD, &two_turns())
        .iter()
        .filter(|record| outcome(record) == RecordOutcome::KnownCopy(REPEATED_USAGE))
        .count();
    // The loop counts each call's first line as mapped, and the rest under the rule.
    assert_eq!(copies, 5, "three calls' counts and two repeats");
}

#[test]
fn messages_without_ids_are_kept_once_each_and_keyed_on_their_line() {
    let rows = normalize(&records(THREAD, &two_turns()));
    assert_eq!(
        texts(&rows),
        [
            "Rename the helper.",
            "Find it first.",
            "Renamed.",
            // The same words again are another prompt, not a copy.
            "Rename the helper.",
            "Already done.",
        ]
    );
    let ids: BTreeSet<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::Message(message) => Some((message.header.event_id, &message.native_id)),
            _ => None,
        })
        .collect();
    assert_eq!(ids.len(), 5);
    assert!(ids.iter().all(|(_, id)| id.as_str().starts_with("offset:")));
}

#[test]
fn a_compactions_own_response_is_a_call_and_the_estimate_after_it_is_not() {
    let total = FIRST.plus(SECOND);
    let mut lines = vec![
        meta(0, "0.130.0", THREAD, None),
        turn_started(1, TURN),
        turn_context(1, "gpt-test-codex", "high"),
        token_count(5, FIRST, FIRST),
        // The summary's own response, then the context's new size, twice.
        token_count(9, total, SECOND),
        line_at(
            9,
            "compacted",
            &json!({"message": "Summary.", "replacement_history": []}),
        ),
        estimate(9, total, 3_100),
        event(9, &json!({"type": "context_compacted"})),
        estimate(10, total, 3_100),
        token_count(12, total.plus(THIRD), THIRD),
    ];
    // A full window sets the total to the window's size and starts the counts over.
    lines.push(usage_line(
        14,
        &json!({"input_tokens": 0, "cached_input_tokens": 0, "output_tokens": 0,
            "reasoning_output_tokens": 0, "total_tokens": 258_400}),
        &json!({"input_tokens": 0, "cached_input_tokens": 0, "output_tokens": 0,
            "reasoning_output_tokens": 0, "total_tokens": 229_800}),
    ));
    let mut after_full = FOURTH.usage();
    after_full["total_tokens"] = json!(258_400 + FOURTH.input + FOURTH.output);
    lines.push(usage_line(16, &after_full, &FOURTH.usage()));

    let records = records(THREAD, &lines);
    assert_nothing_is_lost(&records);
    let rows = normalize(&records);
    let turn = Some(turn_id(&native(TURN)));
    assert_eq!(
        counted(&rows),
        [
            (FIRST, turn, 5),
            (SECOND, turn, 9),
            (THIRD, turn, 12),
            (FOURTH, turn, 16)
        ]
    );
    let compactions: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::Compaction(row) => Some((row.tokens_after_estimated, row.llm_call_id)),
            _ => None,
        })
        .collect();
    assert_eq!(compactions, [(Some(3_100), None)]);
}

#[test]
fn a_fork_counts_neither_its_parents_copied_calls_nor_the_total_it_starts_from() {
    for version in ["0.130.0", "0.142.0", "0.150.0"] {
        let mut lines = vec![
            meta(0, version, THREAD, Some(PARENT)),
            // The copy, whose lines carry the time they were copied.
            meta(0, version, PARENT, None),
            turn_started(0, PARENT_TURN),
            turn_context(0, "gpt-parent", "low"),
        ];
        lines.extend(prompt(0, "The parent's prompt."));
        lines.push(token_count(0, FIRST, FIRST));
        if version == "0.150.0" {
            lines.push(event(
                0,
                &json!({"type": "thread_settings_applied", "thread_id": THREAD,
                    "thread_settings": {"model": "gpt-test-codex"}}),
            ));
        }
        lines.extend([
            turn_started(0, TURN),
            turn_context(0, "gpt-test-codex", "high"),
        ]);
        lines.extend(prompt(0, "The fork's prompt."));
        // The new thread's first count repeats the total it was forked with.
        lines.push(token_count(2, FIRST, FIRST));
        lines.push(token_count(4, FIRST.plus(SECOND), SECOND));
        let seen = readings(THREAD, &lines);
        assert_eq!(
            seen.last().unwrap().origin,
            scry_count::LineOrigin::Own,
            "{version}"
        );
        let records = records(THREAD, &lines);
        assert_nothing_is_lost(&records);
        let rows = normalize(&records);
        let turn = Some(turn_id(&native(TURN)));
        assert_eq!(counted(&rows), [(SECOND, turn, 4)], "{version}");
        assert_eq!(texts(&rows), ["The fork's prompt."], "{version}");
        let turns = rows.iter().filter(|row| matches!(row, CoreRow::Turn(_)));
        assert_eq!(turns.count(), 1, "{version}");
    }
}

#[test]
fn a_subagent_keeps_only_its_own_lines_though_none_says_whether_it_copied_its_parents() {
    // 0.130.0: a subagent forked from its parent's last turns copies from one of the parent's
    // prompts on, and one that forks nothing starts with its own turn.
    let total = FIRST.plus(SECOND);
    let mut copy = prompt(0, "The parent's prompt.").to_vec();
    copy.extend([
        token_count(0, FIRST, FIRST),
        token_count(0, total, SECOND),
        turn_started(0, PARENT_TURN),
    ]);
    copy.extend(prompt(0, "The parent's next prompt."));
    for (copied, inherited) in [(copy, total), (Vec::new(), Counts::default())] {
        let mut lines = vec![spawned_meta("0.130.0")];
        lines.extend(copied);
        lines.extend([
            turn_started(1, TURN),
            turn_context(1, "gpt-test-codex", "high"),
        ]);
        lines.extend(prompt(1, "The subagent's prompt."));
        lines.push(token_count(4, inherited.plus(THIRD), THIRD));
        let records = records(THREAD, &lines);
        assert_nothing_is_lost(&records);
        let rows = normalize(&records);
        assert_eq!(counted(&rows), [(THIRD, Some(turn_id(&native(TURN))), 4)]);
        assert_eq!(asked(&rows), ["gpt-test-codex high"]);
        assert_eq!(texts(&rows), ["The subagent's prompt."]);
        let relations: Vec<_> = rows
            .iter()
            .filter_map(|row| match row {
                CoreRow::Session(session) => Some(session.relation),
                _ => None,
            })
            .collect();
        assert_eq!(relations, [Some(Relation::Subagent)]);
    }
}

#[test]
fn a_fork_that_names_no_parent_and_no_turns_starts_after_the_pause_that_ends_its_copy() {
    // 0.63.0 names neither the forked thread nor any turn.
    let mut lines = vec![
        meta(0, "0.63.0", THREAD, None),
        meta(0, "0.63.0", PARENT, None),
        turn_context(0, "gpt-parent", "low"),
    ];
    lines.extend(prompt(0, "The parent's prompt."));
    lines.push(token_count(0, FIRST, FIRST));
    lines.extend(prompt(30, "The fork's prompt."));
    lines.extend([
        turn_context(30, "gpt-test-codex", "high"),
        token_count(33, SECOND, SECOND),
        event(
            40,
            &json!({"type": "turn_aborted", "reason": "interrupted"}),
        ),
    ]);
    let records = records(THREAD, &lines);
    assert_nothing_is_lost(&records);
    let rows = normalize(&records);
    assert_eq!(counted(&rows), [(SECOND, None, 33)]);
    assert_eq!(texts(&rows), ["The fork's prompt."]);
    assert_eq!(
        records.last().map(outcome),
        Some(RecordOutcome::Skipped(UNNAMED_TURN))
    );
}

#[test]
fn a_fork_whose_first_lines_follow_its_copy_at_once_keeps_its_model_and_effort() {
    // 0.99.0: `codex fork <id> <prompt>` sends the prompt as the thread starts, so no pause tells
    // the fork's first lines from the copy.
    let mut lines = vec![
        meta(0, "0.99.0", THREAD, Some(PARENT)),
        meta(0, "0.99.0", PARENT, None),
        turn_context(0, "gpt-parent", "low"),
    ];
    lines.extend(prompt(0, "The parent's prompt."));
    lines.push(token_count(0, FIRST, FIRST));
    lines.extend(prompt(0, "The fork's prompt."));
    let total = FIRST.plus(SECOND);
    lines.extend([
        turn_context(0, "gpt-test-codex", "high"),
        token_count(5, total, SECOND),
        token_count(9, total.plus(THIRD), THIRD),
    ]);
    let records = records(THREAD, &lines);
    assert_nothing_is_lost(&records);
    let rows = normalize(&records);
    assert_eq!(counted(&rows), [(SECOND, None, 5), (THIRD, None, 9)]);
    assert_eq!(asked(&rows), ["gpt-test-codex high", "gpt-test-codex high"]);
}

#[test]
fn a_rollout_a_newer_version_goes_on_with_takes_its_later_calls_from_their_records_alone() {
    for version in ["0.130.0", "0.142.0", "0.150.0"] {
        let mut total = FIRST.plus(SECOND);
        let mut lines = vec![
            meta(0, version, THREAD, None),
            turn_started(1, TURN),
            turn_context(1, "gpt-test-codex", "high"),
            token_count(5, FIRST, FIRST),
            token_count(9, total, SECOND),
            // Resumed: the restored count comes back before the first new response.
            turn_started(20, LATER_TURN),
            turn_context(20, "gpt-test-codex", "high"),
            token_count(21, total, SECOND),
        ];
        for (seconds, response, counts) in [(23, "resp-3", THIRD), (27, "resp-4", FOURTH)] {
            total = total.plus(counts);
            lines.extend([
                line_at(
                    seconds,
                    "token_usage_record",
                    &json!({"thread_id": THREAD, "turn_id": LATER_TURN, "session_id": THREAD,
                        "root_turn_id": LATER_TURN, "response_id": response,
                        "usage": counts.usage(), "turn_token_usage": counts.usage(),
                        "thread_token_usage": counts.usage()}),
                ),
                token_count(seconds + 1, total, counts),
                token_count(seconds + 2, total, counts),
            ]);
        }
        let records = records(THREAD, &lines);
        assert_nothing_is_lost(&records);
        let rows = normalize(&records);
        let (turn, later) = (turn_id(&native(TURN)), turn_id(&native(LATER_TURN)));
        let calls = counted(&rows);
        assert_eq!(
            calls,
            [
                (FIRST, Some(turn), 5),
                (SECOND, Some(turn), 9),
                (THIRD, Some(later), 23),
                (FOURTH, Some(later), 27),
            ],
            "{version}"
        );
        let counts: Vec<Counts> = calls.into_iter().map(|(counts, ..)| counts).collect();
        assert_eq!(Counts::sum(&counts), total, "{version}");
        let resent: Vec<_> = records.iter().chain(&records).cloned().collect();
        assert_eq!(normalize(&resent), rows, "{version}");
    }
}

/// Each call's counts, where they come from, its model and its turn, in order.
fn sourced(rows: &[CoreRow]) -> Vec<(Counts, Option<&str>, Option<&str>, bool)> {
    calls(rows)
        .into_iter()
        .map(|call| {
            let attributes = &call.header.attributes;
            (
                Counts::of(call),
                attributes.get(USAGE_SOURCE_ATTRIBUTE).map(String::as_str),
                call.requested_model.as_ref().map(ModelId::as_str),
                call.step.turn_id.is_some(),
            )
        })
        .collect()
}

const MODEL_NAME: &str = "gpt-test-codex";

/// The model's first output in a rollout.
fn output() -> String {
    line_at(
        2,
        "response_item",
        &json!({"type": "message", "role": "assistant",
            "content": [{"type": "output_text", "text": "Done."}]}),
    )
}

/// A rollout of `version` without `token_usage_record`s: its first line, one turn with an output, and
/// `lines`.
fn without_records(version: &str, lines: Vec<String>) -> Vec<RawRecord> {
    let mut all = vec![
        meta(0, version, THREAD, None),
        turn_started(1, TURN),
        turn_context(1, MODEL_NAME, "high"),
        output(),
    ];
    all.extend(lines);
    let records = records(THREAD, &all);
    assert_nothing_is_lost(&records);
    records
}

#[test]
fn a_newer_rollouts_counts_write_no_call_before_the_first_output() {
    // A total before the first output can belong to an earlier file.
    let lines = [
        meta(0, "0.153.0", THREAD, None),
        token_count(5, FIRST, FIRST),
    ];
    assert_eq!(counted(&normalize(&records(THREAD, &lines))), []);
    // A build that names no release may write either.
    let lines = [meta(0, "0.0.0", THREAD, None), token_count(5, FIRST, FIRST)];
    assert_eq!(counted(&normalize(&records(THREAD, &lines))), []);
}

#[test]
fn a_newer_rollout_without_usage_records_counts_each_response_from_its_totals() {
    let total = FIRST.plus(SECOND);
    // A build that names no release writes the records too, as a newer one does.
    for version in ["0.153.0", "0.170.0", "0.0.0"] {
        let lines = vec![
            token_count(5, FIRST, FIRST),
            // A new rate limit repeats the count.
            token_count(6, FIRST, FIRST),
            token_count(9, total, SECOND),
        ];
        let rows = normalize(&without_records(version, lines));
        assert_eq!(
            sourced(&rows),
            [
                (FIRST, None, Some(MODEL_NAME), true),
                (SECOND, None, Some(MODEL_NAME), true),
            ],
            "{version}"
        );
    }
}

#[test]
fn a_thread_that_goes_on_in_a_second_file_counts_from_the_total_it_repeats() {
    let lines = [
        meta(0, "0.170.0", THREAD, None),
        turn_started(1, TURN),
        turn_context(1, MODEL_NAME, "high"),
        line_at(
            1,
            "response_item",
            &json!({"type": "message", "role": "user",
                "content": [{"type": "input_text", "text": "Go on."}]}),
        ),
        // The first file counts this response.
        token_count(1, FIRST, FIRST),
        output(),
        token_count(5, FIRST.plus(SECOND), SECOND),
    ];
    let seen = readings(THREAD, &lines);
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].origin, scry_count::LineOrigin::Own);
    let records = records(THREAD, &lines);
    assert_nothing_is_lost(&records);
    assert_eq!(
        sourced(&normalize(&records)),
        [(SECOND, None, Some(MODEL_NAME), true)]
    );
}

#[test]
fn a_newer_rollout_with_usage_records_takes_no_call_from_its_totals() {
    let record = |seconds: u32, response: &str, counts: Counts| {
        line_at(
            seconds,
            "token_usage_record",
            &json!({"thread_id": THREAD, "turn_id": TURN, "response_id": response,
                "usage": counts.usage()}),
        )
    };
    let lines = vec![
        record(5, "resp-1", FIRST),
        token_count(5, FIRST, FIRST),
        // A response the total leaves out, as a compaction's, and a total that runs on.
        record(8, "resp-2", SECOND),
        token_count(9, FIRST.plus(THIRD), THIRD),
    ];
    let rows = normalize(&without_records("0.170.0", lines));
    let counts: Vec<Counts> = calls(&rows).into_iter().map(Counts::of).collect();
    assert_eq!(counts, [FIRST, SECOND]);
}

#[test]
fn what_a_total_gains_between_two_readings_is_worked_out_when_both_name_one_model_and_day() {
    // The second total holds a response no line records.
    let total = FIRST.plus(SECOND).plus(THIRD);
    let lines = vec![token_count(5, FIRST, FIRST), token_count(9, total, THIRD)];
    let rows = normalize(&without_records("0.170.0", lines));
    assert_eq!(
        sourced(&rows),
        [
            (FIRST, None, Some(MODEL_NAME), true),
            (THIRD, None, Some(MODEL_NAME), true),
            (SECOND, Some("worked_out"), Some(MODEL_NAME), true),
        ]
    );

    // A new thread starts at zero, so what its first total holds is worked out too.
    let lines = vec![token_count(9, FIRST.plus(SECOND), SECOND)];
    let rows = normalize(&without_records("0.170.0", lines));
    assert_eq!(
        sourced(&rows),
        [
            (SECOND, None, Some(MODEL_NAME), true),
            (FIRST, Some("worked_out"), Some(MODEL_NAME), true),
        ]
    );
}

#[test]
fn what_no_two_readings_place_has_no_model_and_no_turn() {
    let unexplained = |counts| (counts, Some("unexplained"), None, false);
    let recorded = |counts, model| (counts, None, Some(model), true);
    let total = FIRST.plus(SECOND).plus(THIRD);
    let next_day = token_count(9, total, THIRD).replace("2000-01-01T", "2000-01-02T");
    for (case, lines, model) in [
        (
            "another model between the two",
            vec![
                turn_context(8, "gpt-test-mini", "low"),
                token_count(9, total, THIRD),
            ],
            "gpt-test-mini",
        ),
        ("another day", vec![next_day], MODEL_NAME),
        (
            "the first model again after a different one",
            vec![
                turn_context(6, "gpt-test-mini", "low"),
                turn_context(8, MODEL_NAME, "high"),
                token_count(9, total, THIRD),
            ],
            MODEL_NAME,
        ),
    ] {
        let lines = [vec![token_count(5, FIRST, FIRST)], lines].concat();
        let rows = normalize(&without_records("0.170.0", lines));
        assert_eq!(
            sourced(&rows),
            [
                recorded(FIRST, MODEL_NAME),
                recorded(THIRD, model),
                unexplained(SECOND),
            ],
            "{case}"
        );
    }

    // A total that falls started again from zero, and holds more than its last response.
    let lines = vec![
        token_count(5, FIRST.plus(FIRST), FIRST),
        token_count(9, SECOND.plus(THIRD), THIRD),
    ];
    let rows = normalize(&without_records("0.170.0", lines));
    assert_eq!(
        sourced(&rows)[2..],
        [recorded(THIRD, MODEL_NAME), unexplained(SECOND)]
    );
}

#[test]
fn a_fork_uses_only_the_last_of_several_copied_totals_as_its_baseline() {
    let inherited = FIRST.plus(SECOND);
    let lines = [
        meta(0, "0.170.0", THREAD, Some(PARENT)),
        meta(0, "0.170.0", PARENT, None),
        token_count(0, FIRST, FIRST),
        token_count(0, inherited, SECOND),
        turn_started(1, TURN),
        turn_context(1, MODEL_NAME, "high"),
        token_count(2, inherited.plus(THIRD), THIRD),
    ];
    let rows = normalize(&records(THREAD, &lines));
    assert_eq!(counted(&rows), [(THIRD, Some(turn_id(&native(TURN))), 2)]);
}

#[test]
fn a_fork_without_usage_records_counts_on_from_its_parents_total() {
    // Its parent had used 100 tokens, which the parent's rollout counts.
    let parent = Counts::new(90, 0, 10, 0);
    let first_line = meta(0, "0.170.0", THREAD, Some(PARENT));
    let copies = vec![
        first_line.clone(),
        meta(0, "0.170.0", PARENT, None),
        token_count(0, parent, parent),
    ];
    // A thread that numbers its lines is forked by naming where, without a copy.
    let mut numbered: Value = serde_json::from_str(&first_line).expect("JSON");
    numbered["payload"]["history_base"] = json!({"thread_id": PARENT, "end_ordinal_exclusive": 20});
    for mut lines in [copies, vec![numbered.to_string()]] {
        let copied_count = lines.len() - 1;
        lines.extend([
            event(
                1,
                &json!({"type": "thread_settings_applied", "thread_id": THREAD,
                    "thread_settings": {"model": MODEL_NAME}}),
            ),
            turn_started(1, TURN),
            turn_context(1, MODEL_NAME, "high"),
        ]);
        lines.extend([
            // The fork writes its parent's total again before its own first response.
            token_count(2, parent, parent),
            token_count(5, parent.plus(FIRST), FIRST),
            token_count(9, parent.plus(FIRST).plus(SECOND), SECOND),
        ]);
        let records = records(THREAD, &lines);
        assert_nothing_is_lost(&records);
        let counts: Vec<Counts> = calls(&normalize(&records))
            .into_iter()
            .map(Counts::of)
            .collect();
        assert_eq!(counts, [FIRST, SECOND], "copied lines: {copied_count}");
    }
}

#[test]
fn a_count_no_model_can_have_leaves_only_its_response_uncounted() {
    let record = |response: &str, input: &Value| {
        let mut usage = FIRST.usage();
        usage["input_tokens"] = input.clone();
        line_at(
            5,
            "token_usage_record",
            &json!({"thread_id": THREAD, "turn_id": TURN, "response_id": response,
                "usage": usage}),
        )
    };
    for damaged in [json!(-9_000), json!(9_000.5), json!(90_000_000_000_u64)] {
        let lines = vec![
            record("resp-1", &json!(9_000.0)),
            record("resp-2", &damaged),
        ];
        let rows = normalize(&without_records("0.170.0", lines));
        let counts: Vec<Counts> = calls(&rows).into_iter().map(Counts::of).collect();
        assert_eq!(counts, [FIRST], "{damaged}");
        assert_eq!(
            uncounted(&rows),
            [UncountedReason::ImplausibleTokens],
            "{damaged}"
        );
    }
}

/// Each record of `rows` that isn't counted, by its reason.
fn uncounted(rows: &[CoreRow]) -> Vec<UncountedReason> {
    rows.iter()
        .filter_map(|row| match row {
            CoreRow::UncountedRecord(row) => Some(row.reason),
            _ => None,
        })
        .collect()
}

#[test]
fn restoring_a_total_on_rollback_does_not_charge_the_retained_turns_again() {
    let retained = FIRST.plus(SECOND);
    let full = retained.plus(THIRD);
    for restore in [true, false] {
        let mut lines = vec![
            token_count(3, FIRST, FIRST),
            token_count(4, retained, SECOND),
            token_count(5, full, THIRD),
            event(6, &json!({"type":"thread_rolled_back", "num_turns":1})),
        ];
        let prior = if restore {
            lines.push(token_count(7, retained, SECOND));
            retained
        } else {
            full
        };
        lines.push(item(
            8,
            &json!({"type":"message","role":"assistant","content":[]}),
        ));
        lines.push(token_count(9, prior.plus(FOURTH), FOURTH));
        let mapped = normalize(&without_records("0.170.0", lines));
        let counts: Vec<_> = calls(&mapped).into_iter().map(Counts::of).collect();
        assert_eq!(counts, [FIRST, SECOND, THIRD, FOURTH]);
    }
}

#[test]
fn a_total_missing_a_required_bucket_does_not_advance_the_next_reading() {
    let mut cut = FIRST.plus(SECOND).usage();
    cut.as_object_mut().expect("counts").remove("output_tokens");
    let lines = [
        meta(0, "0.170.0", THREAD, None),
        turn_started(1, TURN),
        turn_context(1, MODEL_NAME, "high"),
        output(),
        token_count(5, FIRST, FIRST),
        usage_line(9, &cut, &SECOND.usage()),
        token_count(12, FIRST.plus(SECOND).plus(THIRD), THIRD),
    ];
    let mapped = normalize(&records(THREAD, &lines));
    assert_eq!(
        sourced(&mapped),
        [
            (FIRST, None, Some(MODEL_NAME), true),
            (THIRD, None, Some(MODEL_NAME), true),
            (SECOND, Some("worked_out"), Some(MODEL_NAME), true),
        ]
    );
}

#[test]
fn an_inconsistent_total_cannot_charge_the_session_again_after_a_drop() {
    let mut bad = FIRST.plus(SECOND).usage();
    bad["input_tokens"] = json!(500_000);
    let lines = vec![
        token_count(5, FIRST, FIRST),
        usage_line(9, &bad, &SECOND.usage()),
        token_count(12, FIRST.plus(SECOND).plus(THIRD), THIRD),
    ];
    let mapped = normalize(&without_records("0.170.0", lines));
    let counts: Vec<_> = calls(&mapped).into_iter().map(Counts::of).collect();
    assert_eq!(Counts::sum(&counts), FIRST.plus(SECOND).plus(THIRD));
    assert_eq!(uncounted(&mapped), [UncountedReason::ImplausibleTokens]);
}

#[test]
fn tool_results_before_a_resumed_threads_first_total_are_not_new_output() {
    let lines = [
        meta(0, "0.170.0", THREAD, None),
        turn_started(1, TURN),
        turn_context(1, MODEL_NAME, "high"),
        item(
            2,
            &json!({"type": "function_call_output", "call_id": "call-1", "output": "ok"}),
        ),
        token_count(3, FIRST, FIRST),
        output(),
        token_count(5, FIRST.plus(SECOND), SECOND),
    ];
    assert_eq!(
        sourced(&normalize(&records(THREAD, &lines))),
        [(SECOND, None, Some(MODEL_NAME), true)]
    );
}

fn first_record() -> String {
    record_of(THREAD, "resp-1")
}

fn record_of(thread: &str, response: &str) -> String {
    line_at(
        6,
        "token_usage_record",
        &json!({
            "thread_id": thread, "turn_id": TURN, "response_id": response,
            "usage": FIRST.usage(), "thread_token_usage": FIRST.usage()
        }),
    )
}

#[test]
fn a_late_header_does_not_restart_counting_from_totals() {
    let record = first_record();
    let lines = [
        record.clone(),
        meta(0, "0.180.0", THREAD, None),
        output(),
        token_count(5, FIRST, FIRST),
        record,
    ];
    let mapped = normalize(&records(THREAD, &lines));
    assert_eq!(calls(&mapped).len(), 1);
    assert_eq!(
        calls(&mapped)[0].header.event_id,
        call_id(&native("resp-1")).into()
    );
}

#[test]
fn a_reordered_total_cannot_drop_a_recorded_cache_write() {
    let mut usage = FIRST.usage();
    usage["cache_write_input_tokens"] = json!(200);
    let record = line_at(
        6,
        "token_usage_record",
        &json!({
            "thread_id": THREAD, "turn_id": TURN, "response_id": "resp-1",
            "usage": usage, "thread_token_usage": usage
        }),
    );
    // The last response lost the cache field, but the total and the record agree.
    let total = usage_line(5, &usage, &FIRST.usage());
    let mapped = normalize(&without_records("0.180.0", vec![total, record]));
    let calls = calls(&mapped);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].tokens.cache_write_5m, Some(200));
}

#[test]
fn a_reordered_total_cannot_split_off_recorded_reasoning() {
    // The last response lost the reasoning field, but the total and the record agree.
    let mut last = FIRST.usage();
    last.as_object_mut()
        .expect("counts")
        .remove("reasoning_output_tokens");
    let total = usage_line(5, &FIRST.usage(), &last);
    let mapped = normalize(&without_records("0.180.0", vec![total, first_record()]));
    let [call] = calls(&mapped)[..] else {
        panic!("one call")
    };
    assert_eq!(Counts::of(call), FIRST);
}

#[test]
fn a_copied_record_after_a_forks_own_settings_counts_once() {
    let original = [
        meta(0, "0.180.0", PARENT, None),
        output(),
        token_count(5, FIRST, FIRST),
        record_of(PARENT, "resp-1"),
    ];
    // The fork's own settings were written again ahead of its copied lines.
    let settings = json!({"type": "thread_settings_applied", "thread_id": THREAD,
        "thread_settings": {"model": MODEL_NAME}});
    let fork = [
        meta(0, "0.180.0", THREAD, Some(PARENT)),
        event(0, &settings),
        meta(0, "0.180.0", PARENT, None),
        record_of(PARENT, "resp-1"),
        event(0, &settings),
        record_of(THREAD, "resp-2"),
    ];
    let mut records = records(PARENT, &original);
    records.extend(self::records(THREAD, &fork));
    let mapped = normalize(&records);
    let sessions: Vec<_> = calls(&mapped)
        .iter()
        .map(|call| call.step.session_id)
        .collect();
    assert_eq!(sessions, [PARENT, THREAD].map(|id| session_id(&native(id))));
}

#[test]
fn a_copied_record_in_a_fork_that_lost_every_header_counts_once() {
    let original = [
        meta(0, "0.180.0", PARENT, None),
        output(),
        token_count(5, FIRST, FIRST),
        record_of(PARENT, "resp-1"),
    ];
    // Only the file's name still says whose rollout this is.
    let fork = [record_of(PARENT, "resp-1"), record_of(THREAD, "resp-2")];
    let mut records = records(PARENT, &original);
    records.extend(self::records(THREAD, &fork));
    let mapped = normalize(&records);
    let sessions: Vec<_> = calls(&mapped)
        .iter()
        .map(|call| call.step.session_id)
        .collect();
    assert_eq!(sessions, [PARENT, THREAD].map(|id| session_id(&native(id))));
    // A header that names the records' thread says more than the name of the file.
    let renamed = self::records(THREAD, &original);
    assert_eq!(calls(&normalize(&renamed)).len(), 1);
}

#[test]
fn a_record_counts_when_the_total_ahead_of_it_is_unreadable() {
    let total = token_count(5, FIRST, FIRST);
    let damaged = [
        // A piece lost between two totals leaves one line with both lines' limits.
        total.replacen(
            r#""rate_limits":"#,
            r#""rate_limits":null,"rate_limits":"#,
            1,
        ),
        total.replacen("2000-01-01T", "2000-01-x1T", 1),
    ];
    for line in damaged {
        assert_ne!(line, total);
        let lines = [
            meta(0, "0.180.0", THREAD, None),
            output(),
            line,
            first_record(),
        ];
        let mapped = normalize(&records(THREAD, &lines));
        let [call] = calls(&mapped)[..] else {
            panic!("one call")
        };
        assert_eq!(Counts::of(call), FIRST);
        assert_eq!(call.header.event_id, call_id(&native("resp-1")).into());
    }
}

#[test]
fn a_record_its_fork_copied_under_a_stepped_clock_counts_once() {
    // The original's total moved ahead of its record, so the total keys the call.
    let original = [
        meta(0, "0.180.0", THREAD, None),
        output(),
        token_count(5, FIRST, FIRST),
        first_record(),
    ];
    // The clock stepped back before the fork, whose id sorts before the copied turn's.
    let fork = [
        meta(0, "0.180.0", PARENT, Some(THREAD)),
        turn_started(0, TURN),
        first_record(),
    ];
    let mut records = records(THREAD, &original);
    records.extend(self::records(PARENT, &fork));
    let mapped = normalize(&records);
    let [call] = calls(&mapped)[..] else {
        panic!("one call")
    };
    assert_eq!(call.step.session_id, session_id(&native(THREAD)));
    assert_eq!(Counts::of(call), FIRST);
}

#[test]
fn a_record_after_its_total_counts_the_response_once() {
    let record = first_record();
    let lines = vec![token_count(5, FIRST, FIRST), record.clone(), record];
    let mut records = without_records("0.170.0", lines);
    let partial = without_records("0.170.0", vec![token_count(5, FIRST, FIRST)]);
    let request = call_id(&native("resp-1"));
    assert!(records.iter().flat_map(|raw| (crate::calls::STREAMS[0].read)(raw).expect("a record"))
        .any(|line| matches!(line.holds, scry_count::Held::Model(call) if call.id.event() == request.into())));
    for _ in 0..2 {
        let mapped = normalize(&records);
        assert_eq!(sourced(&mapped), [(FIRST, None, Some(MODEL_NAME), true)]);
        assert_eq!(calls(&mapped)[0].request_id.as_str(), "resp-1");
        let reread = normalize(&[partial.clone(), records.clone()].concat());
        assert_eq!(sourced(&reread), sourced(&mapped));
        records.reverse();
    }
}

#[test]
fn a_record_names_the_last_of_the_responses_its_total_holds() {
    let both = FIRST.plus(SECOND);
    let record = line_at(
        6,
        "token_usage_record",
        &json!({
            "thread_id": THREAD, "turn_id": TURN, "response_id": "resp-2",
            "usage": SECOND.usage(), "thread_token_usage": both.usage()
        }),
    );
    let mapped = normalize(&without_records(
        "0.170.0",
        vec![token_count(5, both, SECOND), record],
    ));
    assert_eq!(
        sourced(&mapped),
        [
            (SECOND, None, Some(MODEL_NAME), true),
            (FIRST, Some("worked_out"), Some(MODEL_NAME), true),
        ]
    );
    assert_eq!(calls(&mapped)[0].request_id.as_str(), "resp-2");
}

#[test]
fn a_damaged_last_response_cannot_take_the_next_records_usage() {
    let mut bad = SECOND.usage();
    bad["input_tokens"] = json!(-1);
    let record = first_record();
    let broken = usage_line(5, &FIRST.usage(), &bad);
    let mapped = normalize(&without_records("0.170.0", vec![broken.clone(), record]));
    let [call] = calls(&mapped)[..] else {
        panic!("one reply")
    };
    assert_eq!(call.request_id.as_str(), "resp-1");
    assert_eq!(uncounted(&mapped), [UncountedReason::ImplausibleTokens]);

    let next = token_count(7, FIRST.plus(SECOND), SECOND);
    let mapped = normalize(&without_records("0.170.0", vec![broken, next]));
    assert_eq!(
        sourced(&mapped),
        [
            (SECOND, None, Some(MODEL_NAME), true),
            (FIRST, Some("worked_out"), Some(MODEL_NAME), true),
        ]
    );
}

#[test]
fn a_damaged_total_is_named_and_the_next_one_makes_up_for_it() {
    let counted = |counts| (counts, None, Some(MODEL_NAME), true);
    for damaged in [json!(-1), json!(18_400.5), json!(90_000_000_000_u64)] {
        let mut total = FIRST.plus(SECOND).usage();
        total["input_tokens"] = damaged.clone();
        let lines = vec![
            token_count(5, FIRST, FIRST),
            usage_line(9, &total, &SECOND.usage()),
            token_count(12, FIRST.plus(SECOND).plus(THIRD), THIRD),
        ];
        let rows = normalize(&without_records("0.170.0", lines));
        assert_eq!(
            sourced(&rows),
            [
                counted(FIRST),
                counted(THIRD),
                (SECOND, Some("worked_out"), Some(MODEL_NAME), true),
            ],
            "{damaged}"
        );
        assert_eq!(
            uncounted(&rows),
            [UncountedReason::ImplausibleTokens],
            "{damaged}"
        );
    }
}

#[test]
fn a_response_its_total_leaves_out_for_its_count_is_named() {
    let mut last = SECOND.usage();
    last["output_tokens"] = json!(-5);
    let lines = vec![
        token_count(5, FIRST, FIRST),
        usage_line(9, &FIRST.usage(), &last),
    ];
    let rows = normalize(&without_records("0.170.0", lines));
    assert_eq!(sourced(&rows), [(FIRST, None, Some(MODEL_NAME), true)]);
    assert_eq!(uncounted(&rows), [UncountedReason::ImplausibleTokens]);
}

#[test]
fn an_earlier_total_written_again_is_no_restart() {
    let counted = |counts| (counts, None, Some(MODEL_NAME), true);
    let first = token_count(5, FIRST, FIRST);
    let lines = vec![
        first.clone(),
        token_count(9, FIRST.plus(SECOND), SECOND),
        first,
        token_count(12, FIRST.plus(SECOND).plus(THIRD), THIRD),
    ];
    let rows = normalize(&without_records("0.170.0", lines));
    assert_eq!(
        sourced(&rows),
        [counted(FIRST), counted(SECOND), counted(THIRD)]
    );
}

#[test]
fn a_rest_no_call_can_have_is_left_out_beside_the_response_its_line_records() {
    // A fork's total goes on from its parent's, then falls to one that no call can have brought there.
    let (parent, fallen) = (
        Counts::new(90_000_000, 0, 10, 0),
        Counts::new(50_000_000, 0, 200, 64),
    );
    let lines = [
        meta(0, "0.170.0", THREAD, Some(PARENT)),
        meta(0, "0.170.0", PARENT, None),
        token_count(0, parent, parent),
        event(
            1,
            &json!({"type": "thread_settings_applied", "thread_id": THREAD,
                "thread_settings": {"model": MODEL_NAME}}),
        ),
        turn_started(1, TURN),
        turn_context(1, MODEL_NAME, "high"),
        token_count(5, fallen, FIRST),
    ];
    let rows = normalize(&records(THREAD, &lines));
    assert_eq!(sourced(&rows), [(FIRST, None, Some(MODEL_NAME), true)]);
    assert_eq!(uncounted(&rows), [UncountedReason::ImplausibleTokens]);
}

#[test]
fn counts_written_with_a_fraction_of_zero_count() {
    // As a writer that keeps every number as a double writes them.
    let decimals = |counts: Counts| {
        let mut usage = counts.usage();
        for count in usage.as_object_mut().expect("an object").values_mut() {
            *count = format!("{count}.0").parse().expect("JSON");
        }
        usage
    };
    for version in ["0.130.0", "0.170.0"] {
        let lines = vec![
            usage_line(5, &decimals(FIRST), &decimals(FIRST)),
            usage_line(9, &decimals(FIRST.plus(SECOND)), &decimals(SECOND)),
        ];
        let rows = normalize(&without_records(version, lines));
        let counts: Vec<Counts> = calls(&rows).into_iter().map(Counts::of).collect();
        assert_eq!(counts, [FIRST, SECOND], "{version}");
    }
}

#[test]
fn a_reviewers_counts_are_its_own_threads() {
    let total = FIRST.plus(SECOND);
    // 0.72.0 runs the review in a thread of its own and copies its counts here; 0.46.0 runs it
    // here, and 0.78.0 copies none.
    for (version, are_the_reviewers) in [("0.46.0", false), ("0.72.0", true)] {
        let lines = [
            meta(0, version, THREAD, None),
            turn_context(1, "gpt-test-codex", "high"),
            token_count(5, FIRST, FIRST),
            event(
                6,
                &json!({"type": "entered_review_mode", "prompt": "Review it.",
                    "user_facing_hint": "changes"}),
            ),
            token_count(9, SECOND, SECOND),
            event(
                10,
                &json!({"type": "exited_review_mode", "review_output": null}),
            ),
            token_count(12, total, SECOND),
            // A review Codex quit in the middle of ends with the next turn.
            event(
                13,
                &json!({"type": "entered_review_mode", "prompt": "Review it.",
                    "user_facing_hint": "changes"}),
            ),
            turn_context(20, "gpt-test-codex", "high"),
            token_count(24, total.plus(THIRD), THIRD),
        ];
        let records = records(THREAD, &lines);
        assert_nothing_is_lost(&records);
        let ends: Vec<i64> = counted(&normalize(&records))
            .into_iter()
            .map(|(_, _, end)| end)
            .collect();
        let expected: &[i64] = if are_the_reviewers {
            &[5, 12, 24]
        } else {
            &[5, 9, 12, 24]
        };
        assert_eq!(ends, expected, "{version}");
    }
}

#[test]
fn two_reviews_messages_stay_apart_though_codex_gives_both_the_same_ids() {
    // 0.142.0: core/src/tasks/review.rs:220-221.
    let review = |seconds, text: &str| {
        item(
            seconds,
            &json!({"type": "message", "id": "review_rollout_assistant", "role": "assistant",
                "content": [{"type": "output_text", "text": text}]}),
        )
    };
    let lines = [
        meta(0, "0.142.0", THREAD, None),
        item(
            1,
            &json!({"type": "message", "id": "msg_1", "role": "user",
                "content": [{"type": "input_text", "text": "Hi."}]}),
        ),
        review(2, "No findings."),
        review(3, "One finding."),
    ];
    let rows = normalize(&records(THREAD, &lines));
    assert_eq!(texts(&rows), ["Hi.", "No findings.", "One finding."]);
    let ids: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::Message(message) => Some(message.native_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(ids[0], "msg_1");
}

#[test]
fn what_only_older_versions_kept_is_skipped() {
    let lines = [
        meta(0, "0.120.0", THREAD, None),
        item(
            1,
            &json!({"type": "ghost_snapshot", "ghost_commit": {"id": "0a1b", "parent": null}}),
        ),
        item(
            1,
            &json!({"type": "compaction_summary", "encrypted_content": "c2VhbGVk"}),
        ),
        event(
            1,
            &json!({"type": "undo_completed", "success": true, "message": null}),
        ),
        event(
            1,
            &json!({"type": "thread_name_updated", "thread_id": THREAD, "thread_name": "Demo"}),
        ),
        event(
            1,
            &json!({"type": "item_completed", "thread_id": THREAD, "turn_id": TURN,
                "item": {"type": "Sleep", "id": "sleep_1", "duration_ms": 10}}),
        ),
        event(
            1,
            &json!({"type": "exec_command_end", "call_id": "call_1", "exit_code": 0}),
        ),
        event(1, &json!({"type": "error", "message": "Out of credits."})),
        event(
            1,
            &json!({"type": "collab_agent_spawn_end", "call_id": "call_2"}),
        ),
    ];
    let records = records(THREAD, &lines);
    assert_nothing_is_lost(&records);
    assert_eq!(normalize(&records).len(), 1, "the session alone");
}

#[test]
fn a_rollout_whose_lines_carry_no_time_is_skipped_whole() {
    // 0.31.0 writes each item bare, and marks its state.
    let lines = [
        json!({"id": THREAD, "timestamp": "2000-01-01T00:00:00.000Z", "instructions": null}),
        json!({"record_type": "state"}),
        json!({"type": "message", "role": "user",
            "content": [{"type": "input_text", "text": "Hi."}]}),
        json!({"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": null}),
        json!({"type": "local_shell_call", "call_id": "call_1", "status": "completed",
            "action": {"type": "exec", "command": ["ls"]}}),
        json!({"type": "function_call", "name": "shell", "call_id": "call_2", "arguments": "{}"}),
        json!({"type": "function_call_output", "call_id": "call_2", "output": "lib.rs"}),
        json!({"type": "custom_tool_call", "name": "apply_patch", "call_id": "call_3",
            "input": "*** Begin Patch"}),
        json!({"type": "custom_tool_call_output", "call_id": "call_3", "output": "Done."}),
    ]
    .map(|line| line.to_string());
    let records = records(THREAD, &lines);
    assert_nothing_is_lost(&records);
    assert_eq!(normalize(&records), []);
}
