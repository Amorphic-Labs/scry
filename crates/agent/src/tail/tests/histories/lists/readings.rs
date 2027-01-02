use super::*;
use chrono::{FixedOffset, Utc};
use serde_json::{Value, json};

const BEFORE: &str = "2026-01-01T18:14:59Z";
const AFTER: &str = "2026-01-01T18:15:01Z";
const MODEL: &str = "claude-haiku-5-5";

fn reply(request: &str, input: u32) -> Value {
    json!({"type":"assistant", "sessionId":"a", "uuid":request, "requestId":request,
        "timestamp":BEFORE, "message":{"id":request, "model":MODEL, "stop_reason":"end_turn",
        "usage":{"input_tokens":input,"output_tokens":0},"content":[]}})
}

fn total(input: u32) -> Value {
    json!({"type":"cost-state", "sessionId":"a",
        "startTime":BEFORE.parse::<DateTime<Utc>>().expect("time").timestamp_millis(),
        "modelUsage":{(MODEL):{"inputTokens":input}}})
}

async fn import(name: HarnessName, lines: &[Value]) -> Import {
    let mut import = Import::new();
    let file = match name {
        HarnessName::ClaudeCode => "projects/project/a.jsonl",
        HarnessName::Codex => "sessions/2026/01/01/rollout-2026-01-01T18-14-59-a.jsonl",
    };
    for line in lines {
        import.write(name, Path::new(file), format!("{line}\n").as_bytes());
        import.read().await;
    }
    assert_eq!(import.records.len(), lines.len());
    let counted = table(&import.records);
    import.records.reverse();
    assert_eq!(table(&import.records), counted);
    import.forget_cursors();
    import.read().await;
    assert_eq!(table(&import.records), counted);
    import.records.truncate(lines.len());
    import.records.reverse();
    import
}

#[tokio::test]
async fn a_late_reply_consumes_the_balance_without_adding_a_request_for_it() {
    let name = HarnessName::ClaudeCode;
    let session = session_id(name, "a");
    let import = import(
        name,
        &[
            reply("one", 10),
            total(1010),
            reply("two", 1000),
            total(900),
        ],
    )
    .await;
    let before = table(&import.records[..2]);
    let calls = before.calls(session);
    assert_eq!(calls.len(), 2);
    let balance = calls
        .iter()
        .find(|c| c.cell.source == UsageSource::WorkedOut)
        .expect("a rise");
    assert_eq!(balance.sum.tokens, [1000, 0, 0, 0, 0, 0]);
    assert_eq!(balance.sum.calls, 0);
    assert_eq!(balance.at, BEFORE.parse::<DateTime<Utc>>().expect("time"));
    for end in 3..=4 {
        let counted = table(&import.records[..end]);
        let calls = counted.calls(session);
        assert_eq!(calls.len(), 2);
        assert!(calls.iter().all(|c| c.cell.source == UsageSource::Recorded));
        assert_eq!(calls.iter().map(|c| c.sum.tokens[0]).sum::<u64>(), 1010);
    }
}

#[tokio::test]
async fn a_resume_starts_at_the_first_total_even_after_a_timed_line() {
    let name = HarnessName::ClaudeCode;
    let history = import(
        name,
        &[
            json!({"type":"system","sessionId":"a","subtype":"resume"}),
            json!({"type":"user","sessionId":"a","timestamp":BEFORE}),
            total(100),
            reply("new", 10),
            total(120),
        ],
    )
    .await;
    let counted = table(&history.records);
    let calls = counted.calls(session_id(name, "a"));
    assert_eq!(calls.iter().map(|c| c.sum.tokens[0]).sum::<u64>(), 20);
}

#[tokio::test]
async fn a_reset_can_reach_the_same_total_again_after_a_listed_reply() {
    let name = HarnessName::ClaudeCode;
    let history = import(
        name,
        &[reply("one", 100), total(100), total(40), total(100)],
    )
    .await;
    let counted = table(&history.records);
    let calls = counted.calls(session_id(name, "a"));
    assert_eq!(calls.iter().map(|c| c.sum.tokens[0]).sum::<u64>(), 200);
}

