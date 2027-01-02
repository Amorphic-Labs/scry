//! Fixture tests of the conversation normalizers: the token sum across surfaces and each ported
//! parser rule.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;

use chrono::{TimeZone as _, Utc};
use proptest::prelude::*;
use scry_pipeline::{
    FieldFate, KindDeclaration, RawRecord, RawSignal, RecordOutcome, envelope, test_util,
};
use scry_schema::test_util::sha256_hash;
use scry_schema::{
    ApiErrorCode, CLAUDE_CODE_REQUEST_STATUS_ATTRIBUTE, CLAUDE_CODE_UNKEYED_CALL_ATTRIBUTE,
    CLAUDE_CODE_WORKFLOW_RUN_ID_ATTRIBUTE, ClaudeCodeRequestPartKind, CompactionTrigger, CoreRow,
    CoreTable, Entrypoint, ErrorRow, EventId, HarnessKind, HostPath, LlmCallRow, MessageRole,
    ModelFallbackScope, ReasoningEffort, Relation, RequestBase, STORED_RESULT, SessionId, Speed,
    StepStatus, StoredResult, TokenBuckets, TurnStarter, UncountedReason,
};
use serde_json::{Value, json};

use super::records::{
    extra_paths, harness_normalizers, harness_rows, hook, is_declared_gap, metric, native, otlp,
    outcome, received, record, rows, skip_rule, span, transcript,
};
use super::{DROPPED_PROMPT, call_id, message_id, owner, session_id, turn_id};
use crate::fixture::{
    AGENT_ID, Fixture, OTEL_ONLY_SESSION_ID, SESSION_ID, fork_copies, log_record, merge,
};
use crate::normalize::inventory::{RETRIES_EXHAUSTED_COPY, TRANSCRIPT_COPY, TRANSCRIPT_KINDS};
use crate::normalize::tools::tool_call_id;
use crate::{HOOK, OTEL, QUOTA, TRANSCRIPT};

/// A conversation line of `kind` in session `s-1`, with `fields` on top.
fn line(kind: &str, uuid: &str, second: u32, fields: Value) -> String {
    let mut line = json!({
        "type": kind,
        "uuid": uuid,
        "parentUuid": null,
        "sessionId": "s-1",
        "isSidechain": false,
        "cwd": "/work/demo",
        "entrypoint": "cli",
        "version": "2.1.325",
        "timestamp": format!("2026-11-02T17:00:{second:02}.000Z"),
    });
    merge(&mut line, fields);
    line.to_string()
}

fn prompt(uuid: &str, prompt_id: &str, content: &Value) -> String {
    line(
        "user",
        uuid,
        1,
        json!({ "promptId": prompt_id, "message": { "role": "user", "content": content } }),
    )
}

/// An assistant line of call `request_id` with `usage`, a stop line when `stop_reason` is set.
fn answer(uuid: &str, request_id: &str, stop_reason: Option<&str>, usage: &Value) -> String {
    line(
        "assistant",
        uuid,
        2,
        json!({
            "requestId": request_id,
            "requestedModel": "claude-opus-5-5",
            "message": {
                "id": format!("msg_{request_id}"), "model": "claude-opus-5-5", "role": "assistant",
                "content": [{ "type": "text", "text": "Done." }],
                "stop_reason": stop_reason, "usage": usage,
            },
        }),
    )
}

fn usage(input: u64, output: u64, cache_read: u64, five_minutes: u64, one_hour: u64) -> Value {
    json!({
        "input_tokens": input, "output_tokens": output, "cache_read_input_tokens": cache_read,
        "cache_creation_input_tokens": five_minutes + one_hour,
        "cache_creation": { "ephemeral_5m_input_tokens": five_minutes, "ephemeral_1h_input_tokens": one_hour },
        "service_tier": "standard", "inference_geo": "global", "speed": "standard",
        "iterations": [{ "type": "message", "input_tokens": input, "output_tokens": output,
            "cache_read_input_tokens": cache_read, "cache_creation_input_tokens": five_minutes + one_hour,
            "cache_creation": { "ephemeral_5m_input_tokens": five_minutes, "ephemeral_1h_input_tokens": one_hour } }],
    })
}

fn of<'r, T>(rows: &'r [CoreRow], pick: fn(&'r CoreRow) -> Option<&'r T>) -> Vec<&'r T> {
    rows.iter().filter_map(pick).collect()
}

fn calls(rows: &[CoreRow]) -> Vec<&scry_schema::LlmCallRow> {
    of(rows, |row| match row {
        CoreRow::LlmCall(call) => Some(&**call),
        _ => None,
    })
}

fn ends(rows: &[CoreRow]) -> Vec<&scry_schema::ClaudeCodeLlmCallEndRow> {
    of(rows, |row| match row {
        CoreRow::ClaudeCodeLlmCallEnd(end) => Some(&**end),
        _ => None,
    })
}

fn turns(rows: &[CoreRow]) -> Vec<&scry_schema::TurnRow> {
    of(rows, |row| match row {
        CoreRow::Turn(turn) => Some(&**turn),
        _ => None,
    })
}

fn messages(rows: &[CoreRow]) -> Vec<&scry_schema::MessageRow> {
    of(rows, |row| match row {
        CoreRow::Message(message) => Some(&**message),
        _ => None,
    })
}

fn sessions(rows: &[CoreRow]) -> Vec<&scry_schema::SessionRow> {
    of(rows, |row| match row {
        CoreRow::Session(session) => Some(&**session),
        _ => None,
    })
}

/// Each bucket summed, output taken as the row's, else its end fact's.
fn token_sums(rows: &[CoreRow]) -> BTreeMap<SessionId, TokenBuckets> {
    let end_output: BTreeMap<EventId, Option<u64>> = ends(rows)
        .iter()
        .map(|end| (end.header.event_id, end.output))
        .collect();
    let mut sums: BTreeMap<SessionId, TokenBuckets> = BTreeMap::new();
    for call in calls(rows) {
        let session = call.step.root_session_id.unwrap_or(call.step.session_id);
        let output = call
            .tokens
            .output
            .or_else(|| end_output.get(&call.header.event_id).copied().flatten());
        let sum = sums.entry(session).or_default();
        let add = |total: &mut Option<u64>, count: Option<u64>| {
            *total = Some(total.unwrap_or(0) + count.unwrap_or(0));
        };
        add(&mut sum.input_uncached, call.tokens.input_uncached);
        add(&mut sum.cache_read, call.tokens.cache_read);
        add(&mut sum.cache_write_5m, call.tokens.cache_write_5m);
        add(&mut sum.cache_write_1h, call.tokens.cache_write_1h);
        add(&mut sum.output, output);
    }
    sums
}

/// The account the usage-cache snapshots name.
const ACCOUNT_UUID: &str = "00000000-0000-4000-8000-000000000001";

/// A usage-cache snapshot of three windows, one of them extra usage, for `account_uuid`.
fn usage_cache(account_uuid: &str) -> scry_pipeline::RawRecord {
    let body = json!({
        "fetchedAtMs": 1_793_638_800_000_i64,
        "accountUuid": account_uuid,
        "utilization": {
            "five_hour": { "utilization": 42, "resets_at": "2026-11-02T20:00:00Z" },
            "seven_day": { "utilization": 7.5, "resets_at": "2026-11-08T00:00:00Z" },
            "seven_day_opus": null,
            "extra_usage": { "is_enabled": true, "used_credits": 1234, "decimal_places": 2, "utilization": null },
            "limits": [{ "kind": "session", "percent": 42 }],
        },
    });
    log_record(QUOTA, &body.to_string(), &[], received())
}

/// The fixture's rows from every surface, with a usage-cache snapshot.
pub(crate) fn fixture_rows() -> Vec<CoreRow> {
    let fixture = Fixture::new();
    let mut records = transcript(&fixture.main.lines);
    records.extend(transcript(&fixture.subagent.lines));
    records.extend(otlp(&fixture.otlp_logs));
    records.extend(
        fixture
            .hooks
            .iter()
            .zip(1..)
            .map(|(payload, run)| hook(&payload.body, &format!("h-{run}"), received())),
    );
    records.push(usage_cache(ACCOUNT_UUID));
    rows(&records)
}

#[test]
fn transcript_tokens_equal_the_fixtures_and_the_otel_api_requests_per_session() {
    let fixture = Fixture::new();
    // A second root session, with its call on both surfaces.
    let mut other: Value = serde_json::from_str(&answer(
        "o-1",
        "req_o",
        Some("end_turn"),
        &usage(5, 7, 11, 13, 17),
    ))
    .expect("JSON");
    other["sessionId"] = "s-2".into();
    let other_otel = log_record(
        OTEL,
        "",
        &[
            ("event.name", "api_request"),
            ("session.id", "s-2"),
            ("request_id", "req_o"),
            ("model", "claude-opus-5-5"),
            ("input_tokens", "5"),
            ("output_tokens", "7"),
            ("cache_read_tokens", "11"),
            ("cache_creation_tokens", "30"),
        ],
        received(),
    );

    let mut records = transcript(&fixture.main.lines);
    records.extend(transcript(&fixture.subagent.lines));
    records.extend(transcript(&[other.to_string()]));
    let transcript_sums = token_sums(&rows(&records));
    let fixture_session = session_id(&native(SESSION_ID));
    assert_eq!(
        transcript_sums.get(&fixture_session),
        Some(&fixture.totals())
    );

    // OTel reports cache writes as one total, so compare the writes summed.
    let mut otel_records = otlp(&fixture.otlp_logs);
    otel_records.push(other_otel);
    let facets: Vec<_> = rows(&otel_records)
        .into_iter()
        .filter_map(|row| match row {
            CoreRow::LlmCallOtel(facet) => Some(facet),
            _ => None,
        })
        .collect();
    assert_eq!(facets.len(), fixture.calls.len() + 1);
    // Each facet keeps its event's model and tokens, so a side request counts through it.
    let mut facet_sums: BTreeMap<SessionId, [u64; 4]> = BTreeMap::new();
    for facet in &facets {
        assert!(facet.requested_model.is_some(), "{facet:?}");
        let check = facet.check;
        let writes = check.cache_write_5m.unwrap_or(0) + check.cache_write_1h.unwrap_or(0);
        let counts = [
            check.input_uncached,
            check.cache_read,
            Some(writes),
            check.output,
        ];
        let sum = facet_sums.entry(facet.session_id).or_default();
        for (total, count) in sum.iter_mut().zip(counts) {
            *total += count.expect("an api_request reports every bucket");
        }
    }
    let mut otel_sums: BTreeMap<SessionId, [u64; 4]> = BTreeMap::new();
    for raw in &otel_records {
        // The fixture's `api_error` reports no tokens.
        let RawSignal::Log(log) = &raw.signal else {
            continue;
        };
        if log.attributes.get("event.name").map(String::as_str) != Some("api_request") {
            continue;
        }
        let count = |key: &str| log.attributes[key].parse::<u64>().expect("a count");
        let session = session_id(&native(&log.attributes["session.id"]));
        let sum = otel_sums.entry(session).or_default();
        let counts = [
            "input_tokens",
            "cache_read_tokens",
            "cache_creation_tokens",
            "output_tokens",
        ]
        .map(count);
        for (total, count) in sum.iter_mut().zip(counts) {
            *total += count;
        }
    }
    let transcript_as_otel: BTreeMap<SessionId, [u64; 4]> = transcript_sums
        .into_iter()
        .map(|(session, sum)| {
            let writes = sum.cache_write_5m.unwrap_or(0) + sum.cache_write_1h.unwrap_or(0);
            let counts = [sum.input_uncached, sum.cache_read, Some(writes), sum.output];
            (session, counts.map(|count| count.unwrap_or(0)))
        })
        .collect();
    assert_eq!(transcript_as_otel.len(), 2, "two root sessions");
    assert_eq!(transcript_as_otel, otel_sums);
    assert_eq!(facet_sums, otel_sums);
}

#[test]
fn each_response_line_names_the_call_it_writes_and_no_other_message_names_one() {
    // API error lines name no call, whether Claude Code wrote them as itself or as a real model
    // with a request id and usage.
    let synthetic_error = line(
        "assistant",
        "u-7",
        3,
        json!({
            "isApiErrorMessage": true, "requestId": "req_3", "error": "unknown",
            "message": { "model": "<synthetic>", "role": "assistant",
                "content": [{ "type": "text", "text": "API Error: 500." }] },
        }),
    );
    let mut model_error: Value = serde_json::from_str(&answer(
        "u-8",
        "req_3",
        Some("stop_sequence"),
        &usage(0, 0, 0, 0, 0),
    ))
    .expect("JSON");
    model_error["isApiErrorMessage"] = true.into();
    let lines = [
        prompt("u-1", "p-1", &json!("Fix the parser.")),
        answer("u-2", "req_1", None, &usage(3, 1, 100, 10, 20)),
        line(
            "user",
            "u-3",
            2,
            json!({ "promptId": "p-1", "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "toolu_1", "content": "ok" }] } }),
        ),
        answer("u-4", "req_1", Some("tool_use"), &usage(3, 90, 100, 10, 20)),
        answer("u-6", "req_2", Some("end_turn"), &usage(4, 20, 200, 0, 0)),
        synthetic_error,
        model_error.to_string(),
    ];
    let rows = rows(&transcript(&lines));
    let links: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::Message(message) => Some((message.native_id.as_str(), message.llm_call_id)),
            _ => None,
        })
        .collect();
    let call = |request: &str| Some(call_id(&native(request)));
    assert_eq!(
        links,
        [
            ("u-1", None),
            ("u-2", call("req_1")),
            ("u-3", None),
            ("u-4", call("req_1")),
            ("u-6", call("req_2")),
            ("u-7", None),
            ("u-8", None),
        ]
    );
    let written: Vec<_> = calls(&rows)
        .iter()
        .map(|call| call.header.event_id)
        .collect();
    assert!(
        links
            .iter()
            .filter_map(|(_, link)| *link)
            .all(|link| written.contains(&link.into())),
        "every named call is a call row the transcript writes"
    );
}

#[test]
fn a_bad_stop_reason_leaves_the_placeholder_unfinished_and_valid_tools_intact() {
    let mut block: Value =
        serde_json::from_str(&answer("u", "req", None, &usage(3, 1, 0, 0, 0))).expect("a reply");
    block["message"]["stop_reason"] = json!(false);
    block["message"]["content"] = json!([null, {"type":"tool_use","id":"one"}]);
    let records = transcript(&[block.to_string()]);
    let lines = (crate::calls::STREAMS[0].read)(&records[0]).expect("a reply");
    assert!(
        lines
            .iter()
            .any(|line| matches!(&line.holds, scry_count::Held::Model(call) if !call.is_finished))
    );
    assert!(
        lines
            .iter()
            .any(|line| matches!(line.holds, scry_count::Held::Tool { .. }))
    );
}

#[test]
fn a_streamed_response_is_one_call_whose_output_comes_from_its_stop_line() {
    // The thinking line, a tool result of a parallel call between them, then the stop line
    // (agentsview #1972); the run splits across two ranges.
    let lines = [
        answer("u-2", "req_1", None, &usage(3, 1, 100, 10, 20)),
        line("user", "u-3", 2, json!({ "promptId": "p-1", "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "toolu_1", "content": "ok" }] } })),
        answer("u-4", "req_1", Some("end_turn"), &usage(3, 90, 100, 10, 20)),
        answer("u-5", "req_1", Some("end_turn"), &usage(3, 90, 100, 10, 20)),
    ]
    .map(String::from);
    let records = transcript(&lines);
    let (first_range, second_range) = records.split_at(2);
    let mut split = rows(first_range);
    let first_ids: Vec<_> = split
        .iter()
        .map(|row| (row.table(), row.header().event_id))
        .collect();
    split.extend(
        rows(second_range)
            .into_iter()
            .filter(|row| !first_ids.contains(&(row.table(), row.header().event_id))),
    );
    for rows in [rows(&records), split] {
        let [call] = calls(&rows)[..] else {
            panic!("one call row");
        };
        assert_eq!(call.header.event_id, call_id(&native("req_1")).into());
        assert_eq!(
            call.tokens.output, None,
            "the first line has no stop reason"
        );
        assert_eq!(call.tokens.input_uncached, Some(3));
        let [end] = ends(&rows)[..] else {
            panic!("one end fact");
        };
        assert_eq!((&*end.stop_reason, end.output), ("end_turn", Some(90)));
        let iterations: Vec<_> = rows
            .iter()
            .filter_map(|row| match row {
                CoreRow::ClaudeCodeLlmCallIteration(iteration) => Some(iteration.tokens),
                _ => None,
            })
            .collect();
        let stop_line = TokenBuckets {
            input_uncached: Some(3),
            cache_read: Some(100),
            cache_write_5m: Some(10),
            cache_write_1h: Some(20),
            output: Some(90),
        };
        assert_eq!(iterations, [stop_line], "only the stop line's iterations");
    }
}

#[test]
fn both_surfaces_split_cache_writes_into_five_minute_and_one_hour_buckets_by_one_rule() {
    // (total, 5-minute part, 1-hour part) as reported, and the (5-minute, 1-hour) buckets.
    let cases = [
        ((Some(640), Some(40), Some(600)), (Some(40), Some(600))),
        ((Some(700), None, None), (Some(700), None)),
        ((Some(500), Some(0), Some(900)), (Some(0), Some(500))),
        ((None, Some(40), Some(600)), (Some(40), Some(600))),
        ((Some(300), Some(300), None), (Some(300), Some(0))),
        ((None, None, Some(100)), (Some(0), Some(100))),
        ((None, None, None), (None, None)),
    ];
    for ((total, five_minutes, one_hour), want) in cases {
        let mut usage = json!({ "input_tokens": 3, "output_tokens": 9 });
        if let Some(total) = total {
            usage["cache_creation_input_tokens"] = total.into();
        }
        if five_minutes.is_some() || one_hour.is_some() {
            usage["cache_creation"] = json!({});
        }
        if let Some(count) = five_minutes {
            usage["cache_creation"]["ephemeral_5m_input_tokens"] = count.into();
        }
        if let Some(count) = one_hour {
            usage["cache_creation"]["ephemeral_1h_input_tokens"] = count.into();
        }
        let line = answer("u-1", "req_1", Some("end_turn"), &usage);

        let texts =
            [total, five_minutes, one_hour].map(|count| count.map(|count| count.to_string()));
        let mut attributes = vec![
            ("event.name", "api_request"),
            ("session.id", "s-1"),
            ("request_id", "req_1"),
            ("input_tokens", "3"),
            ("query_source", "compact"),
        ];
        let keys = [
            "cache_creation_tokens",
            "cache_creation_5m_tokens",
            "cache_creation_1h_tokens",
        ];
        for (key, count) in keys.into_iter().zip(&texts) {
            if let Some(count) = count {
                attributes.push((key, count));
            }
        }
        let event = log_record(OTEL, "", &attributes, received());

        for (surface, raw) in [
            ("transcript", record(TRANSCRIPT, &line, 0)),
            ("otel", event),
        ] {
            let rows = rows(&[raw]);
            let [call] = calls(&rows)[..] else {
                panic!("one call row");
            };
            let got = (call.tokens.cache_write_5m, call.tokens.cache_write_1h);
            assert_eq!(
                got, want,
                "{surface} {total:?} {five_minutes:?} {one_hour:?}"
            );
        }
    }
}

#[test]
fn an_iteration_with_only_its_cache_write_total_takes_the_calls_split_when_it_leaves_one_answer() {
    // The call's (total, 5-minute part, 1-hour part), each iteration's total and own 1-hour part,
    // and each iteration's (5-minute, 1-hour) buckets.
    let cases = [
        // One iteration wrote everything the call did, whatever the mix.
        (
            (700, Some(100), Some(600)),
            vec![(Some(700), None)],
            vec![(Some(100), Some(600))],
        ),
        (
            (700, Some(100), Some(600)),
            vec![(Some(0), None), (Some(700), None)],
            vec![(Some(0), None), (Some(100), Some(600))],
        ),
        // Every write of the call lasts equally long.
        (
            (700, Some(0), Some(700)),
            vec![(Some(300), None), (Some(400), None)],
            vec![(Some(0), Some(300)), (Some(0), Some(400))],
        ),
        (
            (700, Some(700), None),
            vec![(Some(300), None), (Some(400), None)],
            vec![(Some(300), Some(0)), (Some(400), Some(0))],
        ),
        // Two iterations share a mix, so which wrote what isn't known.
        (
            (700, Some(100), Some(600)),
            vec![(Some(300), None), (Some(400), None)],
            vec![(Some(300), None), (Some(400), None)],
        ),
        // The totals disagree, or one is missing.
        (
            (700, Some(0), Some(700)),
            vec![(Some(700), None), (Some(700), None)],
            vec![(Some(700), None), (Some(700), None)],
        ),
        (
            (700, Some(0), Some(700)),
            vec![(Some(700), None), (None, None)],
            vec![(Some(700), None), (None, None)],
        ),
        // Neither has a split, and an iteration's own split wins.
        (
            (700, None, None),
            vec![(Some(700), None)],
            vec![(Some(700), None)],
        ),
        (
            (700, Some(700), Some(0)),
            vec![(Some(700), Some(600))],
            vec![(Some(100), Some(600))],
        ),
    ];
    for ((total, five_minutes, one_hour), written, want) in cases {
        let iterations: Vec<Value> = written
            .iter()
            .map(|(total, one_hour)| {
                let split = one_hour.map(|one| json!({ "ephemeral_1h_input_tokens": one }));
                json!({
                    "input_tokens": 3, "output_tokens": 9,
                    "cache_creation_input_tokens": total, "cache_creation": split,
                })
            })
            .collect();
        let usage = json!({
            "input_tokens": 3, "output_tokens": 9, "cache_creation_input_tokens": total,
            "cache_creation": {
                "ephemeral_5m_input_tokens": five_minutes, "ephemeral_1h_input_tokens": one_hour,
            },
            "iterations": iterations,
        });
        let rows = rows(&transcript(&[answer(
            "u-1",
            "req_1",
            Some("end_turn"),
            &usage,
        )]));
        let got: Vec<_> = rows
            .iter()
            .filter_map(|row| match row {
                CoreRow::ClaudeCodeLlmCallIteration(iteration) => Some((
                    iteration.tokens.cache_write_5m,
                    iteration.tokens.cache_write_1h,
                )),
                _ => None,
            })
            .collect();
        assert_eq!(got, want, "{usage}");
    }
}

fn agent_launch() -> Value {
    let mut launch: Value = serde_json::from_str(&answer(
        "launch",
        "req_1",
        Some("tool_use"),
        &usage(8, 5, 0, 0, 0),
    ))
    .expect("answer serializes an assistant line as JSON");
    launch["message"]["content"] = json!([{
        "type": "tool_use", "name": "Agent", "id": "tool_1", "input": {"prompt": "Read"}
    }]);
    launch
}

#[test]
fn a_fork_keeps_usage_evidence_without_claiming_a_second_call() {
    let mut launch = agent_launch();
    launch["agentId"] = json!("child");
    launch["isSidechain"] = json!(true);
    let evidence = |entry: &Value| {
        let rows = harness_rows(&transcript(&[entry.to_string()]));
        assert_eq!(calls(&rows).len(), 0);
        assert_eq!(ends(&rows).len(), 0);
        let message = messages(&rows)[0];
        assert_eq!(message.llm_call_id, None);
        message
            .header
            .attributes
            .get("claude-code.fork_usage")
            .map(|value| serde_json::from_str::<Value>(value).expect("the inherited usage is JSON"))
    };
    let inherited = evidence(&launch).expect("a completed launch retains its nonzero usage");
    assert_eq!(inherited["iterations"][0]["model"], "claude-opus-5-5");

    let mut counts = usage(8, 5, 13, 3, 2);
    counts["iterations"][0]["model"] = json!("other-model");
    counts["unrelated"] = json!("not usage evidence");
    launch["message"]["usage"] = counts;
    let saved = evidence(&launch).expect("usage survives without the parent or OTel");
    assert_eq!(saved["call_id"], call_id(&native("req_1")).to_string());
    assert_eq!(saved["model"], "claude-opus-5-5");
    assert_eq!(
        saved["tokens"],
        json!({
            "input_uncached": 8, "output": 5, "cache_read": 13,
            "cache_write_5m": 3, "cache_write_1h": 2
        })
    );
    assert_eq!(saved["iterations"][0]["model"], "other-model");
    assert_eq!(saved["iterations"][0]["tokens"], saved["tokens"]);
    assert!(!saved.to_string().contains("not usage evidence"));

    launch["message"]["usage"]["iterations"][0]["cache_creation"] = Value::Null;
    let split = evidence(&launch).expect("an iteration without its cache write split");
    assert_eq!(split["iterations"][0]["tokens"], saved["tokens"]);

    launch["message"]["stop_reason"] = Value::Null;
    let partial = evidence(&launch).expect("the streaming copy already has input counts");
    assert_eq!(partial["tokens"]["cache_read"], 13);
    assert_eq!(partial["tokens"]["output"], Value::Null);
    assert_eq!(partial["iterations"], Value::Null);
    launch["message"]["usage"] = json!({});
    assert_eq!(evidence(&launch), None);
}

#[test]
fn only_the_parent_owns_the_fork_launch_in_either_arrival_order() {
    let mut launch = agent_launch();
    let parent = transcript(&[
        launch.to_string(),
        line(
            "user",
            "result",
            5,
            json!({
                "parentUuid": "launch", "toolUseResult": {"agentId": "child"},
                "message": {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "tool_1", "content": "Finished"}
                ]}
            }),
        ),
    ]);
    launch["uuid"] = json!("inherited");
    launch["agentId"] = json!("child");
    launch["isSidechain"] = json!(true);
    let child = transcript(&[
        launch.to_string(),
        line(
            "user",
            "directive",
            3,
            json!({
                "parentUuid": "inherited", "agentId": "child", "isSidechain": true,
                "message": {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "tool_1", "content": [
                        {"type": "text", "text": "Fork started — that fork is you."}
                    ]},
                    {"type": "text", "text": "Read the file."}
                ]}
            }),
        ),
    ]);
    // A separate batch cannot rely on the parent's rows winning deduplication.
    let context = harness_rows(&child);
    assert_eq!(messages(&context).len(), 2);
    assert!(context.iter().all(|row| matches!(
        row,
        CoreRow::Session(_) | CoreRow::Message(_) | CoreRow::ContentMessages(_)
    )));
    let child_id = session_id(&native("child"));
    for (uuid, text) in [("inherited", "Agent"), ("directive", "Read the file.")] {
        let id = message_id(&native(uuid));
        assert!(
            messages(&context)
                .iter()
                .any(|row| row.header.event_id == id
                    && row.session_id == child_id
                    && row.llm_call_id.is_none()
                    && row.is_injected == Some(true))
        );
        assert!(
            context
                .iter()
                .any(|row| matches!(row, CoreRow::ContentMessages(content)
            if content.header.event_id == id && content.session_id == child_id
            && content.blocks.contains(text) && !content.blocks.contains(STORED_RESULT)
            && (uuid != "directive" || content.blocks.contains("Fork started"))))
        );
    }

    // Replay can see either file first. Rotate the batches without reordering either file.
    let parent_count = parent.len();
    let mut records = parent;
    records.extend(child);
    let assert_owner = |records: &[RawRecord]| {
        let rows = harness_rows(records);
        let root = session_id(&native("s-1"));
        assert_eq!(calls(&rows).len(), 1);
        assert_eq!(calls(&rows)[0].step.session_id, root);
        assert_eq!(ends(&rows)[0].session_id, root);
        assert!(rows.iter().any(
            |row| matches!(row, CoreRow::ClaudeCodeLlmCallIteration(part)
            if part.session_id == root)
        ));
        assert!(rows.iter().any(|row| matches!(row, CoreRow::ToolCall(call)
            if call.step.session_id == root)));
        assert!(
            rows.iter()
                .any(|row| matches!(row, CoreRow::ToolCallEnd(end)
            if end.session_id == root && end.spawned_session_id == Some(child_id)))
        );
    };
    assert_owner(&records);
    records.rotate_left(parent_count);
    assert_owner(&records);

    // The fork may open before the parent has final usage. Its directive still needs a parent.
    launch["message"]["usage"] = json!({});
    let incomplete = harness_rows(&transcript(&[launch.to_string()]));
    assert_eq!(messages(&incomplete).len(), 1);
    assert_eq!(calls(&incomplete).len(), 0);
}

