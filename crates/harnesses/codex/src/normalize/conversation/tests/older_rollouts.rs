//! Rollouts as Codex wrote them before 0.153.0: a response's usage only in a `token_count`, items
//! without ids, and forks that copy their parent's lines. Every line has the shape its version's
//! `protocol/src/protocol.rs` and `protocol/src/models.rs` serialize.

use scry_schema::TurnId;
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

#[test]
fn a_newer_rollouts_counts_write_no_call() {
    // Every count is a copy of the record before it, so one with none is no call of the thread's.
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
