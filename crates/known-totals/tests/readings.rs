//! Give both file formats the same increases and verify their placement independently.

use scry_known_totals::{CountedFiles, Harness, History, HistoryFile, Source, Tokens, Trouble};
use serde_json::{Value, json};

const TODAY: &str = "2026-07-01T23:59:00Z";
const TOMORROW: &str = "2026-07-02T00:00:00Z";

fn file(path: &str, lines: &[Value]) -> HistoryFile {
    let lines = lines.iter().map(Value::to_string);
    HistoryFile {
        path: path.into(),
        bytes: lines.collect::<Vec<_>>().join("\n").into_bytes(),
    }
}

fn count(harness: Harness, lines: &[Value]) -> CountedFiles {
    CountedFiles::of(harness, [file("example.jsonl", lines)])
}

fn context(harness: Harness, model: &str, at: &str) -> Value {
    match harness {
        Harness::ClaudeCode => json!({"type":"user","sessionId":"s","timestamp":at}),
        Harness::Codex => json!({"type":"turn_context","timestamp":at,"payload":{"model":model}}),
    }
}

fn reading(harness: Harness, total: u64) -> Value {
    match harness {
        Harness::ClaudeCode => {
            json!({"type":"cost-state","sessionId":"s","startTime":1,"modelUsage":{"m":{"inputTokens":total}}})
        }
        Harness::Codex => json!({"type":"event_msg","payload":{"type":"token_count","info":{
            "last_token_usage":{"input_tokens":10,"total_tokens":10},
            "total_token_usage":{"input_tokens":total,"total_tokens":total}
        }}}),
    }
}

fn request(harness: Harness, input: u64) -> Value {
    match harness {
        Harness::ClaudeCode => {
            json!({"type":"assistant","requestId":"r","sessionId":"s","message":{
                "model":"m","stop_reason":"end_turn","usage":{"input_tokens":input}
            }})
        }
        Harness::Codex => {
            json!({"type":"token_usage_record","payload":{"response_id":"r","thread_id":"s",
                "usage":{"input_tokens":input},"thread_token_usage":{"total_tokens":input}
            }})
        }
    }
}

fn start(harness: Harness) -> Vec<Value> {
    let mut lines = vec![context(harness, "m", TODAY)];
    if harness == Harness::Codex {
        lines.insert(0, json!({"type":"session_meta","payload":{"id":"s"}}));
        lines.push(json!({"type":"response_item","payload":{"type":"message","role":"assistant"}}));
    }
    lines
}

#[test]
fn only_the_final_reading_covering_one_session_can_be_compared() {
    let h = Harness::ClaudeCode;
    let mut lines = start(h);
    lines.extend([request(h, 10), reading(h, 10), reading(h, 30)]);
    let counted = count(h, &lines);
    let total = &counted.claude["s"];
    assert_eq!(
        (total.line, total.start_ms, total.tokens.input_uncached),
        (4, 1, 30)
    );
    let mut reset = reading(h, 30);
    reset["startTime"] = json!(2);
    let mut later = request(h, 20);
    later["requestId"] = json!("later");
    for extra in [
        reset,
        reading(h, 5),
        reading(h, u64::MAX),
        later,
        json!({"type":"user","sessionId":"s","agentId":"child"}),
        json!({"type":"assistant","sessionId":"s","requestSessionId":"parent"}),
    ] {
        lines.push(extra);
        assert!(count(h, &lines).claude.is_empty());
        lines.pop();
    }
    let mut later_start = reading(h, 30);
    later_start["startTime"] = json!(4_000_000_000_000_i64);
    let replies = [context(h, "m", TODAY), request(h, 10)];
    assert!(
        count(h, &[&replies[..], &[later_start]].concat())
            .claude
            .is_empty()
    );
    // A reply or a reading in a second file of the session.
    let mut elsewhere = request(h, 10);
    elsewhere["requestId"] = json!("elsewhere");
    for second in [
        [context(h, "m", TODAY), elsewhere],
        [reading(h, 30), reading(h, 30)],
    ] {
        let files = [(&lines[..], "a.jsonl"), (&second, "b.jsonl")];
        for files in [files, [files[1], files[0]]] {
            let files = files.map(|(lines, path)| file(path, lines));
            assert!(CountedFiles::of(h, files).claude.is_empty());
        }
    }
}

#[test]
fn a_deleted_sessions_files_count_nothing() {
    for h in Harness::ALL {
        let mut lines = start(h);
        lines.push(request(h, 10));
        let path = "rollout-2026-01-02T00-00-00-s.jsonl";
        for (name, calls) in [("s", 0), ("other", 1)] {
            let counted = CountedFiles::excluding(h, [file(path, &lines)], &|id| id == name);
            assert_eq!(counted.calls.len(), calls);
        }
    }
}