#[test]
fn a_fork_directive_can_include_a_sibling_placeholder_but_never_a_real_result() {
    let mut reply = json!({
        "parentUuid": "inherited", "agentId": "child", "isSidechain": true,
        "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "sibling", "content": [
                {"type": "text", "text": "This is the parent's call, not yours. It may not have run yet, and its result goes to the parent."}
            ]},
            {"type": "tool_result", "tool_use_id": "launch", "content": [
                {"type": "text", "text": "Fork started — that fork is you."}
            ]},
            {"type": "text", "text": "Read the file."}
        ]}
    });
    let tool_end_count = |fields| {
        harness_rows(&transcript(&[line("user", "directive", 3, fields)]))
            .iter()
            .filter(|row| matches!(row, CoreRow::ToolCallEnd(_)))
            .count()
    };
    assert_eq!(tool_end_count(reply.clone()), 0);
    reply["message"]["content"][0]["content"][0]["text"] = json!("Finished");
    assert_eq!(tool_end_count(reply.clone()), 2);
    reply["message"]["content"]
        .as_array_mut()
        .expect("the directive fixture has an array of blocks")
        .remove(0);
    let mut missing_text = reply.clone();
    missing_text["message"]["content"][1]["text"] = Value::Null;
    assert_eq!(tool_end_count(missing_text), 1);
    let mut failure = reply.clone();
    failure["message"]["content"][0]["is_error"] = json!(true);
    assert_eq!(tool_end_count(failure), 1);
    reply["toolUseResult"] = json!({"agentId": "grandchild"});
    assert_eq!(tool_end_count(reply), 1);
}

#[test]
fn a_user_line_with_an_agent_block_keeps_its_real_result() {
    let mut user = agent_launch();
    user["type"] = json!("user");
    user["agentId"] = json!("child");
    user["isSidechain"] = json!(true);
    user["message"]["role"] = json!("user");
    user["message"]["content"]
        .as_array_mut()
        .expect("the launch has a block array")
        .push(json!({
            "type": "tool_result", "tool_use_id": "other", "content": "Finished"
        }));
    let rows = harness_rows(&transcript(&[user.to_string()]));
    assert!(
        rows.iter()
            .any(|row| matches!(row, CoreRow::ContentToolResults(result)
        if result.result.as_ref() == "Finished"))
    );
}

#[test]
fn a_task_launch_is_inherited_only_at_the_root_of_the_child_transcript() {
    let mut launch = agent_launch();
    launch["message"]["content"][0]["name"] = json!("Task");
    launch["agentId"] = json!("child");
    launch["isSidechain"] = json!(true);
    let copy = harness_rows(&transcript(&[launch.to_string()]));
    assert_eq!(calls(&copy).len(), 0);
    assert!(!copy.iter().any(|row| matches!(row, CoreRow::ToolCall(_))));
    assert_eq!(messages(&copy).len(), 1);
    let message = messages(&copy)[0];
    assert_eq!(message.is_injected, Some(true));
    assert_eq!(message.llm_call_id, None);
    assert!(
        message
            .header
            .attributes
            .contains_key("claude-code.fork_usage")
    );

    launch["parentUuid"] = json!("prompt");
    let original = harness_rows(&transcript(&[launch.to_string()]));
    assert_eq!(calls(&original).len(), 1);
    assert!(
        original
            .iter()
            .any(|row| matches!(row, CoreRow::ToolCall(_)))
    );
}

#[test]
fn an_agent_call_needs_an_explicit_sidechain_root_to_be_a_fork_launch_copy() {
    let mut launch = agent_launch();
    launch["agentId"] = json!("child");
    launch["isSidechain"] = json!(true);
    let assert_original = |entry: &Value| {
        let rows = harness_rows(&transcript(&[entry.to_string()]));
        assert_eq!(calls(&rows).len(), 1);
        assert!(rows.iter().any(|row| matches!(row, CoreRow::ToolCall(_))));
    };
    for parent in [json!("prompt"), json!(false), json!("")] {
        launch["parentUuid"] = parent;
        assert_original(&launch);
    }
    launch
        .as_object_mut()
        .expect("agent_launch builds a JSON object")
        .remove("parentUuid");
    assert_original(&launch);
    launch["parentUuid"] = Value::Null;
    launch["message"]["content"][0]["name"] = json!("Read");
    assert_original(&launch);
    launch["message"]["content"][0]["name"] = json!("Agent");
    launch["isSidechain"] = json!(false);
    assert_original(&launch);
    launch["isSidechain"] = json!(true);
    let mut no_request = launch.clone();
    no_request["requestId"] = Value::Null;
    assert!(
        harness_rows(&transcript(&[no_request.to_string()]))
            .iter()
            .any(|row| matches!(row, CoreRow::ToolCall(_)))
    );
    launch["agentId"] = Value::Null;
    assert_original(&launch);
    launch["agentId"] = json!("child");
    for id in [Value::Null, json!(""), json!("bad\u{1f}id")] {
        launch["message"]["content"][0]["id"] = id;
        assert_eq!(
            calls(&harness_rows(&transcript(&[launch.to_string()]))).len(),
            1
        );
    }
}

#[test]
fn a_line_with_every_count_zero_is_a_copy_and_writes_nothing() {
    let copy = answer("u-1", "req_1", Some("end_turn"), &usage(0, 0, 0, 0, 0));
    assert_eq!(
        skip_rule(&record(TRANSCRIPT, &copy, 0)),
        Some("zero_usage_copy")
    );
    // A cache write reported only in its breakdown is input, so the line is a call.
    let nested_write = json!({ "input_tokens": 0, "cache_read_input_tokens": 0, "output_tokens": 5, "cache_creation": { "ephemeral_5m_input_tokens": 500, "ephemeral_1h_input_tokens": 0 } });
    let call = answer("u-1", "req_1", Some("end_turn"), &nested_write);
    let rows = rows(&[record(TRANSCRIPT, &call, 0)]);
    let [call] = calls(&rows)[..] else {
        panic!("one call row");
    };
    assert_eq!(call.tokens.cache_write_5m, Some(500));
}

#[test]
fn a_reply_counts_without_a_request_id_or_input_tokens() {
    let without_request = |uuid: &str, tokens: &Value| {
        let mut line: Value =
            serde_json::from_str(&answer(uuid, "req_1", Some("end_turn"), tokens)).expect("JSON");
        line["requestId"] = Value::Null;
        line["message"]["id"] = json!("msg_1");
        line
    };
    // A gateway's reply that says what it wrote and not what it was sent, over two lines.
    let gateway = usage(0, 5, 0, 0, 0);
    let first = without_request("u-1", &gateway);
    let second = without_request("u-2", &gateway);
    let records = transcript(&[
        first.to_string(),
        second.to_string(),
        prompt("prompt", "p", &json!("Again.")),
        without_request("u-3", &gateway).to_string(),
    ]);
    let key = |record| {
        let lines = (crate::calls::STREAMS[0].read)(record).expect("a reply");
        let scry_count::Held::Model(call) = &lines[0].holds else {
            panic!("a model call")
        };
        call.id
    };
    assert_eq!(key(&records[0]), key(&records[1]));
    assert_ne!(key(&records[0]), key(&records[3]));
    let rows = rows(&transcript(&[first.to_string(), second.to_string()]));
    let [call] = calls(&rows)[..] else {
        panic!("one call for the one message: {rows:?}");
    };
    assert_eq!(call.request_id, native("msg_1"));
    assert_eq!(call.tokens.input_uncached, Some(0));
    assert_eq!(call.tokens.output, Some(5));
    assert!(
        messages(&rows)
            .iter()
            .all(|message| message.llm_call_id == Some(call_id(&native("msg_1"))))
    );

    // One that names no message either is its first line's, though each line repeats the usage.
    let unnamed = |uuid: &str, block: u32| {
        let mut line = without_request(uuid, &gateway);
        line["message"]["id"] = Value::Null;
        line["apiBlockIndex"] = json!(block);
        line.to_string()
    };
    let rows = super::records::rows(&transcript(&[unnamed("u-3", 0), unnamed("u-4", 1)]));
    let [call] = calls(&rows)[..] else {
        panic!("one call: {rows:?}");
    };
    assert_eq!(call.request_id, native("u-3"));
    assert_eq!(messages(&rows).len(), 2);
}

#[test]
fn blocks_share_a_call_and_its_final_output_even_when_only_one_names_the_request() {
    for missing in [[true, false], [false, true], [true, true]] {
        let mut lines = Vec::new();
        for (index, missing) in missing.into_iter().enumerate() {
            let mut block: Value = serde_json::from_str(&answer(
                &format!("u-{index}"),
                "req_1",
                (index == 1).then_some("end_turn"),
                &usage(20, 5, 0, 0, 0),
            ))
            .expect("an answer");
            block["apiBlockIndex"] = json!(index);
            if missing {
                block["requestId"] = Value::Null;
            }
            lines.push(block);
        }
        for has_message in [true, false] {
            if !has_message {
                for block in &mut lines {
                    block["message"]["id"] = Value::Null;
                }
            }
            let mut records = transcript(&lines.iter().map(Value::to_string).collect::<Vec<_>>());
            let keys: Vec<_> = records
                .iter()
                .flat_map(|raw| (crate::calls::STREAMS[0].read)(raw).expect("a reply"))
                .filter_map(|line| match line.holds {
                    scry_count::Held::Model(call) => Some(call.id),
                    _ => None,
                })
                .collect();
            assert_eq!(keys.len(), 2);
            assert_eq!(keys[0], keys[1], "{missing:?}, message {has_message}");
            for _ in 0..2 {
                let mapped = rows(&records);
                let [call] = calls(&mapped)[..] else {
                    panic!("one call for {missing:?}, message {has_message}");
                };
                let [end] = ends(&mapped)[..] else {
                    panic!("one end")
                };
                assert_eq!(end.header.event_id, call.header.event_id);
                assert_eq!(end.output, Some(5));
                records.reverse();
            }
        }
    }
}

#[test]
fn a_missing_usage_object_and_an_empty_one_name_the_same_reply() {
    let mut block: Value =
        serde_json::from_str(&answer("u-1", "req_1", Some("end_turn"), &json!({})))
            .expect("an answer");
    let first = block.to_string();
    block["uuid"] = json!("u-2");
    block["message"]["usage"] = Value::Null;
    let mapped = rows(&transcript(&[first, block.to_string()]));
    let missed: Vec<_> = mapped
        .iter()
        .filter_map(|row| match row {
            CoreRow::UncountedRecord(row) => Some(row.llm_call_id),
            _ => None,
        })
        .collect();
    assert_eq!(missed, [Some(call_id(&native("req_1"))); 2]);
    assert_eq!(calls(&mapped).len(), 0);
}

#[test]
fn a_different_explicit_request_cannot_take_a_later_replies_key() {
    let first = answer("u-1", "req_1", Some("end_turn"), &usage(20, 4, 0, 0, 0));
    let second = first
        .replace("req_1", "req_2")
        .replace("msg_req_2", "msg_req_1");
    let mapped = rows(&transcript(&[first, second]));
    assert!(
        calls(&mapped)
            .iter()
            .any(|call| call.request_id == native("req_2"))
    );
}

#[test]
fn two_replies_under_the_same_request_id_have_separate_usage() {
    let first = answer("u-1", "shared", Some("end_turn"), &usage(20, 4, 0, 0, 0));
    let mut second: Value = serde_json::from_str(&answer(
        "u-2",
        "shared",
        Some("end_turn"),
        &usage(15, 5, 0, 0, 0),
    ))
    .expect("an answer");
    second["message"]["id"] = json!("msg_second");
    let mut lines = transcript(&[first, second.to_string()]);
    for _ in 0..2 {
        let mapped = rows(&lines);
        assert_eq!(calls(&mapped).len(), 2);
        assert_eq!(
            calls(&mapped)
                .iter()
                .filter_map(|call| call.tokens.input_uncached)
                .sum::<u64>(),
            35
        );
        lines.reverse();
    }
}

#[test]
fn a_reply_without_usage_shows_its_text_and_is_named() {
    let mut line: Value = serde_json::from_str(&answer(
        "u-1",
        "req_1",
        Some("end_turn"),
        &usage(1, 2, 3, 4, 5),
    ))
    .expect("JSON");
    line["message"]["usage"] = Value::Null;
    let rows = rows(&transcript(&[line.to_string()]));
    assert_eq!((calls(&rows).len(), messages(&rows).len()), (0, 1));
    assert!(
        rows.iter()
            .any(|row| matches!(row, CoreRow::UncountedRecord(row)
            if row.reason == UncountedReason::Damaged)),
        "{rows:?}"
    );
}

#[test]
fn a_count_written_as_a_decimal_is_the_whole_number() {
    let line = answer("u-1", "req_1", Some("end_turn"), &usage(1_000, 20, 3, 4, 5))
        .replace("1000", "1000.0");
    assert!(line.contains("1000.0"));
    let rows = rows(&transcript(&[line]));
    let [call] = calls(&rows)[..] else {
        panic!("one call: {rows:?}");
    };
    assert_eq!(call.tokens.input_uncached, Some(1_000));
}

#[test]
fn a_call_can_span_many_windows_but_each_iteration_must_fit_its_own_limit() {
    let mut aggregate = usage(11_000_000, 11, 0, 0, 0);
    aggregate["iterations"] = json!(vec![
        json!({"type":"message","input_tokens":1_000_000, "output_tokens":1});
        11
    ]);
    let read = |usage: &Value| {
        rows(&transcript(&[answer(
            "u-1",
            "req_1",
            Some("end_turn"),
            usage,
        )]))
    };
    assert_eq!(calls(&read(&aggregate)).len(), 1);

    let mut split = usage(10, 5, 0, 0, 0);
    split["cache_creation"] =
        json!({"ephemeral_5m_input_tokens":u64::MAX, "ephemeral_1h_input_tokens":1});
    let mut iterations = usage(10, 5, 0, 0, 700);
    iterations["iterations"] = json!([
        {"type":"message","cache_creation_input_tokens":u64::MAX},
        {"type":"message","cache_creation_input_tokens":701},
    ]);
    for bad in [split, iterations] {
        let mapped = read(&bad);
        assert_eq!(calls(&mapped).len(), 0);
        assert!(
            mapped
                .iter()
                .any(|row| matches!(row, CoreRow::UncountedRecord(missed)
            if missed.reason == UncountedReason::ImplausibleTokens))
        );
    }
}