#[tokio::test]
async fn a_fork_starts_at_its_first_reading_and_a_reset_has_no_day() {
    let mut copy = reply("copy", 100);
    copy["requestSessionId"] = json!("parent");
    let name = HarnessName::ClaudeCode;
    let history = import(name, &[copy, total(100), total(117), total(9)]).await;
    let counted = table(&history.records);
    let calls = counted.calls(session_id(name, "a"));
    let amount = |source| {
        calls
            .iter()
            .filter(|c| c.cell.source == source)
            .map(|c| c.sum.tokens[0])
            .sum::<u64>()
    };
    assert_eq!(amount(UsageSource::Recorded), 100);
    assert_eq!(amount(UsageSource::WorkedOut), 17);
    assert_eq!(amount(UsageSource::Unexplained), 9);
    assert!(
        calls
            .iter()
            .find(|c| c.cell.source == UsageSource::Unexplained)
            .expect("reset")
            .cell
            .day_in(&Utc)
            .is_none()
    );
}

fn codex_total(input: u32, last: u32) -> Value {
    let usage =
        |n| json!({"input_tokens":n,"total_tokens":n,"cached_input_tokens":0,"output_tokens":0});
    json!({"type":"event_msg","payload":{"type":"token_count","info":{
        "total_token_usage":usage(input), "last_token_usage":usage(last)}}})
}

#[tokio::test]
async fn a_restored_total_counts_only_the_rise_and_a_new_series_has_no_day() {
    let name = HarnessName::ClaudeCode;
    let mut restart = total(5);
    restart["startTime"] = json!(
        AFTER
            .parse::<DateTime<Utc>>()
            .expect("time")
            .timestamp_millis()
    );
    let history = import(
        name,
        &[
            total(100),
            json!({"type":"system","sessionId":"a","timestamp":AFTER}),
            total(117),
            restart,
        ],
    )
    .await;
    let counted = table(&history.records);
    let calls = counted.calls(session_id(name, "a"));
    assert_eq!(calls.len(), 2);
    let amounts: BTreeMap<_, _> = calls
        .iter()
        .map(|c| (c.cell.source, c.sum.tokens[0]))
        .collect();
    assert_eq!(
        amounts,
        BTreeMap::from([(UsageSource::WorkedOut, 17), (UsageSource::Unexplained, 5)])
    );
}

#[tokio::test]
async fn an_untimed_header_does_not_turn_a_restored_total_into_new_work() {
    let name = HarnessName::ClaudeCode;
    let history = import(
        name,
        &[
            json!({"type":"system","sessionId":"a"}),
            total(100),
            json!({"type":"system","sessionId":"a","timestamp":AFTER}),
            total(117),
        ],
    )
    .await;
    let counted = table(&history.records);
    let calls = counted.calls(session_id(name, "a"));
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].sum.tokens[0], 17);
}

#[tokio::test]
async fn only_the_recorded_reply_has_a_day_when_the_readings_straddle_local_midnight() {
    let kathmandu = FixedOffset::east_opt(20700).expect("Nepal");
    for (name, lines) in [
        (
            HarnessName::ClaudeCode,
            vec![
                reply("first", 10),
                total(10),
                json!({"type":"system","sessionId":"a","timestamp":AFTER}),
                total(17),
            ],
        ),
        (
            HarnessName::Codex,
            vec![
                json!({"type":"session_meta","timestamp":BEFORE,"payload":{"id":"a","cli_version":"0.170.0"}}),
                json!({"type":"turn_context","timestamp":BEFORE,"payload":{"model":"gpt-test"}}),
                json!({"type":"response_item","timestamp":BEFORE,"payload":{"type":"message","role":"assistant"}}),
                codex_total(10, 10),
                json!({"type":"response_item","timestamp":AFTER,"payload":{"type":"message","role":"assistant"}}),
                codex_total(20, 3),
            ],
        ),
    ] {
        let history = import(name, &lines).await;
        let counted = table(&history.records);
        let calls = counted.calls(session_id(name, "a"));
        let rise = calls
            .iter()
            .find(|c| c.cell.source == UsageSource::WorkedOut)
            .expect("the rise");
        assert_eq!(rise.sum.tokens[0], 7);
        assert_eq!(rise.sum.calls, 0, "{name:?}");
        assert_eq!(rise.at, AFTER.parse::<DateTime<Utc>>().expect("time"));
        assert!(rise.cell.day_in(&Utc).is_some());
        assert_eq!(rise.cell.day_in(&kathmandu), None);
        let daily = counted.sum_by(DateTime::UNIX_EPOCH..DateTime::<Utc>::MAX_UTC, |cell| {
            cell.day_in(&kathmandu)
        });
        let inputs: Vec<_> = daily.values().map(|s| s.tokens[0]).collect();
        assert_eq!(
            inputs,
            if name == HarnessName::ClaudeCode {
                vec![10]
            } else {
                vec![10, 3]
            }
        );
        let normalizers = normalizers();
        let last = history.records.last().expect("a total").readable();
        if name == HarnessName::Codex {
            let partial = table(std::slice::from_ref(last.as_ref()));
            let partial_calls = partial.calls(session_id(name, "a"));
            let balance = partial_calls
                .iter()
                .find(|c| c.cell.source == UsageSource::WorkedOut)
                .expect("a rise without its earlier record");
            assert_eq!(balance.cell.day_in(&Utc), None);
            // A smaller byte offset from another file cannot date this rise.
            let mut unrelated = history.records[3].clone();
            let RawSignal::Log(log) = &mut unrelated.signal else {
                unreachable!()
            };
            log.attributes
                .insert(envelope::FILE_ID.into(), "another".into());
            let mixed = table(&[unrelated, last.as_ref().clone()]);
            let mixed_calls = mixed.calls(session_id(name, "a"));
            let gap = mixed_calls
                .iter()
                .find(|c| c.cell.source == UsageSource::WorkedOut)
                .expect("the rise");
            assert_eq!(gap.cell.day_in(&Utc), None);
        }
        let rows = test_util::rows(&normalizers, &last);
        assert_ne!(rows, [] as [CoreRow; 0]);
        assert!(rows.iter().all(|row| row.header().ts == rise.at));
    }
}