#[test]
fn an_unmarked_fork_carries_a_counter_over_the_originals_replies() {
    let h = Harness::ClaudeCode;
    let mut lines = start(h);
    lines.extend([request(h, 10), reading(h, 10)]);
    for mut copy in [context(h, "m", TODAY), request(h, 10), reading(h, 20)] {
        copy["sessionId"] = json!("z");
        lines.push(copy);
    }
    let counted = count(h, &lines);
    assert_eq!(counted.calls.len(), 1);
    assert_eq!(counted.claude.len(), 1);
    assert_eq!(counted.claude["s"].tokens.input_uncached, 10);
}

#[test]
fn recorded_and_inferred_tokens_share_the_previous_lines_time() {
    for harness in Harness::ALL {
        let mut lines = start(harness);
        lines.extend([
            request(harness, 10),
            reading(harness, 30),
            reading(harness, 30),
        ]);
        let counted = count(harness, &lines);
        assert_eq!(counted.calls.len(), 1);
        assert_eq!(counted.calls[0].at, Some(TODAY.parse().unwrap()));
        assert_eq!(counted.calls[0].tokens.input_uncached, 10);
        assert_eq!(counted.unlisted.len(), 1);
        assert_eq!(counted.unlisted[0].tokens.input_uncached, 20);
        assert_eq!(
            counted.unlisted[0].source,
            Source::Inferred {
                model: "m".into(),
                at: TODAY.parse().unwrap()
            }
        );

        // A late response replaces the full estimate, without another reading.
        let mut late = start(harness);
        late.extend([reading(harness, 30), request(harness, 30)]);
        let counted = count(harness, &late);
        assert_eq!(counted.calls.len(), 1);
        assert_eq!(counted.unlisted, []);
    }
}

#[test]
fn a_reset_or_midnight_leaves_no_day_for_the_increase() {
    for harness in Harness::ALL {
        for (at, total, gap) in [(TODAY, 40, 40), (TOMORROW, 140, 40)] {
            let mut lines = start(harness);
            lines.extend([
                request(harness, 100),
                reading(harness, 100),
                context(harness, "m", at),
                reading(harness, total),
            ]);
            let counted = count(harness, &lines);
            assert_eq!(counted.unlisted.len(), 1);
            assert_eq!(counted.unlisted[0].tokens.input_uncached, gap);
            assert_eq!(counted.unlisted[0].source, Source::Unexplained);
        }
    }
}

#[test]
fn a_model_switch_back_does_not_restore_the_missing_requests_model() {
    let harness = Harness::Codex;
    let mut lines = start(harness);
    lines.extend([
        reading(harness, 10),
        context(harness, "other", TODAY),
        context(harness, "m", TODAY),
        reading(harness, 50),
    ]);
    let counted = count(harness, &lines);
    assert_eq!(counted.calls.len(), 2);
    assert_eq!(counted.unlisted[0].source, Source::Unexplained);
    assert_eq!(counted.unlisted[0].tokens.input_uncached, 30);
}

#[test]
fn a_fork_or_resume_starts_at_one_hundred() {
    for harness in Harness::ALL {
        for fork in [true, false] {
            let header = match (harness, fork) {
                (Harness::Codex, true) => {
                    json!({"type":"session_meta","payload":{"id":"s","forked_from_id":"parent"}})
                }
                (Harness::Codex, false) => json!({"type":"session_meta","payload":{"id":"s"}}),
                (Harness::ClaudeCode, true) => {
                    json!({"type":"user","sessionId":"s","forkedFrom":{"sessionId":"parent"}})
                }
                (Harness::ClaudeCode, false) => {
                    json!({"type":"system","sessionId":"s","subtype":"resume"})
                }
            };
            let lines = [
                header,
                context(harness, "m", TODAY),
                reading(harness, 100),
                request(harness, 10),
                reading(harness, 120),
            ];
            let counted = count(harness, &lines);
            assert_eq!(counted.calls.len(), 1);
            assert_eq!(counted.unlisted.len(), 1);
            assert_eq!(counted.unlisted[0].tokens.input_uncached, 10);
        }
    }
}