#[test]
fn a_count_no_model_can_have_leaves_only_its_reply_uncounted() {
    let good = answer("u-1", "req_1", Some("end_turn"), &usage(10, 5, 0, 0, 0));
    let bad = |count: Value| {
        let mut usage = usage(10, 5, 0, 0, 0);
        usage["output_tokens"] = count;
        answer("u-2", "req_2", Some("end_turn"), &usage)
    };
    // `answer`'s model takes a million tokens.
    for count in [
        json!(-1),
        json!(1.5),
        json!(10_000_001),
        json!(u64::MAX),
        json!(1e300),
    ] {
        let rows = rows(&transcript(&[good.clone(), bad(count.clone())]));
        let called: Vec<_> = calls(&rows).iter().map(|call| &call.request_id).collect();
        assert_eq!(called, [&native("req_1")], "{count}");
        // Its text still shows.
        assert_eq!(messages(&rows).len(), 2, "{count}");
        let uncounted: Vec<_> = rows
            .iter()
            .filter_map(|row| match row {
                CoreRow::UncountedRecord(row) => {
                    Some((row.session_id, row.llm_call_id, row.reason))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            uncounted,
            [(
                Some(session_id(&native("s-1"))),
                Some(call_id(&native("req_2"))),
                UncountedReason::ImplausibleTokens
            )],
            "{count}"
        );
    }
    let most = rows(&transcript(&[bad(json!(10_000_000))]));
    assert_eq!(calls(&most).len(), 1);
}

#[test]
fn compaction_boundaries_are_compactions_and_their_summary_no_prompt() {
    let lines = [
        line("system", "u-1", 9, json!({ "subtype": "compact_boundary", "content": "Conversation compacted", "compactMetadata": { "trigger": "auto", "preTokens": 18_812, "postTokens": 2_100, "durationMs": 4_000 } })),
        line("user", "u-2", 9, json!({ "promptId": "p-1", "isCompactSummary": true, "message": { "role": "user", "content": "Summary." } })),
    ]
    .map(String::from);
    // A forked session's copy of the boundary writes only the fork's session: the original's
    // line writes the compaction, whichever file arrives first.
    let mut copy: Value = serde_json::from_str(&lines[0]).expect("JSON");
    copy["sessionId"] = "s-fork".into();
    copy["forkedFrom"] = json!({ "sessionId": "s-1", "messageUuid": "u-1" });
    let (original, copied) = (transcript(&lines), transcript(&[copy.to_string()]));
    let fork = rows(&copied);
    let [CoreRow::Session(session)] = &fork[..] else {
        panic!("only the fork's session: {fork:?}");
    };
    assert_eq!(session.native_id, native("s-fork"));
    let copy_first: Vec<_> = copied.iter().chain(&original).cloned().collect();
    let mut copy_first_rows = rows(&copy_first);
    copy_first_rows.retain(|row| *row != fork[0]);
    assert_eq!(copy_first_rows, rows(&original));
    let rows = rows(&original);
    let [CoreRow::Compaction(compaction)] = &rows
        .iter()
        .filter(|row| row.table() == CoreTable::Compaction)
        .cloned()
        .collect::<Vec<_>>()[..]
    else {
        panic!("one compaction");
    };
    assert_eq!(compaction.step.session_id, session_id(&native("s-1")));
    assert_eq!(compaction.trigger, Some(CompactionTrigger::Auto));
    assert_eq!(
        (compaction.tokens_before, compaction.tokens_after),
        (Some(18_812), Some(2_100))
    );
    assert_eq!(compaction.step.status, StepStatus::Ok);
    assert_eq!(
        compaction
            .step
            .end_time
            .map(|end| end - compaction.step.start_time),
        chrono::TimeDelta::try_seconds(4)
    );
    assert_eq!(messages(&rows).len(), 1);
    assert_eq!(turns(&rows), Vec::<&scry_schema::TurnRow>::new());

    // A boundary's turn is its own `promptId` first, as on every other line, then the file's.
    let mut named: Value = serde_json::from_str(&lines[0]).expect("JSON");
    named["promptId"] = "p-2".into();
    let mut named = record(TRANSCRIPT, &named.to_string(), 0);
    named
        .resource
        .insert(crate::capture::PROMPT_ID.to_string(), "p-1".to_owned());
    let named_rows = super::records::rows(&[named]);
    let [CoreRow::Compaction(named)] = &named_rows[..] else {
        panic!("one compaction: {named_rows:?}");
    };
    assert_eq!(named.step.turn_id, Some(turn_id(&native("p-2"))));

    // A subagent's compaction belongs to the agent, below the session its line names.
    let mut subagent: Value = serde_json::from_str(&lines[0]).expect("JSON");
    subagent["uuid"] = "u-9".into();
    subagent["agentId"] = "a-1".into();
    subagent["isSidechain"] = true.into();
    let subagent_rows = super::records::rows(&transcript(&[subagent.to_string()]));
    let [CoreRow::Compaction(subagent)] = &subagent_rows[..] else {
        panic!("one compaction: {subagent_rows:?}");
    };
    assert_eq!(
        (subagent.step.session_id, subagent.step.root_session_id),
        (session_id(&native("a-1")), Some(session_id(&native("s-1"))))
    );
}

#[test]
fn a_subagent_line_belongs_to_its_agent_below_the_session_and_chains_to_its_parent() {
    let lines = [line(
        "user",
        "u-2",
        3,
        json!({ "agentId": "a-1", "isSidechain": true, "parentUuid": "u-1", "promptId": "p-1", "message": { "role": "user", "content": "Find it." } }),
    )];
    let rows = rows(&transcript(&lines));
    let [session] = sessions(&rows)[..] else {
        panic!("one session row");
    };
    assert_eq!(session.native_id, native("a-1"));
    assert_eq!(session.parent_session_id, Some(session_id(&native("s-1"))));
    assert_eq!(session.root_session_id, Some(session_id(&native("s-1"))));
    assert_eq!(session.relation, Some(Relation::Subagent));
    let [message] = messages(&rows)[..] else {
        panic!("one message");
    };
    assert_eq!(message.session_id, session_id(&native("a-1")));
    assert_eq!(message.claude_code_agent_id, Some(native("a-1")));
    assert_eq!(message.claude_code_is_sidechain, Some(true));
    assert_eq!(
        message.parent_event_id,
        Some(EventId::derive_in(
            CoreTable::Message,
            owner(),
            &[&native("u-1")]
        ))
    );
    assert_eq!(
        turns(&rows).len(),
        0,
        "a subagent's task is not a person's prompt"
    );
}

#[test]
fn a_workflow_agents_session_names_the_run_its_file_sits_in_and_any_other_none() {
    let run_of = |file: &str| {
        let mut records = transcript(&[line(
            "user",
            "u-2",
            3,
            json!({ "agentId": "a-1", "isSidechain": true, "message": { "role": "user", "content": "Find it." } }),
        )]);
        let RawSignal::Log(log) = &mut records[0].signal else {
            panic!("a transcript line is a log");
        };
        log.attributes
            .insert(envelope::FILE.to_owned(), file.to_owned());
        let rows = rows(&records);
        let [session] = sessions(&rows)[..] else {
            panic!("one session row");
        };
        assert_eq!(session.parent_session_id, Some(session_id(&native("s-1"))));
        session
            .header
            .attributes
            .get(CLAUDE_CODE_WORKFLOW_RUN_ID_ATTRIBUTE)
            .cloned()
    };
    assert_eq!(
        run_of("/config/projects/demo/s-1/subagents/workflows/wf_1/agent-a-1.jsonl").as_deref(),
        Some("wf_1")
    );
    assert_eq!(
        run_of("/config/projects/demo/s-1/subagents/agent-a-1.jsonl"),
        None
    );
}

#[test]
fn a_subagents_call_names_its_type_and_a_main_call_or_an_empty_type_none() {
    let rows = rows(&transcript(&[
        answered_by("req_1", "claude-opus-5-5", "claude-opus-5-5", json!({})),
        answered_by(
            "req_2",
            "claude-haiku-5-5",
            "claude-haiku-5-5",
            json!({ "agentId": "a-1", "isSidechain": true, "attributionAgent": "Explore" }),
        ),
        answered_by(
            "req_3",
            "claude-haiku-5-5",
            "claude-haiku-5-5",
            json!({ "agentId": "a-1", "isSidechain": true, "attributionAgent": "" }),
        ),
    ]));
    let names: Vec<_> = calls(&rows)
        .iter()
        .map(|call| {
            call.claude_code_agent_name
                .as_ref()
                .map(scry_schema::AgentType::as_str)
        })
        .collect();
    assert_eq!(names, [None, Some("Explore"), None]);
}

#[test]
fn a_messages_content_keeps_its_blocks_and_a_text_content_becomes_one_block() {
    let blocks = json!([{ "type": "text", "text": "One." }, { "type": "tool_use", "id": "toolu_1", "name": "Read", "input": {} }, { "type": "text", "text": "Two." }]);
    let rows = rows(&transcript(&[
        prompt("u-1", "p-1", &json!("Rename the helper.")),
        prompt("u-2", "p-2", &blocks),
    ]));
    let content: Vec<(Value, String)> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::ContentMessages(content) => Some((
                serde_json::from_str(&content.blocks).expect("JSON blocks"),
                content.text.to_string(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        content,
        [
            (
                json!([{ "type": "text", "text": "Rename the helper." }]),
                "Rename the helper.".to_owned()
            ),
            (blocks, "One.\nTwo.".to_owned()),
        ]
    );
}

#[test]
fn a_queued_prompt_is_a_user_message_in_the_running_turn_keyed_on_its_line() {
    let queued = |uuid: &str, prompt: Value| {
        line(
            "attachment",
            uuid,
            2,
            json!({ "parentUuid": "u-1", "attachment": { "type": "queued_command", "prompt": prompt, "source_uuid": "u-9", "commandMode": "prompt" } }),
        )
    };
    let image = json!([{ "type": "text", "text": "And this." }, { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "AA==" } }]);
    let rows = rows(&transcript(&[
        prompt("u-1", "p-1", &json!("Rename the helper.")),
        queued("q-1", json!("Also rename its test.")),
        queued("q-2", image.clone()),
    ]));
    // The running turn is the only turn.
    assert_eq!(turns(&rows).len(), 1);
    let queued: Vec<_> = messages(&rows)
        .into_iter()
        .filter(|message| message.native_id.as_str().starts_with("q-"))
        .map(|message| {
            (
                message.header.event_id,
                message.role,
                message.turn_id,
                message.parent_event_id,
            )
        })
        .collect();
    let id = |uuid: &str| EventId::derive_in(CoreTable::Message, owner(), &[&native(uuid)]);
    let turn = Some(turn_id(&native("p-1")));
    assert_eq!(
        queued,
        [
            (id("q-1"), MessageRole::User, turn, Some(id("u-1"))),
            (id("q-2"), MessageRole::User, turn, Some(id("u-1"))),
        ]
    );
    let content: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::ContentMessages(content) if content.header.event_id != id("u-1") => Some((
                serde_json::from_str::<Value>(&content.blocks).expect("JSON blocks"),
                content.text.to_string(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        content,
        [
            (
                json!([{ "type": "text", "text": "Also rename its test." }]),
                "Also rename its test.".to_owned()
            ),
            (image, "And this.".to_owned()),
        ]
    );
}

#[test]
fn an_assistant_line_without_a_prompt_id_lands_in_the_preceding_prompts_turn() {
    let call_line = |uuid: &str, request: &str| {
        let mut call: Value = serde_json::from_str(&answer(
            uuid,
            request,
            Some("end_turn"),
            &usage(3, 9, 0, 0, 0),
        ))
        .expect("JSON");
        call["isApiErrorMessage"] = false.into();
        call.to_string()
    };
    // Error and compact_boundary lines name no `promptId` either.
    let error = line(
        "assistant",
        "u-5",
        2,
        json!({ "isApiErrorMessage": true, "message": { "model": "<synthetic>", "role": "assistant", "content": [] } }),
    );
    let boundary = line("system", "u-6", 2, json!({ "subtype": "compact_boundary" }));
    let rows = rows(&transcript(&[
        call_line("u-0", "req_0"),
        prompt("u-1", "p-1", &json!("Rename the helper.")),
        call_line("u-2", "req_1"),
        error,
        boundary,
        prompt("u-3", "p-2", &json!("Now test it.")),
        call_line("u-4", "req_2"),
    ]));
    let turn = |native_id: &str| Some(turn_id(&native(native_id)));
    let call_turns: Vec<_> = calls(&rows).iter().map(|call| call.step.turn_id).collect();
    assert_eq!(call_turns, [None, turn("p-1"), turn("p-2")]);
    let end_turns: Vec<_> = ends(&rows).iter().map(|end| end.turn_id).collect();
    assert_eq!(end_turns, call_turns);
    let answer_turns: Vec<_> = messages(&rows)
        .iter()
        .filter(|message| message.role == MessageRole::Assistant)
        .filter(|message| message.claude_code_is_api_error != Some(true))
        .map(|message| message.turn_id)
        .collect();
    assert_eq!(answer_turns, call_turns);
    let later_turns: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::Error(error) => Some(error.turn_id),
            CoreRow::Compaction(compaction) => Some(compaction.step.turn_id),
            _ => None,
        })
        .collect();
    assert_eq!(
        later_turns,
        [turn("p-1"); 2],
        "the error's and the compaction's"
    );
}

/// The attributes of a `user_prompt` event of `prompt` and `length` in session `s-1`.
pub(crate) fn prompt_attributes<'a>(prompt: &'a str, length: &'a str) -> [(&'a str, &'a str); 7] {
    [
        ("event.name", "user_prompt"),
        ("session.id", "s-1"),
        ("event.timestamp", "2026-11-02T17:00:01.000Z"),
        ("event.sequence", "7"),
        ("prompt", prompt),
        ("prompt_text", prompt),
        ("prompt_length", length),
    ]
}

/// A `user_prompt` event of `prompt` and `length` in session `s-1`, with `own` attributes on top.
fn user_prompt(prompt: &str, length: &str, own: &[(&str, &str)]) -> RawRecord {
    let attributes: Vec<(&str, &str)> = prompt_attributes(prompt, length)
        .into_iter()
        .chain(own.iter().copied())
        .collect();
    log_record(OTEL, "", &attributes, received())
}

#[test]
fn an_otel_only_prompt_is_a_user_message_with_its_text_in_its_prompts_turn() {
    let rows = rows(&otlp(&Fixture::new().otlp_logs));
    let session = session_id(&native(OTEL_ONLY_SESSION_ID));
    let messages: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::Message(message) if message.session_id == session => Some(message),
            _ => None,
        })
        .collect();
    let [message] = messages.as_slice() else {
        panic!("one message: {messages:?}");
    };
    assert_eq!(
        (
            message.role,
            message.turn_id,
            message.native_id.as_str(),
            &message.withheld
        ),
        (
            MessageRole::User,
            Some(turn_id(&native("f1a7c000-0000-4000-8000-000000000002"))),
            "00000000-0000-4000-8000-000000000900",
            &None
        )
    );
    let contents: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::ContentMessages(content)
                if content.header.event_id == message.header.event_id =>
            {
                Some((&*content.blocks, &*content.text))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        contents,
        [(
            r#"[{"text":"Summarize the diff.","type":"text"}]"#,
            "Summarize the diff."
        )]
    );
}

#[test]
fn an_otel_prompt_names_its_transcript_lines_turn_under_an_id_of_its_own() {
    let line = prompt("u-1", "p-1", &json!("Rename the helper."));
    let event = user_prompt(
        "Rename the helper.",
        "18",
        &[("prompt.id", "p-1"), ("message.uuid", "u-1")],
    );
    let message_of = |rows: Vec<CoreRow>| {
        rows.into_iter()
            .find_map(|row| match row {
                CoreRow::Message(message) => Some((message.header.event_id, message.turn_id)),
                _ => None,
            })
            .expect("a message")
    };
    let (line_id, line_turn) = message_of(rows(&transcript(&[line])));
    let (event_id, event_turn) = message_of(rows(&[event]));
    assert_eq!(event_turn, line_turn);
    assert_ne!(event_id, line_id);
}

#[test]
fn a_redacted_otel_prompt_is_withheld_and_a_dropped_one_skipped() {
    // A slash command's event names no `message.uuid`, so its `event.timestamp` stands in.
    let redacted = user_prompt(
        "<REDACTED>",
        "12",
        &[("command_name", "review"), ("command_source", "builtin")],
    );
    let rows = rows(&[redacted]);
    let [CoreRow::Message(message)] = rows.as_slice() else {
        panic!("one message and no content: {rows:?}");
    };
    assert_eq!(
        (
            message.native_id.as_str(),
            message
                .withheld
                .as_ref()
                .map(|withheld| (withheld.by.as_str(), withheld.length))
        ),
        (
            "2026-11-02T17:00:01.000Z",
            Some(("OTEL_LOG_USER_PROMPTS", 12))
        )
    );
    let dropped = user_prompt("<REDACTED>", "0", &[]);
    assert_eq!(outcome(&dropped), RecordOutcome::Skipped(DROPPED_PROMPT));
    assert!(
        test_util::rows(&harness_normalizers(), &dropped).is_empty(),
        "{dropped:?}"
    );
}

// The remote is a session event, not a second `core_session` row under the transcript's
// `event_id`: the store keeps one row per `event_id`, so one of the two would be lost, and a run
// with no transcript would read as a person's session.
#[test]
fn an_otel_prompt_writes_its_repository_remote_without_credentials_as_a_session_event() {
    let (key, remote) = ("vcs.repository.url.full", "https://github.com/acme/notes");
    let line_session = rows(&transcript(&[prompt("u-1", "p-1", &json!("Hi."))]))
        .into_iter()
        .find_map(|row| match row {
            CoreRow::Session(session) => Some(session.id()),
            _ => None,
        })
        .expect("a session row");
    let written = |own: &[(&str, &str)]| -> Vec<_> {
        rows(&[user_prompt("Hi.", "3", own)])
            .into_iter()
            .filter(|row| !matches!(row.table(), CoreTable::Message | CoreTable::ContentMessages))
            .map(|row| match row {
                CoreRow::SessionEvent(event) => (
                    event.header.event_id,
                    event.session_id,
                    event.kind.to_string(),
                    event.title.as_deref().map(str::to_owned),
                ),
                other => panic!("a session event, not {other:?}"),
            })
            .collect()
    };
    let stated = written(&[(key, remote)]);
    let [(event_id, session, kind, title)] = stated.as_slice() else {
        panic!("one session event: {stated:?}");
    };
    assert_eq!(
        (*session, kind.as_str(), title.as_deref()),
        (line_session, "git_repository_url", Some(remote))
    );

    // Another prompt writes an event of its own; a credential is dropped from it.
    let credentialed = format!("https://alice:{}@github.com/acme/notes", "secret-token");
    let later = written(&[(key, credentialed.as_str()), ("event.sequence", "9")]);
    let [(later_id, later_session, later_kind, later_title)] = later.as_slice() else {
        panic!("one session event: {later:?}");
    };
    assert_eq!(
        (later_session, later_kind, later_title),
        (session, kind, title)
    );
    assert_ne!(later_id, event_id);
    assert_ne!(*event_id, line_session.into());

    // A remote that can't be read without guessing, or none, writes no event.
    for own in [
        &[(key, "")][..],
        &[(key, "git@github.com:acme/notes.git")],
        &[],
    ] {
        assert_eq!(written(own), [], "{own:?}");
    }
}

// The store keeps the first row per `event_id`, so a session's first remote, the earliest its
// events state (the session facts' `remotes_sql`), must not depend on which prompt arrives first.
#[test]
fn a_sessions_first_remote_is_its_earliest_prompts_whatever_order_the_prompts_arrive_in() {
    let stated = |minute: u32, sequence: &str, repository: &str| {
        let at = Utc
            .with_ymd_and_hms(2026, 11, 2, 10, minute, 0)
            .single()
            .expect("a valid time");
        let event_timestamp = at.to_rfc3339();
        let remote = format!("https://github.com/acme/{repository}");
        let attributes: Vec<(&str, &str)> = prompt_attributes("Hi.", "3")
            .into_iter()
            .chain([
                ("event.timestamp", event_timestamp.as_str()),
                ("event.sequence", sequence),
                ("vcs.repository.url.full", remote.as_str()),
            ])
            .collect();
        log_record(OTEL, "", &attributes, at)
    };
    let arrivals = [
        stated(30, "3", "a"),
        stated(20, "2", "b"),
        stated(10, "1", "a"),
    ];

    let first = rows(&arrivals)
        .into_iter()
        .filter_map(|row| match row {
            CoreRow::SessionEvent(event) => Some((event.header.ts, event.title)),
            _ => None,
        })
        .min();
    assert_eq!(
        first.and_then(|(_, remote)| remote).as_deref(),
        Some("https://github.com/acme/a")
    );
}

#[test]
fn an_otel_prompt_is_keyed_on_its_session_time_and_sequence() {
    let prompt_id = |own: &[(&str, &str)]| {
        let rows = rows(&[user_prompt("Hi.", "3", own)]);
        rows.first().expect("a message").header().event_id
    };
    let first = prompt_id(&[]);
    // Claude Code sends a batch of held prompts in one millisecond, each with its own sequence.
    assert_eq!(prompt_id(&[]), first);
    assert_ne!(prompt_id(&[("event.sequence", "8")]), first);
    assert_ne!(prompt_id(&[("session.id", "s-2")]), first);
    assert_ne!(
        prompt_id(&[("event.timestamp", "2026-11-02T17:00:01.001Z")]),
        first
    );
    // A subagent's prompt is placed in the subagent's session, and keyed on it.
    assert_ne!(
        prompt_id(&[("agent_id", "a-1")]),
        prompt_id(&[("agent_id", "a-2")])
    );
    for missing in ["prompt", "prompt_length", "event.sequence"] {
        let attributes: Vec<(&str, &str)> = prompt_attributes("Hi.", "3")
            .into_iter()
            .filter(|(key, _)| *key != missing)
            .collect();
        let record = log_record(OTEL, "", &attributes, received());
        assert_eq!(outcome(&record), RecordOutcome::Malformed, "{missing}");
    }
}

#[test]
fn a_message_is_marked_withheld_exactly_when_it_has_no_content() {
    let rows: Vec<CoreRow> = fixture_rows()
        .into_iter()
        .chain(super::records::rows(&[user_prompt(
            "<REDACTED>",
            "12",
            &[],
        )]))
        .collect();
    let with_content: BTreeSet<EventId> = rows
        .iter()
        .filter(|row| row.table() == CoreTable::ContentMessages)
        .map(|row| row.header().event_id)
        .collect();
    for row in &rows {
        let CoreRow::Message(message) = row else {
            continue;
        };
        let is_withheld = !with_content.contains(&message.header.event_id);
        assert_eq!(
            message.withheld.is_some(),
            is_withheld,
            "{}",
            message.native_id
        );
    }
}

#[test]
fn every_conversation_normalizer_is_at_its_version() {
    // A version change replays raw into new rows, so it is a deliberate edit here.
    let versions: Vec<(String, u32)> = super::normalizers()
        .iter()
        .map(|normalizer| (normalizer.id().to_string(), normalizer.version()))
        .collect();
    let expected = [
        ("transcript", 21),
        ("otel", 17),
        ("hook", 4),
        ("metric", 2),
        ("quota", 4),
    ]
    .map(|(name, version)| (format!("claude-code.conversation.{name}"), version));
    assert_eq!(versions, expected);
}

#[test]
fn task_notifications_supply_a_missing_turn_origin_but_never_override_a_stamp() {
    for (stamp, expected) in [
        (None, Some(TurnStarter::Harness)),
        (Some("unknown"), None),
        (Some("human"), Some(TurnStarter::Person)),
    ] {
        let mut fields = json!({
            "promptId": "p-task", "origin": {"kind": "task-notification"},
            "message": {"role": "user", "content": "Done."}
        });
        if let Some(stamp) = stamp {
            fields["turnOrigin"] = json!(stamp);
        }
        let rows = rows(&transcript(&[line("user", "u-task", 1, fields)]));
        let [turn] = turns(&rows)[..] else {
            panic!("expected one turn")
        };
        assert_eq!(turn.started_by, expected);
    }
}

#[test]
fn every_loop_is_a_turn_marked_with_who_started_it() {
    // A line Claude Code stamps with `turnOrigin`, as on the line that opens a query.
    let stamped = |uuid: &str, prompt_id: &str, origin: &str, fields: Value| {
        let mut fields = fields;
        merge(
            &mut fields,
            json!({ "promptId": prompt_id, "turnOrigin": origin }),
        );
        line("user", uuid, 1, fields)
    };
    let text = |content: &str| json!({ "message": { "role": "user", "content": content } });
    let caveat = "<local-command-caveat>Caveat: run by the user.</local-command-caveat>";
    let lines = [
        line("queue-operation", "q-1", 0, json!({ "operation": "enqueue", "content": "Hi." })),
        line("progress", "q-2", 0, json!({ "data": { "type": "agent_progress" } })),
        line("attachment", "q-3", 0, json!({ "attachment": { "type": "queued_command", "prompt": "Hi." } })),
        // A subagent's prompt carries its parent's promptId and starts no turn of its own, even
        // when its file arrives before the parent's.
        line("user", "u-12", 1, json!({ "promptId": "p-real", "agentId": "a-1", "isSidechain": true, "message": { "role": "user", "content": "Find the helper." } })),
        stamped("u-1", "p-peer", "peer", json!({ "isMeta": true, "message": { "role": "user", "content": "Hello." } })),
        stamped("u-5", "p-task", "task_notification", text("<task-notification>Finished.</task-notification>")),
        stamped("u-2", "p-scheduled", "scheduled", text("Check the build.")),
        // A loop's tool result can come before the line that opened its query.
        prompt("u-6", "p-tool", &json!([{ "type": "tool_result", "tool_use_id": "toolu_1", "content": "ok" }])),
        stamped("u-17", "p-tool", "sdk", text("Fix the lint.")),
        prompt("u-7", "p-interrupt", &json!([{ "type": "text", "text": "[Request interrupted by user]" }])),
        stamped("u-8", "p-unknown", "unknown", text("Go on.")),
        line("system", "u-9", 1, json!({ "subtype": "stop_hook_summary" })),
        line("assistant", "u-10", 1, json!({ "isApiErrorMessage": true, "message": { "model": "<synthetic>", "role": "assistant", "content": [{ "type": "text", "text": "API Error." }], "stop_reason": "stop_sequence", "usage": usage(0, 0, 0, 0, 0) } })),
        stamped("u-11", "p-real", "human", text("Rename the helper.")),
        // A local command runs no query, so no line of its loop is stamped.
        line("user", "u-13", 1, json!({ "promptId": "p-compact", "isCompactSummary": true, "message": { "role": "user", "content": "This session is being continued from a previous conversation." } })),
        prompt("u-14", "p-compact", &json!("<command-name>/compact</command-name>")),
        // The caveat Claude Code writes ahead of a slash command is an unstamped `isMeta` line.
        line("user", "u-15", 1, json!({ "promptId": "p-model", "isMeta": true, "message": { "role": "user", "content": caveat } })),
        stamped("u-16", "p-model", "sdk", text("<command-name>/review</command-name>")),
        // A local command's line comes ahead of the prompt it shares a loop with, and its row is
        // stored first.
        prompt("u-18", "p-local", &json!("<command-name>/model</command-name>")),
        stamped("u-19", "p-local", "sdk", text("Now rename it.")),
    ]
    .map(String::from);
    let rows = rows(&transcript(&lines));
    let started: Vec<_> = turns(&rows)
        .iter()
        .map(|turn| (turn.native_id.as_str(), turn.started_by))
        .collect();
    let harness = Some(TurnStarter::Harness);
    let person = Some(TurnStarter::Person);
    assert_eq!(
        started,
        [
            ("p-peer", harness),
            ("p-task", harness),
            ("p-scheduled", harness),
            ("p-tool", person),
            ("p-interrupt", None),
            ("p-unknown", None),
            ("p-real", person),
            ("p-compact", None),
            ("p-model", person),
            ("p-local", None),
        ]
    );
    // The invariant: every turn a row names has its turn row.
    let started: BTreeSet<_> = turns(&rows)
        .iter()
        .map(|turn| turn_id(&turn.native_id))
        .collect();
    let named: BTreeSet<_> = rows.iter().filter_map(CoreRow::turn_id).collect();
    assert_eq!(named, started);
    let ends: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::TurnEnd(end) => Some((end.turn_id, end.status)),
            _ => None,
        })
        .collect();
    assert_eq!(
        ends,
        [
            (Some(turn_id(&native("p-interrupt"))), StepStatus::Cancelled),
            (Some(turn_id(&native("p-unknown"))), StepStatus::Error),
        ]
    );
    // The synthetic error line is a message and an error, never a call.
    assert_eq!(calls(&rows).len(), 0);
    assert_eq!(
        rows.iter()
            .filter(|row| row.table() == CoreTable::Error)
            .count(),
        1
    );
}