#[test]
fn compaction_balances_match_the_stand_ins_unlisted_reply() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../harnesses/claude-code/tests/recordings/2.1.316/compaction");
    let harness = ClaudeCode::default();
    let records = test_util::recorded_files(&harness, &folder)
        .iter()
        .flat_map(|f| f.records(&harness))
        .collect::<Vec<_>>();
    let table = table(&records);
    let sent = std::fs::read_to_string(folder.join("replies.jsonl")).expect("stand-in replies");
    let mut expected = [0; 5];
    for line in sent.lines() {
        let reply: Value = serde_json::from_str(line).expect("a reply");
        for (n, name) in expected.iter_mut().zip([
            "input_uncached",
            "cache_read",
            "cache_write_5m",
            "cache_write_1h",
            "output",
        ]) {
            *n += reply["tokens"][name].as_u64().expect("a token count");
        }
    }
    let sum = table.sum_by(DateTime::UNIX_EPOCH..DateTime::<Utc>::MAX_UTC, |_| Some(()))[&()];
    assert_eq!(sum.calls, 2);
    assert_eq!(sum.tokens[..5], expected);
}

#[tokio::test]
async fn a_full_codex_copy_replaces_the_gap_in_a_sparse_copy() {
    let name = HarnessName::Codex;
    let text = |at| json!({"type":"response_item","timestamp":at,"payload":{"type":"message","role":"assistant"}});
    let mut lines = vec![
        json!({"type":"session_meta","timestamp":BEFORE,"payload":{"id":"a","cli_version":"0.170.0"}}),
        json!({"type":"turn_context","timestamp":BEFORE,"payload":{"model":"gpt-test"}}),
        text(BEFORE),
        codex_total(10, 10),
        text(AFTER),
        codex_total(20, 3),
    ];
    let sparse = import(name, &lines).await;
    lines.splice(4..4, [text(BEFORE), codex_total(17, 7)]);
    let input = |records: &[RawRecord]| {
        table(records)
            .calls(session_id(name, "a"))
            .iter()
            .map(|c| c.sum.tokens[0])
            .sum::<u64>()
    };
    assert_eq!(input(&sparse.records), 20);
    // The other copy may itself infer two of the seven tokens.
    for visible in [7, 5] {
        lines[5] = codex_total(17, visible);
        let mut full = import(name, &lines).await;
        for record in &mut full.records {
            let RawSignal::Log(log) = &mut record.signal else {
                unreachable!()
            };
            log.attributes
                .insert(envelope::FILE_ID.into(), "second-file".into());
        }
        assert_eq!(input(&full.records), 20);
        let together = [(&sparse, &full), (&full, &sparse)].map(|(a, b)| {
            let mut records = a.records.clone();
            records.extend_from_slice(&b.records);
            input(&records)
        });
        assert_eq!(together, [20, 20]);
    }
}