#[test]
fn a_compaction_and_a_web_search_agree_with_claudes_running_count() {
    let harness = Harness::ClaudeCode;
    // Only the visible reply has a request line. Both helpers contribute to cost-state.
    let reply = 120;
    let compaction = 2_100;
    let search = 453;
    let maker = reply + compaction + search;
    let mut lines = start(harness);
    lines.extend([
        request(harness,reply),
        json!({"type":"system","sessionId":"s","subtype":"compact_boundary"}),
        reading(harness,reply+compaction),
        json!({"type":"user","sessionId":"s","message":{"content":[{"type":"web_search_tool_result","tool_use_id":"search"}]}}),
        json!({"type":"cost-state","sessionId":"s","startTime":1,"modelUsage":{"m":{"inputTokens":maker,"webSearchRequests":1}}}),
    ]);
    let counted = count(harness, &lines);
    let listed: Tokens = counted.calls.iter().map(|call| call.tokens).sum();
    let helpers: Vec<_> = counted
        .unlisted
        .iter()
        .map(|amount| amount.tokens.input_uncached)
        .collect();
    assert_eq!(helpers, [compaction, search]);
    let total = listed.input_uncached + helpers.iter().sum::<u64>();
    assert!(total.abs_diff(maker) * 1_000 <= maker);
}

#[test]
fn copied_rollout_totals_add_no_unlisted_usage() {
    for trouble in [Trouble::Fork, Trouble::ForkedSubagent] {
        for seed in 0..4 {
            let history = History::invent(Harness::Codex, &[trouble], seed);
            let counted = CountedFiles::of(Harness::Codex, history.files);
            assert_eq!(counted.unlisted, [], "{trouble:?} seed {seed}");
        }
    }
}

#[test]
fn the_last_line_of_a_reply_in_a_file_counts() {
    for harness in Harness::ALL {
        let mut lines = start(harness);
        lines.extend([30, 50, 20].map(|input| request(harness, input)));
        let counted = count(harness, &lines);
        assert_eq!(counted.calls.len(), 1, "{harness:?}");
        assert_eq!(counted.calls[0].tokens.input_uncached, 20, "{harness:?}");
    }
}

#[test]
fn two_messages_can_share_a_gateway_request_id() {
    let harness = Harness::ClaudeCode;
    let mut lines = start(harness);
    for (id, input) in [("first", 30), ("first", 20), ("second", 10)] {
        let mut reply = request(harness, input);
        reply["message"]["id"] = json!(id);
        lines.push(reply);
    }
    let counted = count(harness, &lines);
    assert_eq!(counted.calls.len(), 2);
    assert_eq!(counted.calls[0].tokens.input_uncached, 20);
    assert_eq!(counted.calls[1].tokens.input_uncached, 10);
}

#[test]
fn a_total_marked_with_the_long_context_covers_its_models_replies() {
    let harness = Harness::ClaudeCode;
    let mut lines = start(harness);
    lines.push(request(harness, 10));
    lines.push(json!({"type":"cost-state","sessionId":"s","startTime":1,
        "modelUsage":{"m[1m]":{"inputTokens":17}}}));
    let counted = count(harness, &lines);
    assert_eq!(counted.unlisted.len(), 1);
    assert_eq!(counted.unlisted[0].tokens.input_uncached, 7);
}

#[test]
fn a_reply_offsets_only_one_of_two_context_sizes() {
    let harness = Harness::ClaudeCode;
    let mut lines = start(harness);
    lines.push(request(harness, 10));
    lines.push(json!({"type":"cost-state","sessionId":"s","startTime":1,
        "modelUsage":{"m":{"inputTokens":10},"m[1m]":{"inputTokens":7}}}));
    let counted = count(harness, &lines);
    assert_eq!(counted.claude["s"].tokens.input_uncached, 17);
    assert_eq!(counted.unlisted.len(), 1);
    assert_eq!(counted.unlisted[0].tokens.input_uncached, 7);
}

#[test]
fn a_reset_can_reach_the_previous_total_again() {
    for harness in Harness::ALL {
        let mut lines = start(harness);
        lines.extend([
            request(harness, 100),
            reading(harness, 100),
            reading(harness, 40),
            reading(harness, 100),
        ]);
        let counted = count(harness, &lines);
        let gaps: Vec<_> = counted
            .unlisted
            .iter()
            .map(|gap| gap.tokens.input_uncached)
            .collect();
        assert_eq!(gaps, [40, 60], "{harness:?}");
    }
}

#[test]
fn a_repeated_baseline_is_not_a_new_call_after_output() {
    let harness = Harness::Codex;
    let mut lines = start(harness);
    lines.insert(2, reading(harness, 100));
    lines.push(reading(harness, 100));
    let counted = count(harness, &lines);
    assert_eq!(counted.calls, []);
    assert_eq!(counted.unlisted, []);
}

#[test]
fn a_long_thread_can_exceed_the_limit_for_one_request() {
    let harness = Harness::Codex;
    let mut lines = start(harness);
    lines.extend([reading(harness, 10_000_000), reading(harness, 10_000_050)]);
    let counted = count(harness, &lines);
    let total: Tokens = counted
        .calls
        .iter()
        .map(|call| call.tokens)
        .chain(counted.unlisted.iter().map(|gap| gap.tokens))
        .sum();
    assert_eq!(total.input_uncached, 10_000_050);
}