#[test]
fn a_main_chain_answer_with_a_final_stop_reason_ends_its_turn() {
    let ends_after = |answer: Value| {
        let lines = [
            prompt("u-1", "p-1", &json!("Rename the helper.")),
            answer.to_string(),
        ];
        rows(&transcript(&lines))
            .iter()
            .filter_map(|row| match row {
                CoreRow::TurnEnd(end) => Some((end.turn_id, end.status)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let answer = |stop_reason| {
        let line = answer("u-2", "req_1", stop_reason, &usage(3, 9, 0, 0, 0));
        serde_json::from_str::<Value>(&line).expect("JSON")
    };
    let ended = [(Some(turn_id(&native("p-1"))), StepStatus::Ok)];
    for stop_reason in [
        "end_turn",
        "stop_sequence",
        "max_tokens",
        "refusal",
        "model_context_window_exceeded",
    ] {
        assert_eq!(
            ends_after(answer(Some(stop_reason))),
            ended,
            "{stop_reason}"
        );
    }
    // The loop goes on after these, and after a reason scry doesn't name yet.
    for stop_reason in [
        Some("tool_use"),
        Some("pause_turn"),
        Some("a_future_reason"),
        None,
    ] {
        assert_eq!(ends_after(answer(stop_reason)), [], "{stop_reason:?}");
    }
    // The call's end fact keeps every reason as written.
    for stop_reason in [
        "end_turn",
        "stop_sequence",
        "max_tokens",
        "refusal",
        "model_context_window_exceeded",
        "tool_use",
        "pause_turn",
        "a_future_reason",
    ] {
        let line = answer(Some(stop_reason)).to_string();
        let rows = rows(&transcript(&[line]));
        let written: Vec<_> = ends(&rows).iter().map(|end| &*end.stop_reason).collect();
        assert_eq!(written, [stop_reason]);
    }

    // An answer that opens with the interrupt marker's text ends as its stop_reason says.
    let mut quoting = answer(Some("end_turn"));
    quoting["message"]["content"] = json!([{ "type": "text", "text": "[Request interrupted by user] is Claude Code's marker." }]);
    assert_eq!(ends_after(quoting), ended);

    // A subagent's final answer, under its parent's prompt, ends its own call, not the turn.
    let mut subagent = answer(Some("end_turn"));
    subagent["agentId"] = "a-1".into();
    subagent["isSidechain"] = true.into();
    assert_eq!(ends_after(subagent), []);
}

#[test]
fn a_marker_behind_a_byte_order_mark_reads_as_the_marker() {
    let lines = [prompt(
        "u-1",
        "p-interrupt",
        &json!("\u{feff}[Request interrupted by user]"),
    )];
    let rows = rows(&transcript(&lines));
    let ends: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::TurnEnd(end) => Some((end.turn_id, end.status)),
            _ => None,
        })
        .collect();
    assert_eq!(
        ends,
        [(Some(turn_id(&native("p-interrupt"))), StepStatus::Cancelled)]
    );
}

/// 2.1.358, run offline: no reply ends these turns, but one does end a turn whose `Stop` hook stops.
#[test]
fn a_turn_a_hook_or_the_turn_limit_stops_has_an_end() {
    let mut halted: Value = serde_json::from_str(&prompt(
        "u-1",
        "p-halted",
        &json!("Operation stopped by hook: Halt."),
    ))
    .expect("JSON");
    halted["isMeta"] = true.into();
    halted["promptStopEndsTurn"] = true.into();
    let limited = json!({
        "type": "attachment", "uuid": "a-1", "sessionId": "s-1", "promptId": "p-limited",
        "timestamp": "2026-12-24T13:39:50.973Z", "version": "2.1.358",
        "attachment": { "type": "max_turns_reached", "maxTurns": 1, "turnCount": 2, "exitCommitted": false },
    });
    let stopped = |uuid: &str, prompt: &str, event: &str| {
        json!({
            "type": "attachment", "uuid": uuid, "sessionId": "s-1", "promptId": prompt,
            "timestamp": "2026-12-24T13:54:22.489Z", "version": "2.1.358",
            "attachment": { "type": "hook_stopped_continuation", "message": "Enough.", "hookEvent": event },
            "rendered": [{ "content": "Enough." }], "renderedRole": "system",
        })
        .to_string()
    };
    let rows = rows(&transcript(&[
        halted.to_string(),
        limited.to_string(),
        stopped("a-2", "p-tool", "PostToolUse"),
        stopped("a-3", "p-batch", "PostToolBatch"),
        stopped("a-4", "p-answered", "Stop"),
    ]));
    let ends: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::TurnEnd(end) => Some((end.turn_id, end.status)),
            _ => None,
        })
        .collect();
    assert_eq!(
        ends,
        [
            (Some(turn_id(&native("p-halted"))), StepStatus::Cancelled),
            (Some(turn_id(&native("p-limited"))), StepStatus::Error),
            (Some(turn_id(&native("p-tool"))), StepStatus::Cancelled),
            (Some(turn_id(&native("p-batch"))), StepStatus::Cancelled),
        ]
    );
}

#[test]
fn an_error_line_with_a_real_model_and_no_usage_is_an_error_not_a_copy() {
    let error_line = answer("u-1", "req_1", Some("stop_sequence"), &usage(0, 0, 0, 0, 0));
    let mut error: Value = serde_json::from_str(&error_line).expect("JSON");
    error["isApiErrorMessage"] = true.into();
    error["apiErrorStatus"] = 429.into();
    let mut forked = error.clone();
    forked["uuid"] = "c-1".into();
    forked["sessionId"] = "s-fork".into();
    forked["forkedFrom"] = json!({ "sessionId": "s-1", "messageUuid": "u-1" });
    let rows = rows(&transcript(&[error.to_string(), forked.to_string()]));
    let errors: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::Error(error) => Some(error.http_status),
            _ => None,
        })
        .collect();
    assert_eq!(
        errors,
        [Some(429)],
        "one error: the fork's copy writes none"
    );
    assert_eq!(calls(&rows).len(), 0);
}

#[test]
fn an_api_error_line_keeps_its_code_and_a_template_only_for_a_catch_all_class() {
    let error_line = |class: &str| {
        line(
            "assistant",
            "u-1",
            2,
            json!({
                "isApiErrorMessage": true, "error": class, "apiErrorStatus": 400,
                "apiErrorCode": "credit_balance_too_low", "apiErrorIsTransient": false,
                "errorDetails": "Request req_011CVabcdefghijklmnop failed: 400",
                "message": { "model": "<synthetic>", "role": "assistant",
                    "content": [{ "type": "text", "text": "API Error: 400 Bad request." }] },
            }),
        )
    };
    let failure = |class: &str| {
        let rows = rows(&transcript(&[error_line(class)]));
        let error = rows
            .iter()
            .find_map(|row| match row {
                CoreRow::Error(error) => Some((**error).clone()),
                _ => None,
            })
            .expect("an error row");
        let template = rows.iter().find_map(|row| match row {
            CoreRow::ContentErrors(content) => Some(content.message_template.clone()),
            _ => None,
        });
        (error, template)
    };
    let fingerprint =
        |error: &ErrorRow, template| Some(error.fingerprint(&HarnessKind::ClaudeCode, template));

    let (error, template) = failure("billing_error");
    assert_eq!(
        (
            error.api_error_code.as_ref().map(ApiErrorCode::as_str),
            error.is_retryable,
            template
        ),
        (Some("credit_balance_too_low"), Some(false), None)
    );
    assert_eq!(error.error_fingerprint, fingerprint(&error, None));

    // The catch-all class doesn't tell failures apart; the request's own message does.
    let (error, template) = failure("unknown");
    let expected = "Request <id> failed: <num>";
    assert_eq!(template.as_deref(), Some(expected));
    assert_eq!(error.error_fingerprint, fingerprint(&error, Some(expected)));
}

// The line Claude Code writes for one retry, with the `error` it classified.
#[test]
fn a_retry_notice_is_a_failed_try_with_its_status_and_no_fingerprint() {
    let notice = |uuid: &str, second, error: Value| {
        line(
            "system",
            uuid,
            second,
            json!({
                "subtype": "api_error", "level": "error", "promptId": "p-1", "error": error,
                "retryInMs": 500, "retryAttempt": 1, "maxRetries": 10, "source": "request_retry",
            }),
        )
    };
    let overloaded = json!({ "message": "Overloaded req_011CVabcdefghijklmnop", "status": 529,
        "requestId": "req_011CVabcdefghijklmnop", "formatted": "Overloaded", "connection": null,
        "isNetworkDown": false, "rateLimits": null, "noResponse": null });
    let written = rows(&transcript(&[notice("u-1", 2, overloaded.clone())]));
    let [CoreRow::Error(error), CoreRow::ContentErrors(content)] = written.as_slice() else {
        panic!("an error row and its template: {written:?}");
    };
    assert_eq!(
        (
            error.http_status,
            error.is_retryable,
            &error.error_fingerprint,
            error.turn_id.is_some()
        ),
        (Some(529), Some(true), &None, true)
    );
    assert_eq!(
        error.header.attributes,
        BTreeMap::from([
            ("claude-code.max_retries".to_owned(), "10".to_owned()),
            ("claude-code.retry_attempt".to_owned(), "1".to_owned()),
            ("claude-code.retry_in_ms".to_owned(), "500".to_owned()),
            (
                "claude-code.retry_source".to_owned(),
                "request_retry".to_owned()
            ),
        ])
    );
    assert_eq!(&*content.message_template, "Overloaded <id>");

    // Claude Code repeats a waiting try's notice under a new uuid: one try, one row. A try that got
    // no response has no request id, so each of its notices is its own row.
    let error_id = |uuid, error| {
        rows(&transcript(&[notice(uuid, 3, error)]))
            .iter()
            .find_map(|row| match row {
                CoreRow::Error(error) => Some(error.header.event_id),
                _ => None,
            })
            .expect("an error row")
    };
    assert_eq!(
        error_id("u-1", overloaded.clone()),
        error_id("u-2", overloaded.clone())
    );
    // An OTel `api_error` keyed on the same request id is another row.
    let request = native("req_011CVabcdefghijklmnop");
    assert_ne!(
        error_id("u-1", overloaded),
        EventId::derive_in(CoreTable::Error, owner(), &[&request])
    );
    let unanswered =
        json!({ "message": "Connection error.", "connection": { "code": "ECONNRESET" } });
    assert_ne!(
        error_id("u-1", unanswered.clone()),
        error_id("u-2", unanswered)
    );

    // Claude Code always names the failure.
    let [no_error] =
        <[_; 1]>::try_from(transcript(&[notice("u-3", 4, Value::Null)])).expect("one record");
    assert_eq!(outcome(&no_error), RecordOutcome::Malformed);
}

// A tool's `toolUseResult` copies its result, which the tool result rows hold; the Agent tool's
// account of its subagent's run is kept until a column holds it.
#[test]
fn a_tool_results_copy_keeps_no_extra_field_but_an_agents_run_does() {
    let result = |uuid: &str, tool_use_result: Value| {
        line(
            "user",
            uuid,
            2,
            json!({
                "message": { "role": "user", "content": [{ "type": "tool_result",
                    "tool_use_id": "toolu_1", "content": "done" }] },
                "toolUseResult": tool_use_result,
            }),
        )
    };
    let paths = |tool_use_result| {
        let [record] =
            <[_; 1]>::try_from(transcript(&[result("u-1", tool_use_result)])).expect("one record");
        extra_paths(&record)
    };
    let read =
        json!({ "type": "text", "file": { "filePath": "/work/a.rs", "content": "fn a() {}" } });
    assert_eq!(paths(read), Vec::<String>::new());
    let agent = json!({ "status": "completed", "agentId": "a-1", "totalTokens": 900,
        "content": [{ "type": "text", "text": "Done." }] });
    assert_eq!(
        paths(agent),
        ["toolUseResult.status", "toolUseResult.totalTokens"]
    );
}

/// Session `s-fork`'s copies of `lines` of `s-1`.
fn s_fork_copies(lines: &[String]) -> Vec<String> {
    let lines = lines
        .iter()
        .map(|line| serde_json::from_str(line).expect("JSON"));
    fork_copies(lines, "s-1", "s-fork")
}

#[test]
fn a_forked_sessions_copied_lines_collapse_onto_the_originals_rows() {
    let original = [
        prompt("u-1", "p-1", &json!("Rename the helper.")),
        answer("u-2", "req_1", Some("end_turn"), &usage(3, 9, 0, 0, 0)),
        line(
            "system",
            "u-3",
            3,
            json!({ "subtype": "compact_boundary", "compactMetadata": { "trigger": "manual" } }),
        ),
    ]
    .map(String::from);
    let copied = s_fork_copies(&original);
    let (original, copied) = (transcript(&original), transcript(&copied));
    let copy = RecordOutcome::KnownCopy(super::FORK_COPY);
    assert_eq!(copied.iter().map(outcome).collect::<Vec<_>>(), [copy; 3]);
    let entities = |rows: &[CoreRow]| -> Vec<CoreRow> {
        rows.iter()
            .filter(|row| row.table() != CoreTable::Session)
            .cloned()
            .collect()
    };
    let original_entities = entities(&rows(&original));
    assert_eq!(calls(&original_entities).len(), 1);
    assert_eq!(turns(&original_entities).len(), 1);
    assert_eq!(messages(&original_entities).len(), 2);

    // A copy alone writes only the fork's session: the original's own lines write the rest.
    let copy_rows = rows(&copied);
    let [CoreRow::Session(fork)] = &copy_rows[..] else {
        panic!("only the fork's session: {copy_rows:?}");
    };
    assert_eq!(fork.native_id, native("s-fork"));

    // Files arrive in either order, and the entities are the original file's either way.
    let original_session = session_id(&native("s-1"));
    let original_first: Vec<_> = original.iter().chain(&copied).cloned().collect();
    let copy_first: Vec<_> = copied.iter().chain(&original).cloned().collect();
    for records in [original_first, copy_first] {
        // The first copy to arrive writes the fork's session, and the rest count under the rule.
        let outcomes = test_util::check_no_duplicates(&harness_normalizers(), &records);
        let copy_outcomes: Vec<_> = records
            .iter()
            .zip(outcomes)
            .filter_map(|(record, outcome)| copied.contains(record).then_some(outcome))
            .collect();
        let skipped = Some(RecordOutcome::Skipped(super::FORK_COPY));
        assert_eq!(
            copy_outcomes,
            [Some(RecordOutcome::Mapped), skipped, skipped]
        );
        let rows = rows(&records);
        assert_eq!(entities(&rows), original_entities);
        let fork = sessions(&rows)
            .into_iter()
            .find(|session| session.native_id == native("s-fork"))
            .expect("the fork's session");
        assert_eq!(fork.parent_session_id, Some(original_session));
        assert_eq!(fork.relation, Some(Relation::Fork));
    }
}

#[test]
fn a_copied_reply_keeps_its_request_even_when_the_original_never_arrives() {
    let answer = answer("u-2", "req_1", Some("end_turn"), &usage(3, 9, 0, 0, 0));
    let mut copy: Value = serde_json::from_str(&answer).expect("an answer");
    copy["requestSessionId"] = json!("s-1");
    copy["sessionId"] = json!("s-fork");
    let fork = copy.to_string();
    copy["sessionId"] = json!("s-next");
    let copies = transcript(&[fork, copy.to_string()]);
    let original = transcript(&[answer]);
    let owner = session_id(&native("s-1"));
    for records in [
        copies.clone(),
        copies.iter().chain(&original).cloned().collect(),
        original.iter().chain(&copies).cloned().collect(),
    ] {
        let mapped = rows(&records);
        let [call] = calls(&mapped)[..] else {
            panic!("one call: {mapped:?}");
        };
        assert_eq!(call.step.session_id, owner);
        assert_eq!(call.tokens.input_uncached, Some(3));
        assert_eq!(ends(&mapped)[0].output, Some(9));
        test_util::assert_rows_name_their_records_session(&crate::ClaudeCode::default(), records);
    }
}

#[test]
fn a_cleared_session_or_an_unusable_request_session_cannot_claim_a_reply() {
    let answer = answer("u-2", "req_1", Some("end_turn"), &usage(3, 9, 0, 0, 0));
    let mut reply: Value = serde_json::from_str(&answer).expect("an answer");
    reply["session_id"] = json!("cleared");
    for requester in [Value::Null, json!(""), json!(42), json!("s-1")] {
        reply["requestSessionId"] = requester;
        let records = transcript(&[reply.to_string()]);
        let mapped = rows(&records);
        assert_eq!(
            calls(&mapped)[0].step.session_id,
            session_id(&native("s-1"))
        );
        assert_eq!(sessions(&mapped)[0].parent_session_id, None);
        test_util::assert_rows_name_their_records_session(&crate::ClaudeCode::default(), records);
    }
}

#[test]
fn a_request_session_on_another_kind_or_a_subagent_does_not_discard_the_line() {
    let prompt = line(
        "user",
        "u-1",
        1,
        json!({
            "requestSessionId": "unrelated", "promptId": "p-1",
            "message": { "role": "user", "content": "Rename it." }
        }),
    );
    let mut reply: Value = serde_json::from_str(&answer(
        "u-2",
        "req_1",
        Some("end_turn"),
        &usage(3, 9, 0, 0, 0),
    ))
    .expect("an answer");
    reply["isSidechain"] = json!(true);
    reply["agentId"] = json!("agent");
    reply["requestSessionId"] = json!("agent");
    let mapped = rows(&transcript(&[prompt, reply.to_string()]));
    assert_eq!(messages(&mapped).len(), 2);
    assert_eq!(
        calls(&mapped)[0].step.session_id,
        session_id(&native("agent"))
    );
    assert_eq!(sessions(&mapped)[0].parent_session_id, None);
}

#[test]
fn a_headless_forks_copied_lines_write_only_the_forks_session() {
    let fork = |line: String, fields: Value| {
        let mut line: Value = serde_json::from_str(&line).expect("JSON");
        merge(&mut line, json!({ "sessionId": "s-fork" }));
        merge(&mut line, fields);
        line.to_string()
    };
    let queued = json!({ "type": "queue-operation", "operation": "enqueue", "sessionId": "s-fork",
        "timestamp": "2026-11-02T17:00:30.000Z" })
    .to_string();
    let call = |second| {
        let answer = answer("u-2", "req_1", Some("end_turn"), &usage(3, 9, 0, 0, 0));
        fork(
            answer,
            json!({ "timestamp": format!("2026-11-02T17:00:{second}.000Z") }),
        )
    };
    let records = transcript(&[
        queued,
        fork(
            prompt("u-1", "p-2", &json!("Rename it.")),
            json!({ "turnPromptId": "p-1" }),
        ),
        fork(call("02"), json!({ "requestSessionId": "s-1" })),
        fork(
            prompt("u-3", "p-2", &json!("Test it.")),
            json!({ "timestamp": "2026-11-02T17:00:30.000Z", "turnPromptId": "p-2" }),
        ),
        fork(call("32"), json!({ "uuid": "u-4", "requestId": "req_2" })),
    ]);
    // The prompt's copy names no original, and a session row without one would win.
    assert_eq!(
        records[1..3].iter().map(outcome).collect::<Vec<_>>(),
        [
            RecordOutcome::Skipped(super::FORK_COPY),
            RecordOutcome::KnownCopy(super::FORK_COPY)
        ]
    );
    let rows = rows(&records);
    let [session] = sessions(&rows)[..] else {
        panic!("one session: {rows:?}");
    };
    assert_eq!(
        (
            &session.native_id,
            session.parent_session_id,
            session.relation
        ),
        (
            &native("s-fork"),
            Some(session_id(&native("s-1"))),
            Some(Relation::Fork)
        )
    );
    assert_eq!(
        messages(&rows)
            .iter()
            .map(|message| message.native_id.clone())
            .collect::<Vec<_>>(),
        [native("u-3"), native("u-4")]
    );
    assert_eq!(calls(&rows).len(), 1);
    assert_eq!(turns(&rows).len(), 1);
}

// The parent's own line keeps the field a fork copies.
#[test]
fn a_forked_sessions_copied_lines_keep_no_extra_fields() {
    let original = [
        prompt("u-1", "p-1", &json!("Rename the helper.")),
        line(
            "system",
            "u-3",
            3,
            json!({ "subtype": "compact_boundary", "compactMetadata": { "trigger": "manual" },
                "brandNew": 1 }),
        ),
    ];
    let copied = transcript(&s_fork_copies(&original));
    assert!(
        transcript(&original)
            .iter()
            .any(|record| extra_paths(record).contains(&"brandNew".to_owned())),
        "the original keeps it"
    );
    assert_eq!(
        copied.iter().map(extra_paths).collect::<Vec<_>>(),
        [Vec::<String>::new(), Vec::new()]
    );
}

// A fork copies every line but a request replay record, which no fork's file holds, and the running
// total, which each session writes of its own.
#[test]
fn a_fork_copy_of_each_read_kind_writes_only_the_forks_session() {
    let read_kinds = super::ReadKind::ALL.into_iter().filter(|kind| {
        !matches!(
            kind,
            super::ReadKind::ApiRequest
                | super::ReadKind::ApiRequestBlob
                | super::ReadKind::ApiRequestShape
                | super::ReadKind::CostState
        )
    });
    for kind in read_kinds.map(super::ReadKind::as_str) {
        let (line_type, fields) = match kind.split_once('/') {
            Some(("system", subtype)) => ("system", json!({ "subtype": subtype })),
            Some((line_type, attachment)) => {
                (line_type, json!({ "attachment": { "type": attachment } }))
            }
            None => (kind, json!({})),
        };
        let copies = transcript(&s_fork_copies(&[line(line_type, "u-1", 1, fields)]));
        assert_eq!(
            copies.iter().map(outcome).collect::<Vec<_>>(),
            [RecordOutcome::KnownCopy(super::FORK_COPY)],
            "{kind}"
        );
        let copy_rows = rows(&copies);
        let [CoreRow::Session(fork)] = &copy_rows[..] else {
            panic!("{kind} writes only the fork's session: {copy_rows:?}");
        };
        assert_eq!(fork.native_id, native("s-fork"), "{kind}");
    }
}

// Claude Code's fork copies its parent's `attachment` lines too, which this reader doesn't read,
// so a fork can start with one.
#[test]
fn a_fork_whose_first_copy_is_an_attachment_gets_its_session_from_the_next_copy() {
    let lines = [
        line(
            "attachment",
            "u-1",
            1,
            json!({ "attachment": { "type": "hook_success", "hookEvent": "Stop" } }),
        ),
        prompt("u-2", "p-1", &json!("Rename the helper.")),
    ];
    let rows = rows(&transcript(&s_fork_copies(&lines)));
    let [fork] = &sessions(&rows)[..] else {
        panic!("one session");
    };
    assert_eq!(fork.native_id, native("s-fork"));
    assert_eq!(fork.parent_session_id, Some(session_id(&native("s-1"))));
    assert_eq!(fork.relation, Some(Relation::Fork));
}

#[test]
fn a_cut_response_and_a_cut_notice_carry_their_marks() {
    let mut empty = usage(3, 17, 0, 0, 0);
    empty["iterations"] = json!([]);
    let lines = [
        answer("u-1", "req_1", Some("tool_use"), &empty),
        line("assistant", "u-2", 2, json!({ "isApiErrorMessage": true, "streamCutCause": "stale_connection", "message": { "model": "<synthetic>", "role": "assistant", "content": [], "usage": usage(0, 0, 0, 0, 0) } })),
        // A whole response whose first line holds the empty placeholder is no cut.
        answer("u-3", "req_2", None, &empty),
        answer("u-4", "req_2", Some("end_turn"), &usage(3, 17, 0, 0, 0)),
    ]
    .map(String::from);
    let rows = rows(&transcript(&lines));
    let is_marked = |attributes: &BTreeMap<String, String>| {
        attributes.contains_key(super::transcript::EMPTY_ITERATIONS)
    };
    let marked_ends: Vec<_> = ends(&rows)
        .iter()
        .filter(|end| is_marked(&end.header.attributes))
        .map(|end| end.header.event_id)
        .collect();
    assert_eq!(marked_ends, [call_id(&native("req_1")).into()]);
    assert!(
        calls(&rows)
            .iter()
            .all(|call| !is_marked(&call.header.attributes)),
        "only a stop line's iterations are final, so the end fact carries the mark"
    );
    let cut = messages(&rows)
        .into_iter()
        .find(|message| message.native_id == native("u-2"))
        .expect("the notice");
    assert_eq!(
        cut.header
            .attributes
            .get(super::transcript::STREAM_CUT_CAUSE)
            .map(String::as_str),
        Some("stale_connection")
    );
    assert_eq!(cut.role, MessageRole::Assistant);
}

#[test]
fn an_otel_compaction_call_owns_its_call_row_and_every_api_request_writes_a_facet() {
    let event = |request: &str, source: &str| {
        log_record(
            OTEL,
            "",
            &[
                ("event.name", "api_request"),
                ("session.id", "s-1"),
                ("prompt.id", "p-1"),
                ("request_id", request),
                ("model", "claude-opus-5-5"),
                ("input_tokens", "20"),
                ("output_tokens", "800"),
                ("cache_read_tokens", "14000"),
                ("cache_creation_tokens", "300"),
                ("cache_creation_1h_tokens", "100"),
                ("cost_usd", "0.0012"),
                ("duration_ms", "9000"),
                ("ttft_ms", "1200"),
                ("query_source", source),
                ("speed", "normal"),
                ("effort", "xhigh"),
            ],
            received(),
        )
    };
    // Without `event.name`, the record's own name says what the event is.
    let mut named_by_record = event("req_r", "repl_main_thread");
    if let RawSignal::Log(log) = &mut named_by_record.signal {
        log.attributes.remove("event.name");
        log.event_name = "claude_code.api_request".to_owned();
    }
    let rows = rows(&[
        event("req_c", "compact"),
        event("req_m", "repl_main_thread"),
        named_by_record,
    ]);
    let [call] = calls(&rows)[..] else {
        panic!("one call row, the compaction's");
    };
    assert_eq!(call.request_id, native("req_c"));
    assert_eq!(
        call.tokens,
        TokenBuckets {
            input_uncached: Some(20),
            cache_read: Some(14_000),
            cache_write_5m: Some(200),
            cache_write_1h: Some(100),
            output: Some(800),
        }
    );
    assert_eq!(call.step.turn_id, Some(turn_id(&native("p-1"))));
    assert_eq!(effort(call.reasoning_effort.as_ref()), Some("xhigh"));
    // The one event is sent once the request ended, so it closes the call.
    assert_eq!(
        (call.step.start_time, call.step.end_time, call.step.status),
        (
            received() - chrono::TimeDelta::seconds(9),
            Some(received()),
            StepStatus::Ok
        )
    );
    let facets: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::LlmCallOtel(facet) => Some((
                facet.header.event_id,
                facet.cost_reported_nano_usd,
                facet.duration_ms,
                facet.ttft_ms,
                facet.requested_speed,
                effort(facet.reasoning_effort.as_ref()),
            )),
            _ => None,
        })
        .collect();
    let facet = |request: &str| {
        (
            call_id(&native(request)).into(),
            Some(1_200_000),
            Some(9_000),
            Some(1_200),
            Some(Speed::Standard),
            Some("xhigh"),
        )
    };
    assert_eq!(facets, [facet("req_c"), facet("req_m"), facet("req_r")]);
    let fast = |speed: &str| {
        let mut request = event("req_f", "repl_main_thread");
        if let RawSignal::Log(log) = &mut request.signal {
            log.attributes.insert("speed".to_owned(), speed.to_owned());
        }
        super::records::rows(&[request])
            .iter()
            .find_map(|row| match row {
                CoreRow::LlmCallOtel(facet) => Some(facet.requested_speed),
                _ => None,
            })
    };
    assert_eq!(
        ["fast", "turbo"].map(fast),
        [Some(Some(Speed::Fast)), Some(None)]
    );
}

/// The name of a call's reasoning effort.
fn effort(effort: Option<&ReasoningEffort>) -> Option<&str> {
    effort.map(ReasoningEffort::as_str)
}

#[test]
fn a_call_keeps_its_effort_and_a_stop_lines_thinking_tokens_as_a_part_of_its_output() {
    // A call's first line is the row that stays, so the stop line's end fact holds the count too.
    let counts = |stop_reason: Option<&str>, details: Value| {
        let mut usage = usage(10, 50, 0, 0, 0);
        merge(&mut usage, details);
        let mut line: Value =
            serde_json::from_str(&answer("a-1", "req_a", stop_reason, &usage)).expect("JSON");
        merge(
            &mut line,
            json!({ "effort": "high", "perTurnEffort": "low" }),
        );
        let line = line.to_string();
        let rows = rows(&transcript(&[line]));
        let [call] = calls(&rows)[..] else {
            panic!("one call: {rows:?}");
        };
        let ended: Vec<_> = ends(&rows).iter().map(|end| end.output_reasoning).collect();
        assert_eq!(
            ended,
            Vec::from_iter(stop_reason.map(|_| call.output_reasoning))
        );
        (
            effort(call.reasoning_effort.as_ref()).map(str::to_owned),
            call.tokens.output,
            call.output_reasoning,
        )
    };
    let high = Some("high".to_owned());
    let thinking = |tokens: u64| json!({ "output_tokens_details": { "thinking_tokens": tokens } });
    assert_eq!(
        counts(Some("end_turn"), thinking(40)),
        (high.clone(), Some(50), Some(40))
    );
    // A line written before the response ended holds a placeholder count, and so does the stop
    // line of a cut reply.
    assert_eq!(counts(None, thinking(40)), (high.clone(), None, None));
    let mut cut = thinking(0);
    merge(&mut cut, json!({ "iterations": [] }));
    assert_eq!(counts(Some("end_turn"), cut), (high, Some(50), None));
}

/// The facet and call rows of an `api_request` event with `attributes` on top of its session's.
fn api_request(attributes: &[(&str, &str)]) -> Vec<CoreRow> {
    let session = [("event.name", "api_request"), ("session.id", "s-1")];
    let attributes: Vec<_> = session.iter().chain(attributes).copied().collect();
    rows(&[log_record(OTEL, "", &attributes, received())])
}

#[test]
fn an_api_request_without_a_request_id_is_keyed_on_its_event() {
    let event = |sequence: &'static str, source: &'static str| {
        api_request(&[
            ("event.timestamp", "2026-12-23T00:00:00.000Z"),
            ("event.sequence", sequence),
            ("query_source", source),
            ("cost_usd", "0.5"),
        ])
    };
    let key = |sequence: &str| {
        EventId::<LlmCallRow>::derive(
            owner(),
            &[
                &native("s-1"),
                &native("2026-12-23T00:00:00.000Z"),
                &native(sequence),
            ],
        )
    };
    for sequence in ["7", "8"] {
        let rows = event(sequence, "repl_main_thread");
        let [CoreRow::LlmCallOtel(facet)] = &rows[..] else {
            panic!("one facet: {rows:?}");
        };
        assert_eq!(facet.header.event_id, key(sequence).into());
        assert_eq!(facet.cost_reported_nano_usd, Some(500_000_000));
        // Its reply's transcript line counts too, under a key of its own.
        assert!(
            facet
                .header
                .attributes
                .contains_key(CLAUDE_CODE_UNKEYED_CALL_ATTRIBUTE)
        );
    }
    // A compaction's facet and call still share one id.
    let rows = event("9", "compact");
    let [CoreRow::LlmCall(call), CoreRow::LlmCallOtel(facet)] = &rows[..] else {
        panic!("a call and its facet: {rows:?}");
    };
    assert_eq!(
        (facet.header.event_id, call.header.event_id),
        (key("9").into(), key("9").into())
    );
    assert_eq!(facet.header.attributes, BTreeMap::new());
    assert_eq!(call.request_id, native("2026-12-23T00:00:00.000Z"));

    // An event with neither names nothing to key a row on.
    let unkeyed = [("event.name", "api_request"), ("session.id", "s-1")];
    assert_eq!(
        outcome(&log_record(OTEL, "", &unkeyed, received())),
        RecordOutcome::Unmapped
    );
}

#[test]
fn a_bad_cache_split_cannot_hide_an_impossible_count_in_telemetry() {
    for bad in ["-1", "1.5", "18446744073709551615"] {
        let mapped = api_request(&[
            ("request_id", "req_1"),
            ("cache_creation_5m_tokens", bad),
            ("cache_creation_1h_tokens", "1"),
            ("output_tokens", "3"),
        ]);
        assert!(
            mapped
                .iter()
                .any(|row| matches!(row, CoreRow::UncountedRecord(missed)
            if missed.reason == UncountedReason::ImplausibleTokens)),
            "{bad}"
        );
    }
    let mapped = api_request(&[("request_id", "req_1"), ("output_tokens", "3.0")]);
    assert!(matches!(&mapped[..], [CoreRow::LlmCallOtel(row)] if row.check.output == Some(3)));
}

#[test]
fn an_api_request_with_a_count_its_model_cant_have_keeps_its_facet_without_tokens() {
    let rows = api_request(&[
        ("request_id", "req_1"),
        ("model", "claude-opus-5-5"),
        ("input_tokens", "3"),
        ("output_tokens", "90000000000"),
        ("duration_ms", "1200"),
    ]);
    let [
        CoreRow::LlmCallOtel(facet),
        CoreRow::UncountedRecord(uncounted),
    ] = &rows[..]
    else {
        panic!("a facet and why its tokens don't count: {rows:?}");
    };
    assert_eq!(facet.duration_ms, Some(1_200));
    assert_eq!(
        (facet.check.input_uncached, facet.check.output),
        (None, None)
    );
    assert_eq!(uncounted.reason, UncountedReason::ImplausibleTokens);
}

#[test]
fn a_reply_that_ended_early_keeps_its_status_and_its_calls_key() {
    let facet = |status: &[(&str, &str)]| {
        let mut attributes = vec![("request_id", "req_a")];
        attributes.extend(status);
        let rows = api_request(&attributes);
        let [CoreRow::LlmCallOtel(facet)] = &rows[..] else {
            panic!("one facet: {rows:?}");
        };
        // The transcript writes the same call's lines, so the key can't change.
        assert_eq!(facet.header.event_id, call_id(&native("req_a")).into());
        facet
            .header
            .attributes
            .get(CLAUDE_CODE_REQUEST_STATUS_ATTRIBUTE)
            .cloned()
    };
    for (status, stored) in [("failed", "error"), ("cancelled", "cancelled")] {
        assert_eq!(
            facet(&[("request_status", status)]).as_deref(),
            Some(stored)
        );
    }
    assert_eq!(facet(&[]), None);
}

#[test]
fn every_try_of_a_retried_call_keeps_its_own_cost_and_status() {
    let tries = [
        &[("cost_usd", "0.1"), ("request_status", "failed")][..],
        &[
            ("cost_usd", "0.2"),
            ("request_status", "cancelled"),
            ("request_id", "req_a"),
        ],
        &[("cost_usd", "0.4"), ("request_id", "req_b")],
    ];
    let events: Vec<_> = tries
        .iter()
        .zip(["7", "8", "9"])
        .map(|(attributes, sequence)| {
            let mut event = vec![
                ("event.name", "api_request"),
                ("session.id", "s-1"),
                ("prompt.id", "prompt-1"),
                ("event.timestamp", "2026-12-23T00:00:00.000Z"),
                ("event.sequence", sequence),
            ];
            event.extend(*attributes);
            log_record(OTEL, "", &event, received())
        })
        .collect();
    let facets: Vec<_> = rows(&events)
        .into_iter()
        .filter_map(|row| match row {
            CoreRow::LlmCallOtel(facet) => Some(facet),
            _ => None,
        })
        .collect();
    let ids: BTreeSet<_> = facets.iter().map(|facet| facet.header.event_id).collect();
    assert_eq!(ids.len(), 3, "a try takes no other's row");
    let kept: Vec<_> = facets
        .iter()
        .map(|facet| {
            let status = facet
                .header
                .attributes
                .get(CLAUDE_CODE_REQUEST_STATUS_ATTRIBUTE);
            (facet.cost_reported_nano_usd, status.map(String::as_str))
        })
        .collect();
    assert_eq!(
        kept,
        [
            (Some(100_000_000), Some("error")),
            (Some(200_000_000), Some("cancelled")),
            (Some(400_000_000), None),
        ]
    );
}

#[test]
fn a_compactions_call_ends_as_its_request_did() {
    for (attributes, expected) in [
        (&[][..], StepStatus::Ok),
        (&[("request_status", "failed")], StepStatus::Error),
        (&[("request_status", "cancelled")], StepStatus::Cancelled),
        (&[("request_status", "paused")], StepStatus::Unknown),
    ] {
        let mut attributes = attributes.to_vec();
        attributes.extend([("request_id", "req_c"), ("query_source", "compact")]);
        let rows = api_request(&attributes);
        assert_eq!(calls(&rows)[0].step.status, expected);
    }
}

#[test]
fn a_compaction_records_only_the_speed_its_request_asked_for() {
    for (speed, expected) in [
        (Some("normal"), Some(Speed::Standard)),
        (Some("fast"), Some(Speed::Fast)),
        (None, None),
        (Some("turbo"), None),
    ] {
        let mut attributes = vec![
            ("event.name", "api_request"),
            ("session.id", "s-1"),
            ("request_id", "req_c"),
            ("query_source", "compact"),
        ];
        if let Some(speed) = speed {
            attributes.push(("speed", speed));
        }
        let rows = rows(&[log_record(OTEL, "", &attributes, received())]);
        let [call] = calls(&rows)[..] else {
            panic!("one compaction call for {speed:?}");
        };
        assert_eq!(
            (call.requested_speed, call.speed),
            (expected, None),
            "{speed:?}"
        );
    }
}

#[test]
fn a_failure_a_transcript_line_records_is_a_copy_and_a_failed_compaction_a_gap() {
    let event = |name: &str, attribute: Option<(&str, &str)>| {
        let attributes: Vec<(&str, &str)> = [
            ("event.name", name),
            ("session.id", "s-1"),
            ("client_request_id", "client-1"),
        ]
        .into_iter()
        .chain(attribute)
        .collect();
        log_record(OTEL, "", &attributes, received())
    };
    let copy = RecordOutcome::Skipped(TRANSCRIPT_COPY);
    let retried = RecordOutcome::Skipped(RETRIES_EXHAUSTED_COPY);
    let gap = RecordOutcome::Unmapped;
    let source = |query_source| Some(("query_source", query_source));
    let cases = [
        // Main and subagent calls write transcript lines, which own their failures.
        (event("api_error", source("repl_main_thread")), copy),
        (
            event("api_error", source("repl_main_thread:outputStyle:custom")),
            copy,
        ),
        (event("api_error", source("sdk")), copy),
        (event("api_error", source("agent:custom")), copy),
        (event("api_error", source("hook_agent")), copy),
        // The `api_error` sent just before it holds the failure.
        (event("api_retries_exhausted", source("sdk")), retried),
        (
            event("api_retries_exhausted", source("hook_prompt")),
            retried,
        ),
        (event("api_retries_exhausted", None), retried),
        // A failed compaction writes no `compact_boundary` line.
        (event("compaction", Some(("success", "true"))), copy),
        (event("compaction", Some(("success", "false"))), gap),
        (event("compaction", None), gap),
    ];
    let normalizers = harness_normalizers();
    for (record, expected) in &cases {
        assert_eq!(outcome(record), *expected, "{record:?}");
        assert!(
            test_util::rows(&normalizers, record).is_empty(),
            "{record:?}"
        );
    }
}

#[test]
fn a_failure_only_otel_records_writes_its_error_with_a_fingerprint_and_template() {
    let event = |source: Option<&str>, ids: &[(&'static str, &'static str)]| {
        let attributes: Vec<(&str, &str)> = [
            ("event.name", "api_error"),
            ("prompt.id", "p-1"),
            ("status_code", "429"),
            ("error", "Rate limited after 3 tries"),
            ("speed", "fast"),
        ]
        .into_iter()
        .chain(ids.iter().copied())
        .chain(source.map(|source| ("query_source", source)))
        .collect();
        log_record(OTEL, "", &attributes, received())
    };
    let ids = [
        ("session.id", "s-1"),
        ("client_request_id", "client-1"),
        ("request_id", "req_1"),
    ];
    for source in [Some("hook_prompt"), Some("compact"), None] {
        let record = event(source, &ids);
        assert_eq!(outcome(&record), RecordOutcome::Mapped, "{source:?}");
        let rows = rows(&[record]);
        let [CoreRow::Error(error), CoreRow::ContentErrors(content)] = rows.as_slice() else {
            panic!("an error and its template, got {rows:?}");
        };
        let template = "Rate limited after <num> tries";
        assert_eq!(
            error.header.event_id,
            EventId::derive_in(CoreTable::Error, owner(), &[&native("client-1")])
        );
        assert_eq!(
            (
                error.turn_id,
                error.llm_call_id,
                error.http_status,
                error.requested_speed,
                error.class.as_ref(),
            ),
            (
                Some(turn_id(&native("p-1"))),
                Some(call_id(&native("req_1"))),
                Some(429),
                Some(Speed::Fast),
                None
            )
        );
        assert_eq!(
            error.error_fingerprint,
            Some(error.fingerprint(&HarnessKind::ClaudeCode, Some(template)))
        );
        assert_eq!(
            (content.header.event_id, &*content.message_template),
            (error.header.event_id, template)
        );
    }
    // Keyed on the request id when the event names no attempt id; with neither, a gap.
    let by_request = rows(&[event(None, &[ids[0], ids[2]])]);
    assert_eq!(
        by_request.first().map(|row| row.header().event_id),
        Some(EventId::derive_in(
            CoreTable::Error,
            owner(),
            &[&native("req_1")]
        ))
    );
    assert_eq!(outcome(&event(None, &[ids[0]])), RecordOutcome::Unmapped);
}

#[test]
fn a_facet_names_its_account_only_when_its_event_does() {
    let account = |account_uuid: Option<&str>| {
        let mut attributes = vec![
            ("event.name", "api_request"),
            ("session.id", "s-1"),
            ("request_id", "req_a"),
        ];
        attributes.extend(account_uuid.map(|uuid| ("user.account_uuid", uuid)));
        let rows = rows(&[log_record(OTEL, "", &attributes, received())]);
        let [CoreRow::LlmCallOtel(facet)] = &rows[..] else {
            panic!("one facet: {rows:?}");
        };
        facet.account.clone()
    };
    // An OAuth login's events carry the account; an API key's carry none.
    let oauth = "00000000-0000-4000-8000-000000000001";
    assert_eq!(account(Some(oauth)).as_deref(), Some(oauth));
    assert_eq!(account(None), None);
    // An empty attribute names no account.
    assert_eq!(account(Some("")), None);
}

#[test]
fn a_session_starts_on_its_first_lines_branch_and_records_each_branch_once() {
    let on = |uuid: &str, second: u32, branch: &str| {
        let fields =
            json!({ "gitBranch": branch, "message": { "role": "user", "content": "Hi." } });
        line("user", uuid, second, fields)
    };
    let lines = [
        on("u-1", 1, "main"),
        on("u-2", 2, "main"),
        on("u-3", 3, "fix/parser"),
        on("u-4", 4, "main"),
    ]
    .map(String::from);
    let rows = rows(&transcript(&lines));
    let starts: Vec<Option<&str>> = sessions(&rows)
        .iter()
        .map(|session| session.git_branch.as_deref())
        .collect();
    assert_eq!(starts, [Some("main")]);
    let branches: Vec<_> = of(&rows, |row| match row {
        CoreRow::SessionEvent(event) => Some(&**event),
        _ => None,
    })
    .iter()
    .map(|event| (event.kind.as_str(), event.title.as_deref(), event.header.ts))
    .collect();
    let at = |second| {
        Utc.with_ymd_and_hms(2026, 11, 2, 17, 0, second)
            .single()
            .expect("a valid time")
    };
    assert_eq!(
        branches,
        [
            ("git_branch", Some("main"), at(1)),
            ("git_branch", Some("fix/parser"), at(3)),
        ]
    );
}

#[test]
fn a_forks_branch_events_come_from_its_own_lines_not_the_history_it_copied() {
    // A copy of the parent's line on `main`, then the fork's own line on `feat/x`.
    let copied = json!({
        "sessionId": "s-fork", "gitBranch": "main",
        "forkedFrom": { "sessionId": "s-1", "messageUuid": "u-1" },
        "message": { "role": "user", "content": "Hi." },
    });
    let own = json!({
        "sessionId": "s-fork", "gitBranch": "feat/x",
        "message": { "role": "user", "content": "Go on." },
    });
    let lines = [line("user", "c-1", 1, copied), line("user", "u-2", 2, own)];
    let copy_rows = rows(&transcript(&lines[..1]));
    assert!(
        matches!(&copy_rows[..], [CoreRow::Session(_)]),
        "only the fork's session: {copy_rows:?}"
    );
    let rows = rows(&transcript(&lines));
    let branches: Vec<_> = of(&rows, |row| match row {
        CoreRow::SessionEvent(event) => Some(&**event),
        _ => None,
    })
    .iter()
    .map(|event| (event.kind.as_str(), event.title.as_deref()))
    .collect();
    assert_eq!(branches, [("git_branch", Some("feat/x"))]);
}

#[test]
fn a_facet_keeps_its_email_and_its_senders_person_as_written() {
    let attributes = [
        ("event.name", "api_request"),
        ("session.id", "s-1"),
        ("request_id", "req_a"),
        ("user.email", "someone@example.com"),
    ];
    let mut record = log_record(OTEL, "", &attributes, received());
    record
        .resource
        .insert(envelope::PERSON.to_owned(), "person-1".to_owned());
    let rows = rows(&[record]);
    let [CoreRow::LlmCallOtel(facet)] = &rows[..] else {
        panic!("one facet: {rows:?}");
    };
    assert_eq!(
        (facet.user_email.as_deref(), facet.person.as_deref()),
        (Some("someone@example.com"), Some("person-1"))
    );
}

#[test]
fn a_facet_keeps_its_logins_organization_and_its_install() {
    let facet = |organization: Option<&str>, user: &str| {
        let attributes = [
            ("event.name", "api_request"),
            ("session.id", "s-1"),
            ("request_id", "req_a"),
            ("user.id", user),
        ];
        let organization = organization.map(|id| ("organization.id", id));
        let attributes: Vec<_> = attributes.into_iter().chain(organization).collect();
        let rows = rows(&[log_record(OTEL, "", &attributes, received())]);
        let [CoreRow::LlmCallOtel(facet)] = &rows[..] else {
            panic!("one facet: {rows:?}");
        };
        (
            facet.claude_code_organization_id.clone(),
            facet.claude_code_user_id.clone(),
        )
    };
    assert_eq!(
        facet(Some("organization-1"), "install-1"),
        (Some("organization-1".into()), Some("install-1".into()))
    );
    assert_eq!(facet(None, "install-1"), (None, Some("install-1".into())));
    // An empty id names nothing, so it never makes an install of a record.
    assert_eq!(facet(Some(""), ""), (None, None));
}

#[test]
fn a_facet_keeps_each_attribution_as_written() {
    let attributes = [
        ("event.name", "api_request"),
        ("session.id", "s-1"),
        ("request_id", "req_a"),
        ("skill.name", "review"),
        ("mcp_server.name", "custom"),
        ("mcp_tool.name", "get_issue"),
        ("agent.name", "Explore"),
        ("plugin.name", "third-party"),
    ];
    let rows = rows(&[log_record(OTEL, "", &attributes, received())]);
    let [CoreRow::LlmCallOtel(facet)] = &rows[..] else {
        panic!("one facet: {rows:?}");
    };
    assert_eq!(
        [
            facet.claude_code_attribution.skill.as_deref(),
            facet.claude_code_attribution.mcp_server.as_deref(),
            facet.claude_code_attribution.mcp_tool.as_deref(),
            facet
                .claude_code_attribution
                .agent
                .as_ref()
                .map(scry_schema::AgentType::as_str),
            facet.claude_code_attribution.plugin.as_deref(),
        ],
        [
            Some("review"),
            Some("custom"),
            Some("get_issue"),
            Some("Explore"),
            Some("third-party")
        ]
    );
}

#[test]
fn a_facet_keeps_no_subagent_type_for_an_empty_agent_name() {
    let attributes = [
        ("event.name", "api_request"),
        ("session.id", "s-1"),
        ("request_id", "req_a"),
        ("agent.name", ""),
    ];
    let rows = rows(&[log_record(OTEL, "", &attributes, received())]);
    let [CoreRow::LlmCallOtel(facet)] = &rows[..] else {
        panic!("one facet: {rows:?}");
    };
    assert_eq!(facet.claude_code_attribution.agent, None);
}

/// The one `core_claude_code_span` row `record` maps to.
fn span_row(record: RawRecord) -> scry_schema::ClaudeCodeSpanRow {
    match rows(&[record]).as_slice() {
        [CoreRow::ClaudeCodeSpan(row)] => (**row).clone(),
        other => panic!("one span row, got {other:?}"),
    }
}

#[test]
fn a_calls_llm_request_span_names_the_call_and_its_provider() {
    // From 2.1.347 `gen_ai.response.id` is the message's id; before, a copy of `request_id`.
    let attributes = [
        ("request_id", "req_a"),
        ("gen_ai.response.id", "msg_a"),
        ("session.id", "s-1"),
        ("gen_ai.conversation.id", "s-1"),
        ("gen_ai.provider.name", "aws.bedrock"),
        ("gen_ai.system", "anthropic"),
    ];
    let row = span_row(span("claude_code.llm_request", &attributes));
    assert_eq!(row.kind, scry_schema::ClaudeCodeSpanKind::LlmRequest);
    assert_eq!(row.step_event_id, Some(call_id(&native("req_a")).into()));
    assert_eq!(row.session_id, session_id(&native("s-1")));
    assert_eq!(
        row.provider.as_ref().map(scry_schema::Provider::as_str),
        Some("aws.bedrock")
    );
    assert_eq!(
        (row.span_id.as_str(), row.start_time, row.end_time),
        (
            "b7ad6b7169203331",
            received(),
            received() + chrono::TimeDelta::milliseconds(1)
        )
    );

    // A request the API gave no id keeps its timing, naming no call.
    let failed = span_row(span("claude_code.llm_request", &attributes[1..]));
    assert_eq!(failed.step_event_id, None);
    assert_eq!(failed.header.event_id, row.header.event_id);
}

#[test]
fn only_a_model_request_span_keeps_its_output_type() {
    for output_type in ["json", "text"] {
        let attributes = [("session.id", "s-1"), ("gen_ai.output.type", output_type)];
        let request = span_row(span("claude_code.llm_request", &attributes));
        assert_eq!(request.header.attributes["gen_ai.output.type"], output_type);
        let tool = span_row(span("claude_code.tool", &attributes));
        assert!(!tool.header.attributes.contains_key("gen_ai.output.type"));
    }
}

#[test]
fn a_span_with_another_trace_or_span_id_gets_its_own_event_id() {
    let with_ids = |trace_id: &str, span_id: &str| {
        let mut record = span("claude_code.tool", &[("session.id", "s-1")]);
        if let RawSignal::Span(span) = &mut record.signal {
            span.trace_id = trace_id.parse().expect("a valid trace id");
            span.span_id = span_id.parse().expect("a valid span id");
        }
        span_row(record).header.event_id
    };
    let (trace, span) = ("0af7651916cd43dd8448eb211c80319c", "b7ad6b7169203331");
    let first = with_ids(trace, span);
    assert_ne!(with_ids(trace, "00f067aa0c902b17"), first);
    assert_ne!(with_ids("4bf92f3577b34da6a3ce929d0e0e4736", span), first);
}

#[test]
fn a_tool_span_names_its_tool_call_and_shell_class_but_not_the_provider() {
    let row = span_row(span(
        "claude_code.tool",
        &[
            ("session.id", "s-1"),
            ("tool_use_id", "toolu_1"),
            ("tool_name", "Bash"),
            ("bash_command_class", "vcs"),
            ("gen_ai.provider.name", "anthropic"),
        ],
    ));
    assert_eq!(row.kind, scry_schema::ClaudeCodeSpanKind::Tool);
    assert_eq!(
        row.step_event_id,
        Some(crate::normalize::tools::tool_call_id(&native("toolu_1")))
    );
    assert_eq!(
        row.bash_command_class
            .as_ref()
            .map(scry_schema::BashCommandClass::as_str),
        Some("vcs")
    );
    assert_eq!(row.provider, None);
}

#[test]
fn a_permission_check_and_an_interaction_keep_their_own_facts_and_name_no_step() {
    let mut check = span(
        "claude_code.tool.blocked_on_user",
        &[
            ("session.id", "s-1"),
            ("decision", "accept"),
            ("source", "config"),
            ("duration_ms", "7"),
        ],
    );
    if let RawSignal::Span(span) = &mut check.signal {
        span.parent_span_id = Some("00f067aa0c902b17".parse().expect("a valid span id"));
    }
    let check = span_row(check);
    assert_eq!(
        (
            check.kind,
            check.step_event_id,
            check
                .parent_span_id
                .as_ref()
                .map(scry_schema::SpanId::as_str),
            check
                .permission_decision
                .as_ref()
                .map(scry_schema::PermissionDecision::as_str),
            check
                .decision_source
                .as_ref()
                .map(scry_schema::DecisionSource::as_str),
        ),
        (
            scry_schema::ClaudeCodeSpanKind::PermissionCheck,
            None,
            Some("00f067aa0c902b17"),
            Some("accept"),
            Some("config"),
        )
    );

    let interaction = span_row(span(
        "claude_code.interaction",
        &[
            ("session.id", "s-1"),
            ("interaction.sequence", "3"),
            ("queued_sends", "1"),
            ("parent.source", "env"),
        ],
    ));
    assert_eq!(
        (
            interaction.kind,
            interaction.step_event_id,
            interaction.interaction_sequence,
            interaction.queued_send_count,
            interaction
                .trace_parent_source
                .as_ref()
                .map(scry_schema::TraceParentSource::as_str),
        ),
        (
            scry_schema::ClaudeCodeSpanKind::Interaction,
            None,
            Some(3),
            Some(1),
            Some("env"),
        )
    );
}

#[test]
fn a_span_with_a_count_that_isnt_a_number_no_session_or_an_unstorable_end_is_malformed() {
    let bad_count = span(
        "claude_code.interaction",
        &[("session.id", "s-1"), ("interaction.sequence", "third")],
    );
    let no_session = span("claude_code.tool", &[("tool_use_id", "toolu_1")]);
    // Past an `i64` of nanoseconds, and past 2262, the last year a `DateTime64(9)` holds.
    let [past_i64, past_2262] = [u64::MAX, 8_000_000_000_000_000_000].map(|duration_ns| {
        let mut record = span("claude_code.tool", &[("session.id", "s-1")]);
        if let RawSignal::Span(span) = &mut record.signal {
            span.duration_ns = duration_ns;
        }
        record
    });
    for record in [bad_count, no_session, past_i64, past_2262] {
        assert_eq!(outcome(&record), RecordOutcome::Malformed);
    }
}

#[test]
fn the_execution_and_hook_spans_are_skipped_as_copies_of_their_events() {
    let session = [("session.id", "s-1")];
    assert_eq!(
        skip_rule(&span("claude_code.tool.execution", &session)),
        Some("tool_result_copy")
    );
    assert_eq!(
        skip_rule(&span("claude_code.hook", &session)),
        Some("hook_complete_copy")
    );
}

#[test]
fn an_otel_only_request_inside_a_subagent_is_in_the_subagents_session() {
    let event = |name: &str, query_source: &str, agent: Option<&str>| {
        let attributes: Vec<(&str, &str)> = [
            ("event.name", name),
            ("session.id", "s-1"),
            ("request_id", "req_w"),
            ("client_request_id", "client-1"),
            ("query_source", query_source),
            ("input_tokens", "3"),
            ("output_tokens", "5"),
        ]
        .into_iter()
        .chain(agent.map(|agent| ("agent_id", agent)))
        .collect();
        log_record(OTEL, "", &attributes, received())
    };
    let (root, subagent) = (session_id(&native("s-1")), session_id(&native("a-1")));
    for (agent, session, parent) in [(None, root, None), (Some("a-1"), subagent, Some(root))] {
        let side_request = rows(&[event("api_request", "web_fetch_apply", agent)]);
        let [CoreRow::LlmCallOtel(facet)] = side_request.as_slice() else {
            panic!("the side request's facet, got {side_request:?}");
        };
        assert_eq!(facet.session_id, session, "{agent:?}");

        let failure = rows(&[event("api_error", "web_fetch_apply", agent)]);
        let [CoreRow::Error(error)] = failure.as_slice() else {
            panic!("the failure's error, got {failure:?}");
        };
        assert_eq!(
            (error.session_id, error.claude_code_agent_id.clone()),
            (session, agent.map(native)),
            "{agent:?}"
        );

        // A compaction's summary call is a step of the subagent's tree.
        let compaction = rows(&[event("api_request", "compact", agent)]);
        let [call] = &calls(&compaction)[..] else {
            panic!("the summary call, got {compaction:?}");
        };
        assert_eq!(
            (
                call.step.session_id,
                call.step.root_session_id,
                call.claude_code_agent_id.clone()
            ),
            (session, parent, agent.map(native)),
            "{agent:?}"
        );
    }
}

#[test]
fn a_subagents_llm_request_span_is_in_the_subagent_its_call_is_in() {
    let line = answered_by(
        "req_a",
        "claude-opus-5-5",
        "claude-opus-5-5",
        json!({ "agentId": "a-1", "isSidechain": true }),
    );
    let span = |conversation: Option<&str>| {
        let mut attributes = vec![
            ("request_id", "req_a"),
            ("session.id", "s-1"),
            ("gen_ai.provider.name", "anthropic"),
        ];
        attributes.extend(conversation.map(|id| ("gen_ai.conversation.id", id)));
        span("claude_code.llm_request", &attributes)
    };
    let mut records = transcript(&[line]);
    records.push(span(Some("a-1")));
    let mapped = rows(&records);
    let call = calls(&mapped)
        .into_iter()
        .find(|call| call.request_id == native("req_a"))
        .expect("the call");
    let span_session = |rows: &[CoreRow]| {
        rows.iter()
            .find_map(|row| match row {
                CoreRow::ClaudeCodeSpan(row) => Some(row.session_id),
                _ => None,
            })
            .expect("the span row")
    };
    assert_eq!(call.step.session_id, session_id(&native("a-1")));
    assert_eq!(span_session(&mapped), call.step.session_id);

    // A teammate's span names no conversation, so its session is `session.id`'s.
    assert_eq!(
        span_session(&rows(&[span(None)])),
        session_id(&native("s-1"))
    );
}

/// A stop line of call `request_id` in session `s-1` that asked for `requested` and that
/// `served` answered, with `fields` on top.
fn answered_by(request_id: &str, requested: &str, served: &str, fields: Value) -> String {
    let mut line_fields = json!({
        "requestId": request_id,
        "requestedModel": requested,
        "message": {
            "id": format!("msg_{request_id}"), "model": served, "role": "assistant",
            "content": [{ "type": "text", "text": "Done." }],
            "stop_reason": "end_turn", "usage": usage(10, 5, 0, 0, 0),
        },
    });
    merge(&mut line_fields, fields);
    line("assistant", &format!("a-{request_id}"), 2, line_fields)
}

/// A `subtype` fallback line from Opus 5.5 to `fallback_model`, with `fields` on top.
fn fallback_line(uuid: &str, subtype: &str, fallback_model: &str, fields: Value) -> String {
    let mut line_fields = json!({
        "subtype": subtype, "level": "warning", "content": "",
        "originalModel": "claude-opus-5-5", "fallbackModel": fallback_model,
    });
    merge(&mut line_fields, fields);
    line("system", uuid, 2, line_fields)
}

/// Each call's (session, root session, requested model, served model).
fn call_models(rows: &[CoreRow]) -> Vec<(SessionId, Option<SessionId>, &str, &str)> {
    fn model(model: Option<&scry_schema::ModelId>) -> &str {
        model.map_or("", scry_schema::ModelId::as_str)
    }
    calls(rows)
        .into_iter()
        .map(|call| {
            (
                call.step.session_id,
                call.step.root_session_id,
                model(call.requested_model.as_ref()),
                model(call.served_model.as_ref()),
            )
        })
        .collect()
}

#[test]
fn each_fallback_line_records_its_turn_scope_and_fallback_model() {
    let (sonnet, opus_5) = ("claude-sonnet-5-5", "claude-opus-5");
    let refusal = "model_refusal_fallback";
    let lines = [
        // An availability fallback lasts the rest of its turn; the retried call names the
        // fallback model as requested and served alike.
        prompt("u-1", "p-1", &json!("Plan it.")),
        fallback_line(
            "f-1",
            "model_fallback",
            sonnet,
            json!({ "trigger": "overloaded" }),
        ),
        answered_by("req_1", sonnet, sonnet, json!({})),
        // A refusal fallback for one response reaches its turn; one for the session, or one
        // that names no scope, the session.
        prompt("u-2", "p-2", &json!("Audit it.")),
        fallback_line("f-2", refusal, opus_5, json!({ "scope": "local" })),
        fallback_line("f-3", refusal, opus_5, json!({ "scope": "session" })),
        fallback_line("f-4", refusal, opus_5, json!({})),
        // A scope that isn't text is ignored, as an absent one is.
        fallback_line("f-7", refusal, opus_5, json!({ "scope": 1 })),
        // Neither a line without a fallback model nor a fork's copy records one.
        fallback_line("f-5", refusal, "", json!({ "fallbackModel": null })),
        fallback_line(
            "f-6",
            refusal,
            opus_5,
            json!({ "forkedFrom": { "sessionId": "s-0", "messageUuid": "f-0" } }),
        ),
    ];
    let rows = rows(&transcript(&lines));
    let fallbacks: BTreeMap<EventId, _> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::ClaudeCodeModelFallback(fallback) => Some((
                fallback.header.event_id,
                (
                    fallback.session_id,
                    fallback.turn_id,
                    fallback.scope,
                    fallback
                        .original_model
                        .as_ref()
                        .map(scry_schema::ModelId::as_str),
                    fallback.fallback_model.as_str(),
                ),
            )),
            _ => None,
        })
        .collect();
    let line_id = |uuid: &str| {
        EventId::derive_in(
            CoreTable::ClaudeCodeModelFallback,
            owner(),
            &[&native(uuid)],
        )
    };
    let in_turn = |prompt: &str, scope, model| {
        (
            session_id(&native("s-1")),
            Some(turn_id(&native(prompt))),
            scope,
            Some("claude-opus-5-5"),
            model,
        )
    };
    assert_eq!(
        fallbacks,
        BTreeMap::from([
            (
                line_id("f-1"),
                in_turn("p-1", ModelFallbackScope::Turn, sonnet)
            ),
            (
                line_id("f-2"),
                in_turn("p-2", ModelFallbackScope::Turn, opus_5)
            ),
            (
                line_id("f-3"),
                in_turn("p-2", ModelFallbackScope::Session, opus_5)
            ),
            (
                line_id("f-4"),
                in_turn("p-2", ModelFallbackScope::Session, opus_5)
            ),
            (
                line_id("f-7"),
                in_turn("p-2", ModelFallbackScope::Session, opus_5)
            ),
        ])
    );
    // Claude Code writes a subtype as text, so a line whose subtype isn't is malformed.
    let odd = transcript(&[line(
        "system",
        "s-9",
        2,
        json!({ "subtype": 7, "level": "info" }),
    )]);
    assert_eq!(outcome(&odd[0]), RecordOutcome::Malformed);
    assert_eq!(
        call_models(&rows),
        [(session_id(&native("s-1")), None, sonnet, sonnet)]
    );
}

#[test]
fn a_model_switch_or_a_subagent_on_another_model_keeps_each_calls_own_models() {
    let (opus, sonnet, haiku, opus_5) = (
        "claude-opus-5-5",
        "claude-sonnet-5-5",
        "claude-haiku-5-5",
        "claude-opus-5",
    );
    // `/model` between two turns writes a command line, never a fallback line.
    let main = [
        prompt("u-1", "p-1", &json!("Plan it.")),
        answered_by("req_1", opus, opus, json!({})),
        line(
            "system",
            "c-1",
            3,
            json!({ "subtype": "local_command", "level": "info", "content": "<command-name>/model</command-name>" }),
        ),
        prompt("u-2", "p-2", &json!("Now build it.")),
        answered_by("req_2", sonnet, sonnet, json!({})),
        fallback_line(
            "f-1",
            "model_refusal_fallback",
            opus_5,
            json!({ "scope": "session" }),
        ),
    ];
    // A later subagent that inherits the session's fallback model, and one defined on Haiku,
    // each in its own file.
    let subagent = |agent: &str, request_id: &str, model: &str| {
        transcript(&[answered_by(
            request_id,
            model,
            model,
            json!({ "agentId": agent, "isSidechain": true }),
        )])
    };
    let mut records = transcript(&main);
    records.extend(subagent("a-1", "req_3", opus_5));
    records.extend(subagent("a-2", "req_4", haiku));
    let rows = rows(&records);

    // The refusal fallback's line is the only one: the switch wrote none.
    let fallbacks: Vec<_> = rows
        .iter()
        .filter(|row| row.table() == CoreTable::ClaudeCodeModelFallback)
        .map(|row| row.header().event_id)
        .collect();
    assert_eq!(
        fallbacks,
        [EventId::derive_in(
            CoreTable::ClaudeCodeModelFallback,
            owner(),
            &[&native("f-1")]
        )]
    );
    let s1 = session_id(&native("s-1"));
    assert_eq!(
        call_models(&rows),
        [
            (s1, None, opus, opus),
            (s1, None, sonnet, sonnet),
            (session_id(&native("a-1")), Some(s1), opus_5, opus_5),
            (session_id(&native("a-2")), Some(s1), haiku, haiku),
        ]
    );
}

#[test]
fn a_server_side_fallback_keeps_each_iterations_own_model() {
    let mut usage = usage(10, 5, 0, 0, 0);
    usage["iterations"] = json!([
        { "type": "message", "model": "claude-opus-5-5", "input_tokens": 10, "output_tokens": 2 },
        { "type": "fallback_message", "model": "claude-opus-5", "input_tokens": 10, "output_tokens": 5 },
    ]);
    let rows = rows(&transcript(&[
        prompt("u-1", "p-1", &json!("Audit it.")),
        answered_by(
            "req_1",
            "claude-opus-5-5",
            "claude-opus-5",
            json!({ "message": {
                "id": "msg_req_1", "model": "claude-opus-5", "role": "assistant",
                "content": [{ "type": "text", "text": "Done." }],
                "stop_reason": "end_turn", "usage": usage,
            } }),
        ),
    ]));
    assert_eq!(
        call_models(&rows),
        [(
            session_id(&native("s-1")),
            None,
            "claude-opus-5-5",
            "claude-opus-5"
        )]
    );
    let iterations: Vec<(u32, Option<&str>, Option<u64>)> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::ClaudeCodeLlmCallIteration(iteration) => Some((
                iteration.iteration,
                iteration.model.as_ref().map(scry_schema::ModelId::as_str),
                iteration.tokens.output,
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        iterations,
        [
            (0, Some("claude-opus-5-5"), Some(2)),
            (1, Some("claude-opus-5"), Some(5))
        ]
    );
}

#[test]
fn hooks_end_turns_and_sessions() {
    let rows = fixture_rows();
    let turn_ends: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::TurnEnd(end) if end.header.stream.as_str() == HOOK => {
                Some((end.turn_id, end.status))
            }
            _ => None,
        })
        .collect();
    let prompt_id = native("f1a7c000-0000-4000-8000-000000000001");
    assert_eq!(turn_ends, [(Some(turn_id(&prompt_id)), StepStatus::Ok)]);
    let failure =
        json!({ "hook_event_name": "StopFailure", "session_id": "s-1", "prompt_id": "p-1" });
    let rows_of_failure = super::records::rows(&[hook(&failure.to_string(), "h-1", received())]);
    let [CoreRow::TurnEnd(failed)] = &rows_of_failure[..] else {
        panic!("one turn end");
    };
    assert_eq!(
        (failed.turn_id, failed.status),
        (Some(turn_id(&native("p-1"))), StepStatus::Error)
    );
    // A replay or a resent run must reproduce the id, so it comes from the run's own id.
    assert_eq!(
        failed.header.event_id,
        EventId::derive_in(
            CoreTable::TurnEnd,
            owner(),
            &[&native("p-1"), &native("h-1")]
        )
    );
    let session_ends: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::SessionEnd(end) => Some((end.session_id, end.reason.clone())),
            _ => None,
        })
        .collect();
    // `SubagentStop` ends the subagent's session, not its parent's.
    assert_eq!(
        session_ends,
        [
            (session_id(&native(AGENT_ID)), None),
            (
                session_id(&native(SESSION_ID)),
                Some("prompt_input_exit".into())
            ),
        ]
    );
}

/// 2.1.312's hook input schema types `agent_id` and `prompt_id` as any text, so an empty one
/// names nothing and leaves the payload well-formed.
#[test]
fn a_hook_with_an_empty_agent_or_prompt_id_still_ends_its_session() {
    let end = json!({
        "hook_event_name": "SessionEnd", "session_id": "s-1", "agent_id": "", "prompt_id": "",
        "reason": "other",
    });
    let record = hook(&end.to_string(), "h-1", received());
    let ends: Vec<_> = rows(std::slice::from_ref(&record))
        .into_iter()
        .filter_map(|row| match row {
            CoreRow::SessionEnd(end) => Some(end.session_id),
            _ => None,
        })
        .collect();
    assert_eq!(ends, [session_id(&native("s-1"))]);
}

#[test]
fn a_session_end_keeps_its_reason_but_not_the_catch_all_other() {
    for (reason, expected) in [
        ("other", None),
        ("prompt_input_exit", Some("prompt_input_exit")),
        ("clear", Some("clear")),
    ] {
        let end = json!({ "hook_event_name": "SessionEnd", "session_id": "s-1", "reason": reason });
        let reasons: Vec<_> = rows(&[hook(&end.to_string(), "h-1", received())])
            .into_iter()
            .filter_map(|row| match row {
                CoreRow::SessionEnd(end) => Some(end.reason),
                _ => None,
            })
            .collect();
        assert_eq!(reasons, [expected.map(Into::into)], "{reason}");
    }
}

#[test]
fn a_turns_latest_end_is_the_same_whichever_surface_arrives_first() {
    let fixture = Fixture::new();
    let lines = transcript(&fixture.main.lines);
    let hooks: Vec<RawRecord> = fixture
        .hooks
        .iter()
        .zip(1..)
        .map(|(payload, run)| hook(&payload.body, &format!("h-{run}"), received()))
        .collect();
    let latest_ends = |records: &[RawRecord]| {
        let mut latest = BTreeMap::new();
        for row in rows(records) {
            if let CoreRow::TurnEnd(end) = row {
                let entry = latest
                    .entry(end.turn_id)
                    .or_insert((end.end_time, end.status));
                *entry = (*entry).max((end.end_time, end.status));
            }
        }
        latest
    };
    let from_transcript = latest_ends(&lines);
    let turns: BTreeSet<_> = turns(&rows(&lines))
        .iter()
        .map(|turn| Some(turn_id(&turn.native_id)))
        .collect();
    assert_eq!(
        from_transcript.keys().copied().collect::<BTreeSet<_>>(),
        turns,
        "the transcript alone ends every turn"
    );
    let lines_first = latest_ends(&[lines.clone(), hooks.clone()].concat());
    let hooks_first = latest_ends(&[hooks, lines].concat());
    assert_eq!(lines_first, hooks_first);
    assert_ne!(
        lines_first, from_transcript,
        "the later Stop hook ends the turn"
    );
}

#[test]
fn each_report_of_a_turns_end_is_a_row_of_its_own() {
    // Two final answers in one loop, at seconds 1 and 3, then two `Stop` runs for its prompt.
    let at = |second| {
        Utc.with_ymd_and_hms(2026, 11, 2, 17, 0, second)
            .single()
            .expect("a valid time")
    };
    let final_answer = |uuid: &str, request_id: &str, second: u32| {
        let line = answer(uuid, request_id, Some("end_turn"), &usage(3, 9, 0, 0, 0));
        let mut answer: Value = serde_json::from_str(&line).expect("JSON");
        answer["timestamp"] = at(second).to_rfc3339().into();
        answer.to_string()
    };
    let lines = transcript(&[
        prompt("u-1", "p-1", &json!("Rename the helper.")),
        final_answer("u-2", "req_1", 1),
        final_answer("u-3", "req_2", 3),
    ]);
    let stop = json!({ "hook_event_name": "Stop", "session_id": "s-1", "prompt_id": "p-1" });
    let turn = Some(turn_id(&native("p-1")));

    // The latest report ends the turn: the transcript's in one case, a Stop run's in the other.
    for (stop_seconds, latest_second) in [([0, 2], 3), ([2, 4], 4)] {
        let hooks =
            stop_seconds.map(|second| hook(&stop.to_string(), &format!("h-{second}"), at(second)));
        let reports: Vec<_> = rows(&[lines.as_slice(), hooks.as_slice()].concat())
            .iter()
            .filter_map(|row| match row {
                CoreRow::TurnEnd(end) => Some((end.header.event_id, end.turn_id, end.end_time)),
                _ => None,
            })
            .collect();
        let ids: BTreeSet<_> = reports.iter().map(|&(id, ..)| id).collect();
        assert_eq!((reports.len(), ids.len()), (4, 4), "one row per report");
        assert!(reports.iter().all(|&(_, of, _)| of == turn), "{reports:?}");
        let latest = reports.iter().map(|&(.., end_time)| end_time).max();
        assert_eq!(
            latest,
            Some(at(latest_second)),
            "Stop runs at {stop_seconds:?}"
        );
    }

    // Runs received in one batch share the agent's time, yet each is a report of its own.
    let batch = ["h-1", "h-2"].map(|run| hook(&stop.to_string(), run, at(4)));
    let ends = rows(&batch)
        .iter()
        .filter(|row| matches!(row, CoreRow::TurnEnd(_)))
        .count();
    assert_eq!(ends, 2);
}

#[test]
fn the_usage_cache_writes_one_sample_per_window() {
    let rows = rows(&[usage_cache(ACCOUNT_UUID)]);
    let samples: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::QuotaSample(sample) => Some((
                sample.window.as_str().to_owned(),
                sample.used_basis_points,
                sample.claude_code_extra_usage_used_cents,
                sample.resets_at.map(|at| at.to_rfc3339()),
                sample.header.ts == sample.fetched_at,
            )),
            _ => None,
        })
        .collect();
    let resets_at = |at: &str| Some(at.to_owned());
    assert_eq!(
        samples,
        [
            ("extra_usage".to_owned(), None, Some(1234), None, true),
            (
                "five_hour".to_owned(),
                Some(4200),
                None,
                resets_at("2026-11-02T20:00:00+00:00"),
                true
            ),
            (
                "seven_day".to_owned(),
                Some(750),
                None,
                resets_at("2026-11-08T00:00:00+00:00"),
                true
            ),
        ]
    );
    let accounts: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::QuotaSample(sample) => Some(sample.account.as_deref()),
            _ => None,
        })
        .collect();
    assert_eq!(accounts, [Some(ACCOUNT_UUID); 3]);

    // An empty id names no account.
    assert!(
        super::records::rows(&[usage_cache("")])
            .iter()
            .all(|row| matches!(
                row,
                CoreRow::QuotaSample(sample) if sample.account.is_none()
            ))
    );

    // A window the server adds is its own window; a figure that isn't a window writes none.
    let with = |name: &str, figure: Value| {
        let mut record = usage_cache(ACCOUNT_UUID);
        let RawSignal::Log(log) = &mut record.signal else {
            panic!("a log record");
        };
        let mut body: Value = serde_json::from_str(&log.body).expect("JSON");
        body["utilization"][name] = figure;
        log.body = body.to_string();
        super::records::rows(&[record])
            .iter()
            .filter_map(|row| match row {
                CoreRow::QuotaSample(sample) => Some(sample.window.as_str().to_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        with("added_window", json!({ "utilization": 3 })),
        ["added_window", "extra_usage", "five_hour", "seven_day"]
    );
    assert_eq!(
        with("spend", json!({ "percent": 3 })),
        ["extra_usage", "five_hour", "seven_day"]
    ); // A name that can't key a row is skipped, never a panic.
    assert_eq!(
        with("a\u{1f}b", json!({ "utilization": 3 })),
        ["extra_usage", "five_hour", "seven_day"]
    );
}

// The shape the usage cache took once an organisation switched extra usage off at its spend
// limit: no counter, and the flags that say why.
#[test]
fn the_usage_caches_extra_usage_flags_say_why_it_is_off() {
    let body = json!({
        "fetchedAtMs": 1_793_638_800_000_i64,
        "accountUuid": ACCOUNT_UUID,
        "utilization": {
            "five_hour": { "utilization": 42, "resets_at": "2026-11-02T20:00:00Z" },
            "extra_usage": {
                "is_enabled": false, "used_credits": null, "monthly_limit": 5000,
                "decimal_places": 2, "currency": "USD", "utilization": null,
                "disabled_reason": "org_level_disabled_until", "spend_limit_reached": true,
                "user_disabled": false, "credits_ever_enabled": true,
            },
        },
    });
    let rows = rows(&[log_record(QUOTA, &body.to_string(), &[], received())]);
    let samples: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::QuotaSample(sample) => Some((
                sample.window.as_str(),
                sample.claude_code_extra_usage_used_cents,
                sample.claude_code_extra_usage_is_enabled,
                sample.claude_code_extra_usage_disabled_reason.as_deref(),
                sample.claude_code_extra_usage_is_spend_limit_reached,
                sample.claude_code_extra_usage_is_user_disabled,
                sample.claude_code_extra_usage_monthly_limit_cents,
                sample.claude_code_extra_usage_currency.as_deref(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        samples,
        [
            (
                "extra_usage",
                None,
                Some(false),
                Some("org_level_disabled_until"),
                Some(true),
                Some(false),
                Some(5000),
                Some("USD"),
            ),
            ("five_hour", None, None, None, None, None, None, None),
        ]
    );
}

#[test]
fn a_status_line_writes_one_sample_per_window_when_it_was_received() {
    let body = |limits: Value| {
        json!({
            "hook_event_name": "StatusLine", "session_id": "s-1", "account_uuid": ACCOUNT_UUID,
            "rate_limits": limits,
        })
        .to_string()
    };
    let limits = json!({
        "five_hour": { "used_percentage": 42.9, "resets_at": 1_793_650_000 },
        "seven_day": { "used_percentage": 7, "resets_at": 1_794_000_000 },
    });
    let samples: Vec<_> = rows(&[hook(&body(limits), "h-1", received())])
        .into_iter()
        .map(|row| match row {
            CoreRow::QuotaSample(sample) => sample,
            row => panic!("another row: {row:?}"),
        })
        .collect();
    let windows: Vec<_> = samples
        .iter()
        .map(|sample| (sample.window.as_str(), sample.used_basis_points))
        .collect();
    assert_eq!(
        windows,
        [("five_hour", Some(4200)), ("seven_day", Some(700))],
        "rounded down"
    );
    for sample in &samples {
        assert_eq!(sample.fetched_at, received());
        assert_eq!(sample.account.as_deref(), Some(ACCOUNT_UUID));
        assert_eq!(
            sample.session_id,
            Some(session_id(&"s-1".parse().expect("an id")))
        );
        assert_eq!(sample.source, scry_schema::QuotaSource::StatusLine);
    }
    assert_eq!(
        samples[0].resets_at.map(|at| at.timestamp()),
        Some(1_793_650_000)
    );
    let none = hook(&body(json!({})), "h-2", received());
    assert_eq!(skip_rule(&none), Some("no_quota_window"));
}

#[test]
fn a_usage_cache_without_a_window_is_skipped_as_no_quota_window() {
    let body = json!({ "fetchedAtMs": 1_793_638_800_000_i64, "utilization": {} });
    let empty = log_record(QUOTA, &body.to_string(), &[], received());
    // The rule's name is a stored key, spelled as Codex spells its rule for the same answer.
    assert_eq!(skip_rule(&empty), Some("no_quota_window"));
}

#[test]
fn a_record_with_a_time_past_what_clickhouse_stores_is_malformed() {
    // A usage-cache snapshot whose fetch time (2286) or reset (2300) is past 2262, the last year
    // a `DateTime64(9)` holds, is malformed; one with both in range maps.
    let snapshot = |fetched_at_ms: i64, resets_at: &str| {
        let body = json!({
            "fetchedAtMs": fetched_at_ms,
            "utilization": { "five_hour": { "utilization": 42, "resets_at": resets_at } },
        });
        outcome(&log_record(QUOTA, &body.to_string(), &[], received()))
    };
    assert_eq!(
        [
            snapshot(1_793_638_800_000, "2026-11-02T20:00:00Z"),
            snapshot(10_000_000_000_000, "2026-11-02T20:00:00Z"),
            snapshot(1_793_638_800_000, "2300-01-01T00:00:00Z"),
        ],
        [
            RecordOutcome::Mapped,
            RecordOutcome::Malformed,
            RecordOutcome::Malformed
        ]
    );

    // A transcript line that maps is malformed once its timestamp is past 2262.
    let fixture = Fixture::new();
    let mapped = fixture
        .main
        .lines
        .iter()
        .find(|line| outcome(&record(TRANSCRIPT, line, 0)) == RecordOutcome::Mapped)
        .expect("a mapped line");
    let mut line: serde_json::Value = serde_json::from_str(mapped).expect("a JSON line");
    line["timestamp"] = json!("2300-01-01T00:00:00Z");
    assert_eq!(
        outcome(&record(TRANSCRIPT, &line.to_string(), 0)),
        RecordOutcome::Malformed
    );
}

#[test]
fn every_fixture_line_maps_is_skipped_by_rule_or_is_a_declared_gap() {
    let fixture = Fixture::new();
    let lines = fixture.main.lines.iter().chain(&fixture.subagent.lines);
    for line in lines {
        let raw = record(TRANSCRIPT, line, 0);
        let counted = outcome(&raw);
        assert!(
            matches!(counted, RecordOutcome::Mapped | RecordOutcome::Skipped(_))
                || is_declared_gap(&raw),
            "{line}: {counted:?}"
        );
    }
    let unknown = line("brand-new-kind", "u-1", 1, json!({}));
    assert_eq!(
        outcome(&record(TRANSCRIPT, &unknown, 0)),
        RecordOutcome::Unmapped
    );
}

#[test]
fn every_attempt_of_the_fixture_carries_its_request_digest() {
    // The retry rule links attempts by it: if Claude Code stops writing it, the fixture
    // regenerated from a new version fails here.
    let rows = fixture_rows();
    let digests: Vec<Option<String>> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::ClaudeCodeApiRequest(attempt) => {
                Some(attempt.request_digest.as_ref().map(ToString::to_string))
            }
            _ => None,
        })
        .collect();
    assert!(!digests.is_empty(), "the fixture writes api-request lines");
    assert!(digests.iter().all(Option::is_some), "{digests:?}");
}

#[test]
fn an_api_request_line_is_an_attempt_that_its_call_names() {
    let request = |speed: Option<&str>| {
        let mut params = json!({ "model": "claude-opus-5-5" });
        if let Some(speed) = speed {
            params["speed"] = speed.into();
        }
        json!({ "type": "api-request", "id": "apireq_1", "sessionId": "s-1", "agentId": "a-1",
            "timestamp": "2026-11-02T17:00:01.000Z", "requestDigest": "digest_1",
            "querySource": "agent:builtin:general-purpose", "params": params, "keep": 0,
            "tail": [] })
        .to_string()
    };
    let attempt = |speed| {
        let rows = rows(&[record(TRANSCRIPT, &request(speed), 40)]);
        let [
            CoreRow::ClaudeCodeApiRequest(attempt),
            CoreRow::ContentClaudeCodeRequests(_),
        ] = &rows[..]
        else {
            panic!("one attempt row: {rows:?}");
        };
        attempt.clone()
    };
    let standard = attempt(None);
    assert_eq!(standard.session_id, session_id(&native("a-1")));
    assert_eq!(standard.agent_id, Some(native("a-1")));
    assert_eq!(standard.source_offset, 40);
    assert_eq!(standard.request_digest, Some(native("digest_1")));
    assert_eq!(
        standard.query_source.as_deref(),
        Some("agent:builtin:general-purpose")
    );
    let speeds = [None, Some("fast"), Some("warp")].map(|speed| attempt(speed).requested_speed);
    assert_eq!(speeds, [Some(Speed::Standard), Some(Speed::Fast), None]);

    let mut call: Value = serde_json::from_str(&answer(
        "u-2",
        "req_1",
        Some("end_turn"),
        &usage(3, 9, 0, 0, 0),
    ))
    .expect("JSON");
    call["requestRef"] = "apireq_1".into();
    let call_rows = rows(&transcript(&[call.to_string()]));
    assert_eq!(
        calls(&call_rows)[0]
            .claude_code_api_request_id
            .map(EventId::from),
        Some(standard.header.event_id)
    );
    let no_offset = log_record(TRANSCRIPT, &request(None), &[], received());
    assert_eq!(outcome(&no_offset), RecordOutcome::Malformed);
}

#[test]
fn an_api_request_line_keeps_its_request_record_as_written() {
    // `params` keeps its key order, number form and a lone surrogate, which a parse would lose.
    let params = r#"{"model":"claude-opus-5-5","max_tokens":32000,"temperature":1.0,"metadata":{"note":"\ud800"}}"#;
    let cache_control = r#"[{"path":["system",0],"value":{"type":"ephemeral"}}]"#;
    let line = format!(
        r#"{{"type":"api-request","id":"apireq_2","sessionId":"s-1","timestamp":"2026-11-02T17:00:02.000Z","requestDigest":"digest_2","base":"apireq_1","keep":2,"tail":["{}","{}"],"shapeHash":"{}","withheld":["thinking"],"params":{params},"cacheControl":{cache_control}}}"#,
        sha256_hash(0xaa),
        sha256_hash(0xbb),
        sha256_hash(0xcc),
    );
    let rows = rows(&[record(TRANSCRIPT, &line, 80)]);
    let [
        CoreRow::ClaudeCodeApiRequest(attempt),
        CoreRow::ContentClaudeCodeRequests(content),
    ] = &rows[..]
    else {
        panic!("an attempt and its settings: {rows:?}");
    };
    assert_eq!(
        attempt.base,
        Some(RequestBase {
            attempt: super::attempt_id(&native("apireq_1")),
            keep: NonZeroU32::new(2).expect("above 0"),
        })
    );
    assert_eq!(*attempt.tail, [sha256_hash(0xaa), sha256_hash(0xbb)]);
    assert_eq!(attempt.shape_hash, Some(sha256_hash(0xcc)));
    assert_eq!(*attempt.withheld, ["thinking".into()]);
    assert_eq!(content.header.event_id, attempt.header.event_id);
    assert_eq!(content.session_id, session_id(&native("s-1")));
    assert_eq!(
        (&*content.params, &*content.cache_control),
        (params, cache_control)
    );
}

#[test]
fn an_api_request_line_without_its_record_or_with_a_bad_hash_is_malformed() {
    let line = |tail: Value, keep: Option<u32>, base: Option<&str>| {
        let mut line = json!({ "type": "api-request", "id": "apireq_1", "sessionId": "s-1",
            "timestamp": "2026-11-02T17:00:01.000Z", "tail": tail });
        if let Some(keep) = keep {
            line["keep"] = keep.into();
        }
        if let Some(base) = base {
            line["base"] = base.into();
        }
        record(TRANSCRIPT, &line.to_string(), 40)
    };
    let valid = sha256_hash(0xaa).to_string();
    for (keep, base) in [(0, None), (3, Some("apireq_0"))] {
        assert_eq!(
            outcome(&line(json!([valid]), Some(keep), base)),
            RecordOutcome::Mapped
        );
    }
    for (tail, keep, base) in [
        (json!([valid, "not-a-hash"]), Some(0), None),
        (json!([valid.to_uppercase()]), Some(0), None),
        (json!([&valid[1..]]), Some(0), None),
        (json!([valid]), None, None),
        // `base` comes with a `keep` above 0, and only then.
        (json!([valid]), Some(3), None),
        (json!([valid]), Some(0), Some("apireq_0")),
    ] {
        assert_eq!(
            outcome(&line(tail.clone(), keep, base)),
            RecordOutcome::Malformed,
            "{tail} {keep:?} {base:?}"
        );
    }
}

#[test]
fn a_blob_or_shape_line_is_a_part_of_its_files_session_with_its_facts_row() {
    let blob = |agent: Option<&str>| {
        let mut line = json!({ "type": "api-request-blob", "sessionId": "s-1",
            "hash": sha256_hash(0xdd).to_string(), "message": { "role": "user", "content": "Rename it." } });
        if let Some(agent) = agent {
            line["agentId"] = agent.into();
        }
        line.to_string()
    };
    let shape = |agent: Option<&str>| {
        let mut line = json!({ "type": "api-request-shape", "sessionId": "s-1",
            "version": "2.1.325", "timestamp": "2026-11-02T17:00:03.000Z",
            "shapeHash": sha256_hash(0xee).to_string(), "shape": { "tools": [] } });
        if let Some(agent) = agent {
            line["agentId"] = agent.into();
        }
        line.to_string()
    };
    let cases = [
        (
            blob(None),
            "s-1",
            ClaudeCodeRequestPartKind::Blob,
            0xdd,
            received(),
        ),
        (
            blob(Some("a-1")),
            "a-1",
            ClaudeCodeRequestPartKind::Blob,
            0xdd,
            received(),
        ),
        (
            shape(None),
            "s-1",
            ClaudeCodeRequestPartKind::Shape,
            0xee,
            time(3),
        ),
        (
            shape(Some("a-1")),
            "a-1",
            ClaudeCodeRequestPartKind::Shape,
            0xee,
            time(3),
        ),
    ];
    for (line, session, kind, byte, ts) in cases {
        let rows = rows(&[record(TRANSCRIPT, &line, 0)]);
        let [
            CoreRow::ClaudeCodeRequestPart(facts),
            CoreRow::ContentClaudeCodeRequestParts(part),
        ] = &rows[..]
        else {
            panic!("a part's facts and content rows: {rows:?}");
        };
        let hash = sha256_hash(byte).to_string();
        let id = EventId::derive_in(
            CoreTable::ContentClaudeCodeRequestParts,
            owner(),
            &[&native(session), &native(kind.as_str()), &native(&hash)],
        );
        assert_eq!(part.header.event_id, id, "{line}");
        assert_eq!(part.header.ts, ts, "{line}");
        assert_eq!(part.session_id, session_id(&native(session)), "{line}");
        assert_eq!(facts.kind, kind, "{line}");
        assert_eq!(facts.hash.to_string(), hash, "{line}");
        let body: Value = serde_json::from_str(&line).expect("JSON");
        let field = match kind {
            ClaudeCodeRequestPartKind::Blob => "message",
            ClaudeCodeRequestPartKind::Shape => "shape",
        };
        assert_eq!(&*part.body, body[field].to_string(), "{line}");
        // The facts row a reader without the content permission reads names the same part.
        assert_eq!(
            (&facts.header, facts.session_id),
            (&part.header, part.session_id),
            "{line}"
        );
    }

    // A blob line without its message is malformed.
    let headless = json!({ "type": "api-request-blob", "sessionId": "s-1", "hash": sha256_hash(0xdd).to_string() });
    assert_eq!(
        outcome(&record(TRANSCRIPT, &headless.to_string(), 0)),
        RecordOutcome::Malformed
    );
}

/// 2026-11-02T17:00:`second`Z, a transcript line's time.
fn time(second: u32) -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 2, 17, 0, second)
        .single()
        .expect("a valid time")
}

// 2.1.325 writes `requestHookChanged` in place of `requestRef` when a fetch hook changed the
// request, with the same ref as its `record`.
#[test]
fn a_call_whose_request_a_fetch_hook_changed_names_its_attempt() {
    let mut call: Value = serde_json::from_str(&answer(
        "u-2",
        "req_1",
        Some("end_turn"),
        &usage(3, 9, 0, 0, 0),
    ))
    .expect("JSON");
    call["requestHookChanged"] = json!({ "record": "apireq_1", "what": ["body"] });
    let call_rows = rows(&transcript(&[call.to_string()]));
    assert_eq!(
        calls(&call_rows)[0].claude_code_api_request_id,
        Some(super::attempt_id(&native("apireq_1")))
    );
}

// Claude Code 2.1.325 carries a peer's handback report over a compaction from a `user` line as a
// marked `queued_command` line; the `user` line holds its text.
#[test]
fn a_handback_a_compaction_carried_over_is_skipped_as_a_copy() {
    let carried = |marks: Value| {
        let mut attachment = json!({ "type": "queued_command", "prompt": "Done.", "source_uuid": "q-0", "origin": { "kind": "peer" } });
        merge(&mut attachment, marks);
        record(
            TRANSCRIPT,
            &line("attachment", "q-1", 2, json!({ "attachment": attachment })),
            0,
        )
    };
    assert_eq!(
        skip_rule(&carried(json!({ "carriedByCompaction": true }))),
        Some("carried_handback")
    );
    assert_eq!(outcome(&carried(json!({}))), RecordOutcome::Mapped);
}

proptest! {
    #[test]
    fn map_never_panics(body in any::<String>(), value in any::<String>()) {
        for stream in [TRANSCRIPT, HOOK, QUOTA] {
            let _ = outcome(&record(stream, &body, 0));
        }
        let attributes = [
            ("event.name", "api_request"),
            ("session.id", value.as_str()),
            ("request_id", value.as_str()),
            ("cost_usd", value.as_str()),
            ("input_tokens", value.as_str()),
            ("cache_creation_1h_tokens", value.as_str()),
        ];
        let _ = outcome(&log_record(OTEL, &body, &attributes, received()));
        let typed = format!(r#"{{"type":"assistant","uuid":"u","sessionId":"s","timestamp":"2026-11-02T17:00:00Z","message":{body}}}"#);
        let _ = (crate::calls::STREAMS[0].read)(&record(TRANSCRIPT,&typed,0));
        let _ = (crate::calls::STREAMS[1].read)(&log_record(OTEL,&body,&attributes,received()));
        let _ = outcome(&record(TRANSCRIPT, &typed, 0));

        // Arbitrary text where the person-turn check and the rendered attachment read it.
        let lines = [
            line("user", "u-1", 1, json!({ "message": { "role": "user", "content": value } })),
            line(
                "user",
                "u-1",
                1,
                json!({ "message": { "role": "user", "content": [{ "type": "text", "text": value }] } }),
            ),
            line(
                "attachment",
                "a-1",
                1,
                json!({ "attachment": { "type": "date" }, "rendered": [{ "content": value }], "renderedRole": "system" }),
            ),
        ];
        for text_line in lines {
            let _ = outcome(&record(TRANSCRIPT, &text_line, 0));
        }

        for kind in scry_schema::ClaudeCodeSpanKind::ALL {
            // Fuzzed counts, then fuzzed strings beside counts that parse, so the strings reach
            // the row.
            let counts = span(
                kind.as_str(),
                &[
                    ("session.id", value.as_str()),
                    ("interaction.sequence", value.as_str()),
                    ("queued_sends", body.as_str()),
                ],
            );
            let _ = outcome(&counts);
            let mut strings = span(
                kind.as_str(),
                &[
                    ("session.id", "s-1"),
                    ("request_id", value.as_str()),
                    ("tool_use_id", value.as_str()),
                    ("gen_ai.provider.name", value.as_str()),
                    ("bash_command_class", value.as_str()),
                    ("decision", value.as_str()),
                    ("source", value.as_str()),
                    ("parent.source", body.as_str()),
                ],
            );
            let _ = outcome(&strings);
            if let RawSignal::Span(span) = &mut strings.signal {
                span.duration_ns = u64::MAX;
            }
            prop_assert_eq!(outcome(&strings), RecordOutcome::Malformed);
        }
    }
}

#[test]
fn a_notice_is_a_system_message() {
    let notice = line(
        "system",
        "u-1",
        1,
        json!({ "subtype": "informational", "level": "notice", "promptId": "p-1", "content": "Git Bash wasn't found." }),
    );
    let rows = rows(&transcript(&[notice]));
    let messages: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::Message(message) => {
                Some((message.native_id.as_str(), message.role, message.turn_id))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        messages,
        [("u-1", MessageRole::System, Some(turn_id(&native("p-1"))))]
    );
    let contents: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::ContentMessages(content) => Some((
                content.text.to_string(),
                serde_json::from_str::<Value>(&content.blocks).expect("JSON blocks"),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        contents,
        [(
            "Git Bash wasn't found.".to_owned(),
            json!([{ "type": "text", "text": "Git Bash wasn't found." }])
        )]
    );
}

#[test]
fn a_refusal_without_a_fallback_is_skipped_since_the_refused_calls_error_line_carries_it() {
    let refusal = line(
        "system",
        "u-2",
        1,
        json!({ "subtype": "model_refusal_no_fallback", "level": "warning", "requestId": "req_1", "apiRefusalCategory": "cyber" }),
    );
    assert_eq!(
        skip_rule(&record(TRANSCRIPT, &refusal, 0)),
        Some("refusal_recorded")
    );
}

/// A resumed session or a continued subagent ends once per run, so each run's `SessionEnd` or
/// `SubagentStop` is its own row of the session it ends, and the reader takes the latest; a resent
/// run keeps its row, so it writes no second one.
#[test]
fn each_run_that_ends_a_session_writes_its_own_end_and_a_resent_run_none() {
    let session_end =
        json!({ "hook_event_name": "SessionEnd", "session_id": "s-1", "reason": "other" });
    let subagent_stop =
        json!({ "hook_event_name": "SubagentStop", "session_id": "s-1", "agent_id": "a-1" });
    for (end, ended) in [(session_end, "s-1"), (subagent_stop, "a-1")] {
        let name = &end["hook_event_name"];
        let runs = [
            hook(&end.to_string(), "h-1", received()),
            hook(&end.to_string(), "h-2", received()),
        ];
        assert_eq!(
            test_util::check_no_duplicates(&harness_normalizers(), &runs),
            [Some(RecordOutcome::Mapped), Some(RecordOutcome::Mapped)],
            "{name}"
        );
        let ends: Vec<_> = rows(&[runs[0].clone(), runs[1].clone(), runs[0].clone()])
            .into_iter()
            .filter_map(|row| match row {
                CoreRow::SessionEnd(end) => Some((end.header.event_id, end.session_id)),
                _ => None,
            })
            .collect();
        let ended_session = session_id(&native(ended));
        let end_of = |run: &str| {
            EventId::derive_in(
                CoreTable::SessionEnd,
                owner(),
                &[&native(ended), &native(run)],
            )
        };
        assert_eq!(
            ends,
            [
                (end_of("h-1"), ended_session),
                (end_of("h-2"), ended_session)
            ],
            "{name}"
        );
    }
}

/// A session end that no capture-hook run names can't be keyed apart from the session's other
/// ends.
#[test]
fn a_session_end_without_a_hook_id_is_malformed() {
    for name in ["SessionEnd", "SubagentStop"] {
        let end = json!({ "hook_event_name": name, "session_id": "s-1", "agent_id": "a-1" });
        let record = record(HOOK, &end.to_string(), 0);
        assert_eq!(outcome(&record), RecordOutcome::Malformed, "{name}");
    }
}

// A session's replay reads the records `Harness::ids` places in the session and writes only the
// session's rows of them.
#[test]
fn every_row_names_the_session_its_record_names() {
    let fixture = Fixture::new();
    let records = transcript(&fixture.main.lines)
        .into_iter()
        .chain(transcript(&fixture.subagent.lines))
        .chain(transcript(&fixture.fork.lines))
        .chain(otlp(&fixture.otlp_logs))
        .chain(
            fixture
                .hooks
                .iter()
                .map(|payload| hook(&payload.body, payload.event, received())),
        )
        .chain([metric(
            "claude_code.active_time.total",
            4.5,
            &[("session.id", SESSION_ID), ("type", "cli")],
        )]);
    let records: Vec<_> = records.collect();
    test_util::assert_one_session_and_row_per_key(&crate::ClaudeCode::default(), &records);
    let checked =
        test_util::assert_rows_name_their_records_session(&crate::ClaudeCode::default(), records);
    assert!(checked > 50, "the fixture maps to rows ({checked})");
}

/// Whether the message line `body` writes is marked injected.
fn injected(body: &str) -> Option<bool> {
    let rows = rows(&[record(TRANSCRIPT, body, 0)]);
    let [message] = messages(&rows)[..] else {
        panic!("one message: {body}");
    };
    message.is_injected
}

/// The attachment type the message line `body` writes carries as an attribute.
fn attachment_type_attribute(body: &str) -> Option<String> {
    let rows = rows(&[record(TRANSCRIPT, body, 0)]);
    let [message] = messages(&rows)[..] else {
        panic!("one message: {body}");
    };
    message
        .header
        .attributes
        .get(scry_schema::CLAUDE_CODE_ATTACHMENT_TYPE)
        .cloned()
}

#[test]
fn a_user_line_is_injected_exactly_when_claude_code_says_it_is_no_persons_turn() {
    let user = |fields: Value| line("user", "u-1", 1, fields);
    let text = |content: &str| json!({ "message": { "role": "user", "content": content } });
    let first_block = |text: &str| json!({ "message": { "role": "user", "content": [{ "type": "text", "text": text }] } });
    let marked = |marks: Value| merge_into(text("Done."), marks);
    let cases = [
        (text("Rename the helper."), false),
        // A slash command a person typed is their turn.
        (text("<command-name>/cost</command-name>"), false),
        (marked(json!({ "origin": { "kind": "human" } })), false),
        (marked(json!({ "isMeta": true })), true),
        (marked(json!({ "isCompactSummary": true })), true),
        (marked(json!({ "isVisibleInTranscriptOnly": true })), true),
        (
            marked(json!({ "isCompactSummary": true, "isVisibleInTranscriptOnly": true })),
            true,
        ),
        (
            marked(json!({ "origin": { "kind": "task-notification" } })),
            true,
        ),
        (marked(json!({ "origin": {} })), true),
        (marked(json!({ "stackedExpansion": true })), true),
        (
            text("<local-command-stdout>Model: opus</local-command-stdout>"),
            true,
        ),
        (text("<bash-stderr>no such file</bash-stderr>"), true),
        (
            text("<task-notification><status>completed</status></task-notification>"),
            true,
        ),
        (text("<tick>"), true),
        (
            text("<teammate-message from=\"lead\">Go.</teammate-message>"),
            true,
        ),
        (
            text(
                "Another Claude session sent a message\n<teammate-message from=\"peer\">Hi.</teammate-message>",
            ),
            true,
        ),
        (first_block("[Request interrupted by user]"), true),
        (first_block("No response requested."), true),
        // Only a first block that is exactly a marker marks the line.
        (first_block("No response requested. Thanks."), false),
        (
            json!({ "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "toolu_1", "content": "ok" }] } }),
            true,
        ),
    ];
    for (fields, is_injected) in cases {
        let body = user(fields);
        assert_eq!(injected(&body), Some(is_injected), "{body}");
    }
}

#[test]
fn a_queued_prompt_is_injected_unless_a_person_queued_it() {
    let queued = |marks: Value| {
        let mut attachment = json!({ "type": "queued_command", "prompt": "Also this." });
        merge(&mut attachment, marks);
        line("attachment", "q-1", 2, json!({ "attachment": attachment }))
    };
    let cases = [
        (json!({}), false),
        (
            json!({ "commandMode": "prompt", "origin": { "kind": "human" } }),
            false,
        ),
        (json!({ "commandMode": "task-notification" }), true),
        (json!({ "isMeta": true }), true),
        (
            json!({ "isMeta": true, "origin": { "kind": "peer" } }),
            true,
        ),
        (json!({ "origin": { "kind": "coordinator" } }), true),
    ];
    for (marks, is_injected) in cases {
        let body = queued(marks);
        assert_eq!(
            (injected(&body), attachment_type_attribute(&body)),
            (Some(is_injected), Some("queued_command".to_owned())),
            "{body}"
        );
    }
    let prompt = line(
        "user",
        "u-1",
        1,
        json!({ "message": { "role": "user", "content": "Also this." } }),
    );
    assert_eq!(attachment_type_attribute(&prompt), None);

    // A person's queued prompt is the prompt they wrote, in the user role, though Claude Code
    // sent it to the model wrapped, as `system`.
    let fixture = Fixture::new();
    let person_queued: Vec<_> = fixture
        .main
        .lines
        .into_iter()
        .filter(|line| {
            let line: Value = serde_json::from_str(line).expect("JSON");
            line["attachment"]["type"] == "queued_command"
                && line["attachment"]["origin"]["kind"] == "human"
        })
        .collect();
    let rows = rows(&transcript(&person_queued));
    let texts: Vec<_> = of(&rows, |row| match row {
        CoreRow::ContentMessages(content) => Some(&content.text),
        _ => None,
    })
    .into_iter()
    .map(ToString::to_string)
    .collect();
    let roles: Vec<_> = messages(&rows)
        .iter()
        .map(|message| (message.role, message.is_injected))
        .collect();
    assert_eq!(
        (roles, texts),
        (
            vec![(MessageRole::User, Some(false))],
            vec!["Also rename its test.".to_owned()]
        )
    );
}

#[test]
fn the_models_lines_are_not_injected_and_the_lines_claude_code_writes_itself_are() {
    let synthetic = line(
        "assistant",
        "a-2",
        2,
        json!({ "message": { "model": "<synthetic>", "role": "assistant", "content": [{ "type": "text", "text": "No response requested." }] } }),
    );
    let api_error = line(
        "assistant",
        "a-3",
        2,
        json!({ "isApiErrorMessage": true, "message": { "model": "<synthetic>", "role": "assistant", "content": [{ "type": "text", "text": "API Error: 529 overloaded" }] } }),
    );
    let notice = line(
        "system",
        "n-1",
        3,
        json!({ "subtype": "informational", "content": "Git Bash wasn't found." }),
    );
    let answer = answer("a-1", "req_1", Some("end_turn"), &usage(3, 5, 0, 0, 0));
    let cases = [
        (answer, false),
        (synthetic, true),
        (api_error, true),
        (notice, true),
    ];
    for (body, is_injected) in cases {
        assert_eq!(injected(&body), Some(is_injected), "{body}");
    }
}

/// An attachment line of `attachment_type` with `rendering` on top.
fn attachment(attachment_type: &str, rendering: Value) -> String {
    let fields = json!({ "attachment": { "type": attachment_type, "content": "2026-11-02" } });
    line("attachment", "a-1", 1, merge_into(fields, rendering))
}

#[test]
fn an_attachment_the_model_got_is_an_injected_message_in_the_role_it_went_in() {
    let rendering =
        |role: &str, rendered: Value| json!({ "rendered": rendered, "renderedRole": role });
    let cases = [
        (
            "date",
            rendering("system", json!([{ "content": "Today is 2026-11-02." }])),
            MessageRole::System,
            json!([{ "type": "text", "text": "Today is 2026-11-02." }]),
        ),
        (
            "instructions",
            rendering(
                "user",
                json!([{ "content": "One." }, { "content": [{ "type": "text", "text": "Two." }] }]),
            ),
            MessageRole::User,
            json!([{ "type": "text", "text": "One." }, { "type": "text", "text": "Two." }]),
        ),
        // 2.1.312 renders only as `user` or `system`, but a line in the model's role is Claude
        // Code's too.
        (
            "date",
            rendering("assistant", json!([{ "content": "Today is 2026-11-02." }])),
            MessageRole::Assistant,
            json!([{ "type": "text", "text": "Today is 2026-11-02." }]),
        ),
    ];
    for (attachment_type, rendering, role, blocks) in cases {
        let body = attachment(attachment_type, rendering);
        let rows = rows(&[record(TRANSCRIPT, &body, 0)]);
        let [message] = messages(&rows)[..] else {
            panic!("one message: {body}");
        };
        let content: Vec<_> = rows
            .iter()
            .filter_map(|row| match row {
                CoreRow::ContentMessages(content) => Some(content.blocks.to_string()),
                _ => None,
            })
            .collect();
        let attributes = &message.header.attributes;
        assert_eq!(
            (
                message.role,
                message.is_injected,
                message.native_id.as_str()
            ),
            (role, Some(true), "a-1"),
            "{body}"
        );
        assert_eq!(
            attributes
                .get(scry_schema::CLAUDE_CODE_ATTACHMENT_TYPE)
                .map(String::as_str),
            Some(attachment_type)
        );
        assert_eq!(content, [blocks.to_string()], "{body}");
    }
}

#[test]
fn an_attachment_that_sent_the_model_nothing_is_skipped_and_one_without_its_role_or_text_is_malformed()
 {
    let rendered = json!([{ "content": "Today is 2026-11-02." }]);
    let cases = [
        (
            attachment("date", json!({})),
            RecordOutcome::Skipped(super::NOT_RENDERED),
        ),
        (
            attachment("deferred_tools_record", json!({})),
            RecordOutcome::Skipped(super::NOT_RENDERED),
        ),
        (
            attachment("date", json!({ "rendered": rendered })),
            RecordOutcome::Malformed,
        ),
        // Claude Code stores a rendering only when it is non-empty and all text.
        (
            attachment("date", json!({ "rendered": [], "renderedRole": "system" })),
            RecordOutcome::Malformed,
        ),
        (
            attachment(
                "date",
                json!({ "rendered": [{ "content": 42 }], "renderedRole": "system" }),
            ),
            RecordOutcome::Malformed,
        ),
        (
            attachment(
                "date",
                json!({ "rendered": [{ "content": [{ "type": "image" }] }], "renderedRole": "system" }),
            ),
            RecordOutcome::Malformed,
        ),
        (
            attachment(
                "date",
                json!({ "rendered": [{ "content": [{ "type": "text" }] }], "renderedRole": "system" }),
            ),
            RecordOutcome::Malformed,
        ),
    ];
    for (body, counted) in cases {
        assert_eq!(outcome(&record(TRANSCRIPT, &body, 0)), counted, "{body}");
    }
}

#[test]
fn a_hook_runs_output_the_model_got_is_a_message_beside_the_run_and_its_copy_is_neither() {
    let tables = |body: &str| -> (Vec<CoreTable>, usize, RecordOutcome) {
        let raw = record(TRANSCRIPT, body, 0);
        let rows = test_util::rows(&harness_normalizers(), &raw);
        let mut tables: Vec<CoreTable> = rows.iter().map(CoreRow::table).collect();
        tables.sort();
        tables.dedup();
        (tables, messages(&rows).len(), outcome(&raw))
    };
    // Claude Code 2.1.312 renders a `hook_success`, and every `hook_blocking_error`, in
    // `<system-reminder>` tags.
    let cases = [
        (
            json!({ "type": "hook_success", "hookName": "SessionStart:startup", "toolUseID": "e1b2-1", "hookEvent": "SessionStart", "content": "Clean.", "command": "./status.sh", "exitCode": 0, "durationMs": 20 }),
            "<system-reminder>\nSessionStart:startup hook success: Clean.\n</system-reminder>",
        ),
        (
            json!({ "type": "hook_blocking_error", "hookName": "PostToolUse:Edit", "toolUseID": "toolu_1", "hookEvent": "PostToolUse", "blockingError": { "blockingError": "[./guard.sh]: out of plan", "command": "./guard.sh" } }),
            "<system-reminder>\nPostToolUse:Edit hook blocking error from command: \"./guard.sh\": [./guard.sh]: out of plan\n</system-reminder>",
        ),
    ];
    for (attachment, text) in cases {
        let hook_line = |fields: Value| {
            let attachment = json!({ "attachment": attachment });
            line("attachment", "h-1", 1, merge_into(attachment, fields))
        };
        let rendered = json!({ "rendered": [{ "content": text }], "renderedRole": "system" });
        let (with_text, message_count, counted) = tables(&hook_line(rendered.clone()));
        assert!(
            with_text.contains(&CoreTable::HookRun) && message_count == 1,
            "{attachment}"
        );
        assert_eq!(counted, RecordOutcome::Mapped, "{attachment}");
        let (without_text, message_count, _) = tables(&hook_line(json!({})));
        assert!(
            without_text.contains(&CoreTable::HookRun) && message_count == 0,
            "{attachment}"
        );
        let copy = merge_into(
            rendered,
            json!({ "forkedFrom": { "sessionId": "s-0", "messageUuid": "h-1" } }),
        );
        assert_eq!(
            tables(&hook_line(copy)),
            (Vec::new(), 0, RecordOutcome::Skipped(super::FORK_COPY)),
            "{attachment}"
        );
    }
}

#[test]
fn a_rendered_hook_line_writes_its_parent_type_and_context_to_its_message_and_session() {
    let hook_lines: Vec<Value> = Fixture::new()
        .main
        .lines
        .iter()
        .map(|line| serde_json::from_str::<Value>(line).expect("JSON"))
        .filter(|line| {
            line.get("rendered").is_some()
                && matches!(
                    line["attachment"]["type"].as_str(),
                    Some("hook_success" | "hook_blocking_error")
                )
        })
        .collect();
    let types: BTreeSet<_> = hook_lines
        .iter()
        .filter_map(|line| line["attachment"]["type"].as_str())
        .collect();
    assert_eq!(
        types,
        BTreeSet::from(["hook_blocking_error", "hook_success"])
    );
    for line in &hook_lines {
        let rows = rows(&[record(TRANSCRIPT, &line.to_string(), 0)]);
        let ([message], [session]) = (&messages(&rows)[..], &sessions(&rows)[..]) else {
            panic!("one message and one session: {line}");
        };
        let parent = line["parentUuid"].as_str().map(native);
        assert_eq!(
            (
                message.parent_event_id,
                message
                    .header
                    .attributes
                    .get(scry_schema::CLAUDE_CODE_ATTACHMENT_TYPE)
                    .map(String::as_str),
                session.cwd.as_ref().map(HostPath::as_str),
                session.entrypoint.as_ref().map(Entrypoint::as_str),
                session.git_branch.as_deref(),
            ),
            (
                parent.map(|parent| EventId::derive_in(CoreTable::Message, owner(), &[&parent])),
                line["attachment"]["type"].as_str(),
                line["cwd"].as_str(),
                line["entrypoint"].as_str(),
                line["gitBranch"].as_str(),
            ),
            "{line}"
        );
        // The inventory declares the columns these fields fill, so none of them counts as dropped.
        let kind = format!(
            "attachment/{}",
            line["attachment"]["type"].as_str().unwrap_or_default()
        );
        let Some(KindDeclaration::Read { fields, .. }) =
            TRANSCRIPT_KINDS.declaration(&kind.parse().expect("a kind"))
        else {
            panic!("{kind} is read");
        };
        for path in [
            "parentUuid",
            "attachment.type",
            "cwd",
            "entrypoint",
            "gitBranch",
        ] {
            let fates: Vec<_> = fields
                .iter()
                .filter(|field| field.path == path)
                .map(|field| field.fate)
                .collect();
            assert!(matches!(fates[..], [FieldFate::Column(_)]), "{kind} {path}");
        }
    }
}

/// `fields` with `more` on top.
fn merge_into(mut fields: Value, more: Value) -> Value {
    merge(&mut fields, more);
    fields
}

/// User lines of results the fixture holds none of, `u-results`, `u-unread` and `u-zero-usage`.
fn crafted_result_lines() -> [String; 3] {
    // A JSON result, a text result that is itself a JSON array, a result with no content, and
    // two results of one call, whose one result row can't hold both.
    let results = prompt(
        "u-results",
        "p-results",
        &json!([
            { "type": "tool_result", "tool_use_id": "toolu_json", "content": [
                { "type": "text", "text": "a" },
                { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "AAAA" } },
            ] },
            { "type": "tool_result", "tool_use_id": "toolu_text",
              "content": "[{\"type\":\"text\",\"text\":\"a\"}]", "is_error": true },
            { "type": "tool_result", "tool_use_id": "toolu_none" },
            { "type": "tool_result", "tool_use_id": "toolu_twice", "content": "first" },
            { "type": "tool_result", "tool_use_id": "toolu_twice", "content": "second" },
        ]),
    );
    // A block of no type, which makes the tools reader write no result of the line.
    let unread = prompt(
        "u-unread",
        "p-unread",
        &json!([{ "type": "tool_result", "tool_use_id": "toolu_kept", "content": "kept" }, { "type": 7 }]),
    );
    // A user line that names a model with zero usage, which the tools reader skips as a copy,
    // while this reader stores its message.
    let zero_usage = line(
        "user",
        "u-zero-usage",
        1,
        json!({
            "promptId": "p-zero-usage",
            "requestId": "req_zero_usage",
            "message": {
                "role": "user", "model": "claude-opus-5-5", "usage": usage(0, 0, 0, 0, 0),
                "content": [{ "type": "tool_result", "tool_use_id": "toolu_copied", "content": "kept" }],
            },
        }),
    );
    [results, unread, zero_usage]
}

#[test]
fn stored_blocks_rebuilt_from_their_result_rows_equal_the_transcripts_without_signatures() {
    let fixture = Fixture::new();
    let crafted = crafted_result_lines();
    let mut records = transcript(&fixture.main.lines);
    records.extend(transcript(&fixture.subagent.lines));
    records.extend(transcript(&crafted));
    let rows = harness_rows(&records);
    let result_rows: BTreeMap<EventId, &str> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::ContentToolResults(result) => Some((result.header.event_id, &*result.result)),
            _ => None,
        })
        .collect();
    let stored: BTreeMap<EventId, &str> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::ContentMessages(content) => Some((content.header.event_id, &*content.blocks)),
            _ => None,
        })
        .collect();

    // Each message's blocks, from the first line of its id that stored any.
    let mut transcript_blocks = BTreeMap::new();
    for line in fixture
        .main
        .lines
        .iter()
        .chain(&fixture.subagent.lines)
        .chain(&crafted)
    {
        let line: Value = serde_json::from_str(line).expect("a JSON line");
        let Some("user" | "assistant") = line["type"].as_str() else {
            continue;
        };
        let id = message_id(&native(line["uuid"].as_str().expect("a uuid")));
        if stored.contains_key(&id) {
            transcript_blocks
                .entry(id)
                .or_insert_with(|| blocks_without_signatures(&line));
        }
    }
    let rebuilt: BTreeMap<EventId, String> = transcript_blocks
        .keys()
        .map(|id| (*id, rebuilt_blocks(stored[id], &result_rows)))
        .collect();
    assert_eq!(rebuilt, transcript_blocks);

    // Each result and signature is stored once, outside the blocks.
    let call = |id: &str| tool_call_id(&native(id)).to_string();
    let stored_json = |uuid: &str| -> Value {
        serde_json::from_str(stored[&message_id(&native(uuid))]).expect("JSON blocks")
    };
    assert_eq!(
        stored_json("u-results"),
        json!([
            { "type": "tool_result", "tool_use_id": "toolu_json",
              STORED_RESULT: { "json": call("toolu_json") } },
            { "type": "tool_result", "tool_use_id": "toolu_text", "is_error": true,
              STORED_RESULT: { "text": call("toolu_text") } },
            { "type": "tool_result", "tool_use_id": "toolu_none" },
            { "type": "tool_result", "tool_use_id": "toolu_twice", "content": "first" },
            { "type": "tool_result", "tool_use_id": "toolu_twice", "content": "second" },
        ])
    );
    assert_eq!(
        stored_json("u-unread")[0],
        json!({ "type": "tool_result", "tool_use_id": "toolu_kept", "content": "kept" })
    );
    assert_eq!(
        stored_json("u-zero-usage")[0],
        json!({ "type": "tool_result", "tool_use_id": "toolu_copied", "content": "kept" })
    );
    for blocks in stored.values() {
        let blocks: Vec<Value> = serde_json::from_str(blocks).expect("JSON blocks");
        let mut thinking = blocks.iter().filter(|block| block["type"] == "thinking");
        assert!(thinking.all(|block| block.get("signature").is_none()));
    }
    assert!(
        fixture
            .main
            .lines
            .iter()
            .any(|line| line.contains("\"signature\""))
    );
}

/// Transcript line `line`'s content blocks, a prompt's text as one block, without the thinking
/// blocks' signatures.
fn blocks_without_signatures(line: &Value) -> String {
    let mut blocks = match &line["message"]["content"] {
        Value::String(text) => json!([{ "type": "text", "text": text }]),
        blocks @ Value::Array(_) => blocks.clone(),
        _ => json!([]),
    };
    for block in blocks.as_array_mut().into_iter().flatten() {
        if block["type"] == "thinking" {
            block.as_object_mut().expect("a block").remove("signature");
        }
    }
    blocks.to_string()
}

/// Stored blocks `blocks` with each result they name put back from `results`, by tool call.
fn rebuilt_blocks(blocks: &str, results: &BTreeMap<EventId, &str>) -> String {
    let mut blocks: Value = serde_json::from_str(blocks).expect("JSON blocks");
    for block in blocks
        .as_array_mut()
        .into_iter()
        .flatten()
        .filter_map(Value::as_object_mut)
    {
        let Some(stored) = block.remove(STORED_RESULT) else {
            continue;
        };
        let content = match serde_json::from_value(stored).expect("a stored result") {
            StoredResult::Text(row) => Value::String(results[&row].to_owned()),
            StoredResult::Json(row) => serde_json::from_str(results[&row]).expect("a JSON result"),
        };
        block.insert("content".to_owned(), content);
    }
    blocks.to_string()
}

#[test]
fn a_bad_cost_does_not_hide_usage_or_change_which_calls_the_event_can_cover() {
    use scry_count::{Held, LineOrigin, Tokens};
    for (request, origin) in [
        (true, LineOrigin::Telemetry),
        (false, LineOrigin::SessionTelemetry),
    ] {
        let mut attrs = vec![
            ("event.name", "api_request"),
            ("session.id", "s"),
            ("event.timestamp", "2026-10-01T00:00:00Z"),
            ("event.sequence", "1"),
            ("query_source", "sdk"),
            ("cost_usd", "bad"),
            ("input_tokens", "8"),
        ];
        if request {
            attrs.push(("request_id", "r"));
        }
        let lines = (crate::calls::STREAMS[1].read)(&log_record(OTEL, "", &attrs, received()))
            .expect("usage");
        let Held::Model(call) = &lines[0].holds else {
            panic!("model")
        };
        assert_eq!(
            call.tokens,
            Tokens::from_readings([Some(8), None, None, None, None, None]).expect("readings")
        );
        assert_eq!(call.origin, origin);
    }
}
