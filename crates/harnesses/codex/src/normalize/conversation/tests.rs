//! The conversation normalizers over the fixture generator's records, as the agent sends them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use proptest::prelude::*;
use scry_pipeline::test_util::assert_rows_name_their_records_session;
use scry_pipeline::{
    FileContext, JsonlTail, Linker, MapOutcome, RawLog, RawRecord, RawSignal, RecordOutcome,
    RowContext, SurfaceSpec, envelope, test_util,
};
use scry_schema::{
    CodexPlanType, CoreRow, CoreTable, ErrorClass, EventId, HarnessKind, LlmCallRow, MessageRole,
    NativeId, Relation, Speed, StepStatus, TableRows, TokenBuckets, TurnStarter,
};
use serde_json::Value;

use super::otel::{FAILED_TRY, STREAM_EVENT, STREAM_EVENT_SPAN, WARM_UP};
use super::rollout::{TOOL_OUTPUT, USAGE_IN_TOKEN_USAGE_RECORD};
use super::{Usage, call_id, normalizers, owner, session_id, speed_of, turn_id};
use crate::capture::{def, file_context};
use crate::fixture::{Call, Fixture, TokenUsage, other_calls};
use crate::link::conversation::{SpanOf, TierOf};
use crate::normalize::inventory::tests::outcome;
use crate::normalize::inventory::{COPIED_HISTORY, FILE_CONTEXT};
use crate::test_rows::{native, record};
use crate::{HOOK, OTEL, QUOTA, QUOTA_ACCOUNT, ROLLOUT};

mod older_rollouts;

/// When the agent read a record, which no row may take as its time.
fn received() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2030, 1, 1, 0, 0, 0)
        .single()
        .expect("a valid time")
}

/// A log record on `stream`, at `block`, with `body`, its own `attributes` and the file
/// context's `resource`.
fn log(
    stream: &str,
    block: u64,
    body: &str,
    attributes: BTreeMap<String, String>,
    resource: BTreeMap<String, String>,
) -> RawRecord {
    record(
        stream,
        block,
        resource,
        RawSignal::Log(RawLog {
            timestamp: received(),
            event_name: String::new(),
            body: body.to_owned(),
            attributes,
            trace_id: None,
            span_id: None,
        }),
    )
}

fn surface() -> &'static JsonlTail {
    def()
        .surfaces
        .iter()
        .find_map(|surface| match surface {
            SurfaceSpec::JsonlTail(surface) => Some(surface),
            SurfaceSpec::Otlp(_) | SurfaceSpec::Hook(_) => None,
        })
        .expect("a rollout surface")
}

/// A rollout's lines as the agent sends them from `path`: each stamped with its file's context
/// as of the line, its path and its offset, numbered in blocks from `first_block`.
fn rollout_records(path: &Path, text: &str, first_block: u64) -> Vec<RawRecord> {
    let mut ctx = FileContext::default();
    let mut offset = 0;
    let mut records = Vec::new();
    let mut lines = (first_block..).zip(text.lines()).peekable();
    while let Some((block, line)) = lines.next() {
        file_context(surface(), line.as_bytes(), &mut ctx);
        if let Some(finish) = scry_pipeline::Harness::following_line(&crate::Codex::default(), &ctx)
            && let Some((_, next)) = lines.peek()
        {
            finish(&mut ctx, next.as_bytes());
        }
        let resource = ctx
            .harness_version()
            .map(|version| (envelope::HARNESS_VERSION.to_owned(), version.to_string()))
            .into_iter()
            .chain(
                ctx.iter()
                    .map(|(key, value)| (key.to_string(), value.to_owned())),
            )
            .collect();
        let attributes = BTreeMap::from([
            (envelope::FILE.to_owned(), path.display().to_string()),
            (envelope::OFFSET.to_owned(), offset.to_string()),
        ]);
        records.push(log(ROLLOUT, block, line, attributes, resource));
        offset += line.len() + 1;
    }
    records
}

/// The path of a child thread's rollout.
const CHILD_ROLLOUT: &str =
    "/codex-home/sessions/2000/01/01/rollout-2000-01-01T00-00-00-child.jsonl";

/// A subagent's rollout: its own `session_meta`, the history it copied from its parent up to
/// `subagent_history_start_ordinal`, then its own settings and turn.
const SUBAGENT_LINES: [&str; 6] = [
    r#"{"timestamp":"2000-01-01T00:00:00.000Z","ordinal":0,"type":"session_meta","payload":{"id":"child","session_id":"root","cli_version":"0.169.0","parent_thread_id":"parent","forked_from_id":"parent","source":{"subagent":{"thread_spawn":{"parent_thread_id":"parent","depth":1}}},"subagent_history_start_ordinal":4,"originator":"codex-tui","model_provider":"openai"}}"#,
    r#"{"timestamp":"2000-01-01T00:00:01.000Z","ordinal":1,"type":"session_meta","payload":{"id":"parent","cli_version":"0.160.0","originator":"codex-tui"}}"#,
    r#"{"timestamp":"2000-01-01T00:00:01.000Z","ordinal":2,"type":"event_msg","payload":{"type":"task_started","turn_id":"parent-turn"}}"#,
    r#"{"timestamp":"2000-01-01T00:00:01.000Z","ordinal":3,"type":"response_item","payload":{"type":"message","id":"msg_parent","role":"user","content":[{"type":"input_text","text":"copied"}]}}"#,
    r#"{"timestamp":"2000-01-01T00:00:02.000Z","ordinal":4,"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"child","thread_settings":{"model":"gpt-test"}}}"#,
    r#"{"timestamp":"2000-01-01T00:00:03.000Z","ordinal":5,"type":"event_msg","payload":{"type":"task_started","turn_id":"child-turn"}}"#,
];

/// A fork's rollout of a turnless parent: its own `session_meta`, the parent's copied
/// `session_meta` and settings, then its own settings and turn.
const TURNLESS_FORK_LINES: [&str; 5] = [
    r#"{"timestamp":"2000-01-01T00:00:00.000Z","ordinal":0,"type":"session_meta","payload":{"id":"child","cli_version":"0.169.0","source":"vscode","forked_from_id":"parent"}}"#,
    r#"{"timestamp":"2000-01-01T00:00:01.000Z","ordinal":1,"type":"session_meta","payload":{"id":"parent","cli_version":"0.169.0","source":"vscode"}}"#,
    r#"{"timestamp":"2000-01-01T00:00:01.000Z","ordinal":2,"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"parent","thread_settings":{"model":"gpt-test"}}}"#,
    r#"{"timestamp":"2000-01-01T00:00:02.000Z","ordinal":3,"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"child","thread_settings":{"model":"gpt-test"}}}"#,
    r#"{"timestamp":"2000-01-01T00:00:03.000Z","ordinal":4,"type":"event_msg","payload":{"type":"task_started","turn_id":"child-turn"}}"#,
];

/// Every rollout's records under the fixture's home.
fn all_rollout_records(fixture: &Fixture) -> Vec<RawRecord> {
    fixture
        .rollouts
        .iter()
        .enumerate()
        .flat_map(|(index, (path, text))| {
            rollout_records(&fixture.home.join(path), text, 1000 * index as u64)
        })
        .collect()
}

/// An OTLP/JSON attribute's value as the collector stores it.
fn attribute_text(value: &Value) -> String {
    match (
        &value["stringValue"],
        &value["intValue"],
        &value["boolValue"],
    ) {
        (Value::String(text), _, _) | (_, Value::String(text), _) => text.clone(),
        (_, _, Value::Bool(flag)) => flag.to_string(),
        _ => panic!("an attribute value the fixture writes"),
    }
}

/// An OTLP/JSON attribute list as the collector stores it.
fn attribute_map(attributes: &Value) -> BTreeMap<String, String> {
    attributes
        .as_array()
        .expect("attributes")
        .iter()
        .map(|attribute| {
            (
                attribute["key"].as_str().expect("a key").to_owned(),
                attribute_text(&attribute["value"]),
            )
        })
        .collect()
}

/// The fixture's OTLP log events as raw records, each with its resource.
fn otel_log_records(fixture: &Fixture) -> Vec<RawRecord> {
    let resources = fixture.logs["resourceLogs"].as_array().expect("resources");
    resources
        .iter()
        .flat_map(|resource| {
            let events = resource["scopeLogs"][0]["logRecords"]
                .as_array()
                .expect("records");
            events.iter().map(move |event| (resource, event))
        })
        .enumerate()
        .map(|(index, (resource, event))| {
            let attributes = attribute_map(&event["attributes"]);
            let resource = attribute_map(&resource["resource"]["attributes"]);
            let mut record = log(OTEL, 9000 + index as u64, "", attributes, resource);
            if let RawSignal::Log(log) = &mut record.signal {
                log.event_name = event["eventName"].as_str().unwrap_or_default().to_owned();
                log.timestamp = DateTime::from_timestamp_nanos(
                    event["timeUnixNano"]
                        .as_str()
                        .and_then(|nanos| nanos.parse().ok())
                        .expect("a fixture record's time"),
                );
            }
            record
        })
        .collect()
}

/// What every conversation normalizer that reads a record's stream makes of it, whatever its
/// kind: the routing would pass most arbitrary records over, so the panic proptests call `map`
/// themselves.
fn outcomes(record: &RawRecord) -> Vec<MapOutcome> {
    normalizers()
        .iter()
        .filter(|normalizer| {
            normalizer
                .inputs()
                .iter()
                .map(|input| &input.inventory)
                .any(|inventory| {
                    *inventory.stream() == record.stream
                        && inventory.table() == record.signal.table()
                })
        })
        .map(|normalizer| normalizer.map(RowContext::new(record, normalizer.version())))
        .collect()
}

/// The rows the conversation normalizers that read `record`'s kind map it to, routed as the
/// normalize loop routes it.
fn rows_of(record: &RawRecord) -> Vec<CoreRow> {
    test_util::rows(&normalizers(), record)
}

/// The rows the normalize loop would insert for `records`, after its in-range dedup.
fn normalize(records: &[RawRecord]) -> Vec<CoreRow> {
    let rows = records.iter().flat_map(rows_of);
    TableRows::group(rows)
        .into_iter()
        .flat_map(|group| group.rows().to_vec())
        .collect()
}

fn fixture() -> Fixture {
    Fixture::new(PathBuf::from("/codex-home"))
}

fn calls(rows: &[CoreRow]) -> Vec<&LlmCallRow> {
    rows.iter()
        .filter_map(|row| match row {
            CoreRow::LlmCall(call) => Some(&**call),
            _ => None,
        })
        .collect()
}

/// The buckets scry stores for a fixture call.
fn buckets_of(usage: TokenUsage) -> TokenBuckets {
    Usage {
        input_tokens: usage.input,
        cached_input_tokens: usage.cached_input,
        cache_write_input_tokens: usage.cache_write,
        output_tokens: usage.output,
        reasoning_output_tokens: Some(usage.reasoning),
    }
    .buckets()
}

#[test]
fn each_call_keeps_its_response_id_tokens_model_and_thread_tier() {
    let fixture = fixture();
    let rows = normalize(&all_rollout_records(&fixture));
    let by_id: BTreeMap<_, _> = calls(&rows)
        .into_iter()
        .map(|call| (call.request_id.clone(), call))
        .collect();
    let other = other_calls();
    assert_eq!(by_id.len(), fixture.calls.len() + other.len());
    for Call {
        response_id,
        thread_id,
        turn_id: turn,
        usage,
        time,
    } in fixture.calls.iter().chain(&other)
    {
        let call = by_id[response_id];
        assert_eq!(call.header.event_id, call_id(response_id).into());
        assert_eq!(call.tokens, buckets_of(*usage), "{response_id}");
        // Reasoning is a part of output, kept apart from the buckets.
        assert_eq!(
            call.output_reasoning,
            Some(usage.reasoning),
            "{response_id}"
        );
        assert_eq!(call.step.session_id, session_id(thread_id));
        assert_eq!(call.step.turn_id, Some(turn_id(turn)));
        // The rollout writes milliseconds.
        assert_eq!(
            (
                call.step.end_time.map(|end| end.timestamp_millis()),
                call.step.status
            ),
            (Some(time.timestamp_millis()), StepStatus::Ok)
        );
        assert_eq!(
            call.requested_model
                .as_ref()
                .map(scry_schema::ModelId::as_str),
            Some("gpt-test")
        );
        assert_eq!(
            call.reasoning_effort
                .as_ref()
                .map(scry_schema::ReasoningEffort::as_str),
            Some("low"),
            "{response_id}"
        );
        // Only thread 1 runs at `priority`.
        let expected_speed = (thread_id.as_str() == "thread-1").then_some(Speed::Fast);
        assert_eq!(call.requested_speed, expected_speed, "{response_id}");
        assert_eq!(call.speed, None);
    }
    // Each call keeps its line's offset, which orders a session's calls.
    let offsets: BTreeSet<_> = by_id
        .values()
        .map(|call| (call.step.session_id, call.source_offset))
        .collect();
    assert_eq!(offsets.len(), by_id.len());
    assert!(by_id.values().all(|call| call.source_offset.is_some()));
}

#[test]
fn cache_reads_and_writes_come_out_of_input() {
    let usage = Usage {
        input_tokens: 1000,
        cached_input_tokens: 600,
        cache_write_input_tokens: 300,
        output_tokens: 50,
        reasoning_output_tokens: Some(20),
    };
    assert_eq!(
        usage.buckets(),
        TokenBuckets {
            input_uncached: Some(100),
            cache_read: Some(600),
            cache_write_5m: Some(300),
            cache_write_1h: None,
            output: Some(50),
        }
    );
    // A write larger than what input has left is capped at it (`AgentsView` #2083).
    let over = Usage {
        cache_write_input_tokens: 900,
        ..usage
    };
    assert_eq!(
        (over.buckets().input_uncached, over.buckets().cache_write_5m),
        (Some(0), Some(400))
    );
}

#[test]
fn each_session_takes_its_entrypoint_and_each_turn_ends_once() {
    let rows = normalize(&all_rollout_records(&fixture()));
    let sessions: BTreeMap<_, _> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::Session(session) => Some((session.native_id.to_string(), session)),
            _ => None,
        })
        .collect();
    let entrypoints: Vec<(&str, Option<&str>)> = sessions
        .iter()
        .map(|(id, session)| {
            (
                id.as_str(),
                session
                    .entrypoint
                    .as_ref()
                    .map(scry_schema::Entrypoint::as_str),
            )
        })
        .collect();
    assert_eq!(
        entrypoints,
        [
            ("thread-1", Some("T3 Code")),
            ("thread-2", Some("T3 Code")),
            ("thread-3", Some("codex_exec")),
            ("thread-4", Some("codex-tui")),
        ]
    );
    let turns = rows
        .iter()
        .filter(|row| row.table() == CoreTable::Turn)
        .count();
    let mut ends: Vec<(String, StepStatus)> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::TurnEnd(end) => Some((end.header.event_id.to_string(), end.status)),
            _ => None,
        })
        .collect();
    ends.sort();
    assert_eq!(turns, 6);
    assert_eq!(ends.len(), 6);
    assert_eq!(
        ends.iter()
            .filter(|(_, status)| *status == StepStatus::Cancelled)
            .count(),
        1,
        "the fourth rollout's aborted turn"
    );
}

#[test]
fn a_compaction_takes_codexs_estimate_and_names_its_call() {
    let rows = normalize(&all_rollout_records(&fixture()));
    let compactions: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::Compaction(compaction) => Some(compaction),
            _ => None,
        })
        .collect();
    let [compaction] = &compactions[..] else {
        panic!("one compaction: {compactions:?}");
    };
    assert_eq!(
        compaction.llm_call_id,
        Some(call_id(&native("resp-4-compact")))
    );
    assert_eq!(compaction.tokens_after_estimated, Some(3_100));
    assert_eq!(compaction.step.turn_id, Some(turn_id(&native("turn-4-1"))));
    assert_eq!(
        (compaction.step.end_time, compaction.step.status),
        (Some(compaction.step.start_time), StepStatus::Ok)
    );
}

#[test]
fn only_an_estimate_right_after_a_compaction_writes_a_compaction() {
    // Codex writes a `token_count` with every count 0 and the distance to the window when the
    // window fills; only the one right after `compacted` is the compaction's estimate, and a
    // count with tokens or without a total there is none.
    let lines = [
        r#"{"timestamp":"2000-01-01T00:00:00.000Z","type":"session_meta","payload":{"id":"thread-1","cli_version":"0.169.0"}}"#,
        r#"{"timestamp":"2000-01-01T00:00:01.000Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn-1"}}"#,
        r#"{"timestamp":"2000-01-01T00:00:02.000Z","type":"compacted","payload":{"message":"","compaction_response_id":"resp-c"}}"#,
        r#"{"timestamp":"2000-01-01T00:00:03.000Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":0,"cached_input_tokens":0,"output_tokens":0,"reasoning_output_tokens":0,"total_tokens":3100}},"rate_limits":null}}"#,
        r#"{"timestamp":"2000-01-01T00:00:04.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-1"}}"#,
        r#"{"timestamp":"2000-01-01T01:00:00.000Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn-9"}}"#,
        r#"{"timestamp":"2000-01-01T01:00:05.000Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":0,"cached_input_tokens":0,"output_tokens":0,"reasoning_output_tokens":0,"total_tokens":15000}},"rate_limits":null}}"#,
        r#"{"timestamp":"2000-01-01T01:00:06.000Z","type":"compacted","payload":{"message":"","compaction_response_id":"resp-d"}}"#,
        r#"{"timestamp":"2000-01-01T01:00:07.000Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":900,"cached_input_tokens":0,"output_tokens":10,"reasoning_output_tokens":0,"total_tokens":910}},"rate_limits":null}}"#,
        r#"{"timestamp":"2000-01-01T01:00:08.000Z","type":"compacted","payload":{"message":"","compaction_response_id":"resp-e"}}"#,
        r#"{"timestamp":"2000-01-01T01:00:09.000Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":0,"cached_input_tokens":0,"output_tokens":0,"reasoning_output_tokens":0,"total_tokens":0}},"rate_limits":null}}"#,
    ];
    let records = rollout_records(Path::new(TRANSCRIPT), &lines.join("\n"), 0);
    let compactions: Vec<_> = records
        .iter()
        .flat_map(rows_of)
        .filter_map(|row| match row {
            CoreRow::Compaction(compaction) => Some(compaction),
            _ => None,
        })
        .collect();
    let [compaction] = &compactions[..] else {
        panic!("one compaction: {compactions:?}");
    };
    assert_eq!(
        (compaction.tokens_after_estimated, compaction.step.turn_id),
        (Some(3_100), Some(turn_id(&native("turn-1"))))
    );
}

#[test]
fn a_legacy_rollouts_remote_reaches_its_session_without_credentials() {
    let session_meta = |remote: &str| {
        format!(
            r#"{{"timestamp":"2000-01-01T00:00:00.000Z","type":"session_meta","payload":{{"id":"thread-1","git":{{"branch":"main","repository_url":"{remote}"}}}}}}"#
        )
    };
    // Built at run time, so no secret scanner flags the synthetic token.
    let credentials = ["https://alice", ":secret-token@"].concat();
    let cases = [
        (
            format!("{credentials}github.com/org/repo.git"),
            Some("https://github.com/org/repo.git"),
        ),
        // Codex keeps the rest of a rollout whose remote it can't read.
        (format!("{credentials}[invalid"), None),
    ];
    for (remote, expected) in cases {
        let rows: Vec<CoreRow> = rollout_records(Path::new(TRANSCRIPT), &session_meta(&remote), 0)
            .iter()
            .flat_map(rows_of)
            .collect();
        let [CoreRow::Session(session)] = &rows[..] else {
            panic!("a session: {rows:?}");
        };
        assert_eq!(
            (
                session.git_repository_url.as_deref(),
                session.git_branch.as_deref()
            ),
            (expected, Some("main")),
            "{remote}"
        );
    }
}

#[test]
fn a_rollout_keeps_its_git_facts_context_window_and_time_to_first_token_in_columns() {
    let lines = [
        r#"{"timestamp":"2000-01-01T00:00:00.000Z","type":"session_meta","payload":{"id":"thread-1","cli_version":"0.169.0","git":{"commit_hash":"0123abc","branch":"fix/parser","repository_url":"https://example.com/org/repo.git"}}}"#,
        r#"{"timestamp":"2000-01-01T00:00:01.000Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn-1","model_context_window":258400}}"#,
        r#"{"timestamp":"2000-01-01T00:00:04.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-1","time_to_first_token_ms":840}}"#,
    ];
    let rows: Vec<CoreRow> = rollout_records(Path::new(TRANSCRIPT), &lines.join("\n"), 0)
        .iter()
        .flat_map(rows_of)
        .collect();
    let [
        CoreRow::Session(session),
        CoreRow::Turn(turn),
        CoreRow::TurnEnd(end),
    ] = &rows[..]
    else {
        panic!("a session, a turn and its end: {rows:?}");
    };
    assert_eq!(
        (
            session.git_branch.as_deref(),
            session.codex_git_commit.as_deref(),
            session.git_repository_url.as_deref(),
        ),
        (
            Some("fix/parser"),
            Some("0123abc"),
            Some("https://example.com/org/repo.git")
        )
    );
    assert_eq!(turn.codex_model_context_window, Some(258_400));
    assert_eq!(
        (end.codex_ttft_ms, end.header.attributes.is_empty()),
        (Some(840), true)
    );
}

#[test]
fn a_turn_that_completes_with_an_error_fails_and_one_aborted_with_it_stays_cancelled() {
    let end = |kind: &str, error: &str| {
        let line = format!(
            r#"{{"timestamp":"2000-01-01T00:00:04.000Z","type":"event_msg","payload":{{"type":"{kind}","turn_id":"turn-1","reason":"interrupted","error":{error}}}}}"#
        );
        rollout_records(Path::new(TRANSCRIPT), &line, 0)
            .iter()
            .flat_map(rows_of)
            .collect::<Vec<_>>()
    };
    let cases = [
        (
            "task_complete",
            r#"{"message":"We're overloaded.","codex_error_info":"server_overloaded"}"#,
            StepStatus::Error,
            (Some("server_overloaded"), None, None),
        ),
        (
            "task_complete",
            r#"{"message":"connection failed","codex_error_info":{"http_connection_failed":{"http_status_code":502}}}"#,
            StepStatus::Error,
            (Some("http_connection_failed"), Some(502), None),
        ),
        // The catch-all class, or none, leaves the message to tell failures apart.
        (
            "task_complete",
            r#"{"message":"Quota resets in 42 minutes","codex_error_info":"other"}"#,
            StepStatus::Error,
            (Some("other"), None, Some("Quota resets in <num> minutes")),
        ),
        (
            "task_complete",
            r#"{"message":"Quota resets in 42 minutes"}"#,
            StepStatus::Error,
            (None, None, Some("Quota resets in <num> minutes")),
        ),
        // Guardian's stop after too many denials, the one abort that carries an error: Codex
        // keeps the turn interrupted, so it is no failure.
        (
            "turn_aborted",
            r#"{"message":"m","codex_error_info":"too_many_denials"}"#,
            StepStatus::Cancelled,
            (Some("too_many_denials"), None, None),
        ),
    ];
    for (kind, error, status, (class, http_status, template)) in cases {
        let rows = end(kind, error);
        let (CoreRow::TurnEnd(turn_end), CoreRow::Error(failure)) = (&rows[0], &rows[1]) else {
            panic!("a turn end and its error: {rows:?}");
        };
        assert_eq!(turn_end.status, status, "{error}");
        assert_eq!(
            failure.header.event_id,
            EventId::derive_in(CoreTable::Error, owner(), &[&native("turn-1")])
        );
        assert_eq!(
            (
                failure.turn_id,
                failure.class.as_ref().map(ErrorClass::as_str),
                failure.http_status,
                failure.error_fingerprint,
            ),
            (
                Some(turn_id(&native("turn-1"))),
                class,
                http_status,
                (status == StepStatus::Error)
                    .then(|| failure.fingerprint(&HarnessKind::Codex, template)),
            ),
            "{error}"
        );
        let templates: Vec<_> = rows[2..]
            .iter()
            .map(|row| match row {
                CoreRow::ContentErrors(content) => &*content.message_template,
                other => panic!("a template, got {other:?}"),
            })
            .collect();
        assert_eq!(templates, Vec::from_iter(template), "{error}");
    }
    // A turn that ends without one keeps its status and writes no error.
    let aborted = end("turn_aborted", "null");
    assert!(matches!(&aborted[..], [CoreRow::TurnEnd(end)] if end.status == StepStatus::Cancelled));
}

#[test]
fn a_line_that_needs_its_thread_in_a_file_that_names_none_is_unmapped() {
    let cases = [
        (
            r#"{"timestamp":"2000-01-01T00:00:01.000Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn-1"}}"#,
            RecordOutcome::Unmapped,
        ),
        (
            r#"{"timestamp":"2000-01-01T00:00:02.000Z","type":"response_item","payload":{"type":"message","id":"msg-1","role":"user","content":[]}}"#,
            RecordOutcome::Unmapped,
        ),
        (
            r#"{"timestamp":"2000-01-01T00:00:03.000Z","type":"compacted","payload":{"message":"","compaction_response_id":"resp-c"}}"#,
            RecordOutcome::Skipped(FILE_CONTEXT),
        ),
        // The compaction's estimate.
        (
            r#"{"timestamp":"2000-01-01T00:00:04.000Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":0,"cached_input_tokens":0,"output_tokens":0,"reasoning_output_tokens":0,"total_tokens":3100}},"rate_limits":null}}"#,
            RecordOutcome::Unmapped,
        ),
        (
            r#"{"timestamp":"2000-01-01T00:00:05.000Z","type":"event_msg","payload":{"type":"token_count","info":null,"rate_limits":null}}"#,
            RecordOutcome::Skipped(USAGE_IN_TOKEN_USAGE_RECORD),
        ),
        (
            r#"{"timestamp":"2000-01-01T00:00:06.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-1"}}"#,
            RecordOutcome::Unmapped,
        ),
        (
            r#"{"timestamp":"2000-01-01T00:00:07.000Z","type":"event_msg","payload":{"type":"turn_aborted","turn_id":"turn-1"}}"#,
            RecordOutcome::Unmapped,
        ),
    ];
    let text: Vec<&str> = cases.iter().map(|(line, _)| *line).collect();
    let path = Path::new("/codex-home/sessions/2000/01/01/rollout-x.jsonl");
    let records = rollout_records(path, &text.join("\n"), 0);
    for (record, (line, expected)) in records.iter().zip(&cases) {
        assert_eq!(outcome(record), *expected, "{line}");
    }
    // A quota sample needs no thread.
    let limits = r#"{"timestamp":"2000-01-01T00:00:08.000Z","type":"event_msg","payload":{"type":"token_count","info":null,"rate_limits":{"primary":{"used_percent":1.0,"window_minutes":300,"resets_at":null}}}}"#;
    assert_eq!(
        outcome(&rollout_records(path, limits, 0)[0]),
        RecordOutcome::Mapped
    );
}

#[test]
fn a_threads_calls_sum_to_its_running_total_plus_its_compaction_calls() {
    // Codex's running totals leave compaction calls out, so the calls' sum is the last real
    // `token_count` total plus the calls the compactions name.
    let fixture = fixture();
    for (path, text) in &fixture.rollouts {
        let rows = normalize(&rollout_records(&fixture.home.join(path), text, 0));
        let compacted: Vec<_> = rows
            .iter()
            .filter_map(|row| match row {
                CoreRow::Compaction(compaction) => compaction.llm_call_id,
                _ => None,
            })
            .collect();
        let calls = calls(&rows);
        let input = |call: &&LlmCallRow| {
            let TokenBuckets {
                input_uncached,
                cache_read,
                cache_write_5m,
                ..
            } = call.tokens;
            [input_uncached, cache_read, cache_write_5m]
                .into_iter()
                .flatten()
                .sum::<u64>()
        };
        let sum: u64 = calls.iter().map(input).sum();
        let compaction_sum: u64 = calls
            .iter()
            .filter(|call| compacted.contains(&call_id(&call.request_id)))
            .map(input)
            .sum();
        let running_total = text
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|line| line["payload"]["type"] == "token_count")
            .filter(|line| line["payload"]["info"]["last_token_usage"]["input_tokens"] != 0)
            .filter_map(|line| {
                line["payload"]["info"]["total_token_usage"]["input_tokens"].as_u64()
            })
            .next_back()
            .expect("a running total");
        assert_eq!(sum, running_total + compaction_sum, "{}", path.display());
    }
}

#[test]
fn messages_take_their_turn_and_keep_their_content() {
    let rows = normalize(&all_rollout_records(&fixture()));
    let messages: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::Message(message) => Some(message),
            _ => None,
        })
        .collect();
    let roles: Vec<MessageRole> = messages.iter().map(|message| message.role).collect();
    assert!(roles.contains(&MessageRole::User) && roles.contains(&MessageRole::Assistant));
    assert!(messages.iter().all(|message| message.turn_id.is_some()));
    let contents = rows
        .iter()
        .filter(|row| row.table() == CoreTable::ContentMessages)
        .count();
    assert_eq!(contents, messages.len());
}

#[test]
fn no_message_names_a_call() {
    // An item names no response, and a stream that fails mid-response is retried in the same
    // turn with no usage record of its own (core/src/session/turn.rs:1840-1867), so an item's
    // place before a record doesn't name its call.
    let rows = normalize(&all_rollout_records(&fixture()));
    let (roles, links): (Vec<_>, Vec<_>) = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::Message(message) => Some((message.role, message.llm_call_id)),
            _ => None,
        })
        .unzip();
    assert!(roles.contains(&MessageRole::Assistant) && !calls(&rows).is_empty());
    assert!(links.iter().all(Option::is_none));
}

#[test]
fn a_message_is_injected_when_codex_wrote_it_and_a_reasoning_never_is() {
    let rows = normalize(&all_rollout_records(&fixture()));
    let marks: BTreeMap<&str, (MessageRole, Option<bool>)> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::Message(message) => Some((
                message.native_id.as_str(),
                (message.role, message.is_injected),
            )),
            _ => None,
        })
        .collect();
    let expected = [
        ("msg_4_permissions", (MessageRole::Developer, Some(true))),
        ("msg_4_agents_md", (MessageRole::User, Some(true))),
        ("msg_4_environment", (MessageRole::User, Some(true))),
        ("msg_user_turn-4-1", (MessageRole::User, Some(false))),
        ("msg_4_after", (MessageRole::Assistant, Some(false))),
        ("am_4", (MessageRole::Assistant, Some(true))),
    ];
    for (id, mark) in expected {
        assert_eq!(marks.get(id), Some(&mark), "{id}");
    }
    let reasoning_marks: BTreeSet<_> = marks
        .iter()
        .filter(|(id, _)| id.starts_with("rs_"))
        .map(|(_, mark)| *mark)
        .collect();
    assert_eq!(
        reasoning_marks,
        BTreeSet::from([(MessageRole::Assistant, Some(false))])
    );
}

#[test]
fn an_output_codex_injected_is_an_injected_user_message_and_no_other_output_is() {
    let context = r#"{"timestamp":"2000-01-01T00:00:01.000Z","type":"response_item","payload":{"type":"function_call_output","id":"fco_1","name":"t3_code","namespace":"agent","output":"Runtime.","internal_chat_message_metadata_passthrough":{"turn_id":"child-turn"}},"metadata":{"additional_context_tool_output":true}}"#;
    let plan_chunk = r#"{"timestamp":"2000-01-01T00:00:02.000Z","type":"response_item","payload":{"type":"function_call_output","id":"fco_2","name":"proposed_plan","namespace":"agent","output":"1. Build it.","internal_chat_message_metadata_passthrough":{"turn_id":"auto-compact-0"}}}"#;
    let standalone = r#"{"timestamp":"2000-01-01T00:00:03.000Z","type":"response_item","payload":{"type":"function_call_output","id":"fco_3","name":"t3_code","output":"ok"}}"#;
    let call_output = r#"{"timestamp":"2000-01-01T00:00:04.000Z","type":"response_item","payload":{"type":"function_call_output","call_id":"call_1","output":"ok"}}"#;
    let plan_tool_output = r#"{"timestamp":"2000-01-01T00:00:04.500Z","type":"response_item","payload":{"type":"function_call_output","id":"fco_4","call_id":"call_3","name":"proposed_plan","namespace":"agent","output":"ok"}}"#;
    // This module never parses the output of one it doesn't read, so it doesn't miss a missing one.
    let unread_output = r#"{"timestamp":"2000-01-01T00:00:05.000Z","type":"response_item","payload":{"type":"function_call_output","call_id":"call_2"}}"#;
    let records = rollout_records(
        Path::new(CHILD_ROLLOUT),
        &[
            context,
            plan_chunk,
            standalone,
            call_output,
            plan_tool_output,
            unread_output,
        ]
        .join("\n"),
        0,
    );
    let [context, plan_chunk, others @ ..] = &records[..] else {
        panic!("six records");
    };

    for (record, id, turn, text) in [
        (context, "fco_1", Some("child-turn"), "Runtime."),
        // Codex records a plan's chunks under an internal turn of its own, before the turn that
        // implements the plan (0.169.0: core/src/session/mod.rs:1649-1654, 3928-3931).
        (plan_chunk, "fco_2", Some("auto-compact-0"), "1. Build it."),
    ] {
        let [CoreRow::Message(message), CoreRow::ContentMessages(content)] = &rows_of(record)[..]
        else {
            panic!("a message and its content");
        };
        assert_eq!(
            (
                message.native_id.as_str(),
                message.role,
                message.is_injected
            ),
            (id, MessageRole::User, Some(true))
        );
        assert_eq!(message.turn_id, turn.map(|turn| turn_id(&native(turn))));
        assert_eq!(&*content.text, text);
    }
    for record in others {
        assert_eq!(
            outcomes(record),
            [MapOutcome::Skipped(TOOL_OUTPUT)],
            "{record:?}"
        );
    }
}

// Codex gives every item it records an id (0.169.0: core/src/session/mod.rs:592-601).
#[test]
fn an_injected_output_without_an_id_is_malformed() {
    let context = r#"{"timestamp":"2000-01-01T00:00:01.000Z","type":"response_item","payload":{"type":"function_call_output","name":"t3_code","output":"x"},"metadata":{"additional_context_tool_output":true}}"#;
    let plan_chunk = r#"{"timestamp":"2000-01-01T00:00:02.000Z","type":"response_item","payload":{"type":"function_call_output","name":"proposed_plan","namespace":"agent","output":"1. Build it."}}"#;
    let records = rollout_records(
        Path::new(CHILD_ROLLOUT),
        &[context, plan_chunk].join("\n"),
        0,
    );
    let [context, plan_chunk] = &records[..] else {
        panic!("two records");
    };
    for record in [context, plan_chunk] {
        assert_eq!(outcomes(record), [MapOutcome::Malformed], "{record:?}");
    }
}

#[test]
fn archived_and_decompressed_copies_of_a_rollout_collapse_onto_the_same_rows() {
    // Until the tailer resumes moved files, raw can hold a rollout under both its live and its
    // archived path; ids come from line content, so the copies key the same rows.
    let fixture = fixture();
    let (path, text) = fixture
        .rollouts
        .iter()
        .find(|(path, _)| path.starts_with("archived_sessions"))
        .expect("an archived rollout");
    let name = path.file_name().expect("a file name");
    let live = fixture.home.join("sessions/2000/01/01").join(name);
    let archived = rollout_records(&fixture.home.join(path), text, 0);
    // Codex compresses a rollout untouched for a week to `.jsonl.zst` (`AgentsView` #2274); a
    // decompressed copy keys the same rows too.
    let compressed = live.with_extension("jsonl.zst");
    let copies: Vec<RawRecord> = archived
        .iter()
        .cloned()
        .chain(rollout_records(&live, text, 500))
        .chain(rollout_records(&compressed, text, 1000))
        .collect();
    assert_eq!(normalize(&copies), normalize(&archived));
}

#[test]
fn copied_parent_history_writes_nothing_of_the_parents() {
    let rows = normalize(&rollout_records(
        Path::new(CHILD_ROLLOUT),
        &SUBAGENT_LINES.join("\n"),
        0,
    ));
    let kinds: Vec<CoreTable> = rows.iter().map(CoreRow::table).collect();
    assert_eq!(kinds, [CoreTable::Session, CoreTable::Turn]);
    let CoreRow::Session(session) = &rows[0] else {
        panic!("the child's session");
    };
    assert_eq!(
        (
            session.native_id.as_str(),
            session.relation,
            session.parent_session_id
        ),
        (
            "child",
            Some(Relation::Subagent),
            Some(session_id(&native("parent")))
        )
    );
    assert_eq!(session.root_session_id, Some(session_id(&native("root"))));
    assert_eq!(rows[1].turn_id(), Some(turn_id(&native("child-turn"))));
}

#[test]
fn a_forks_own_broken_session_meta_is_malformed_and_its_copied_lines_skipped() {
    let lines = [
        // The fork's own meta, without the time Codex always writes.
        r#"{"type":"session_meta","payload":{"id":"child","cli_version":"0.169.0","source":"vscode","forked_from_id":"parent"}}"#,
        r#"{"type":"session_meta","payload":{"id":"parent","cli_version":"0.169.0"}}"#,
        r#"{"timestamp":"2000-01-01T00:00:01.000Z","type":"session_meta","payload":{}}"#,
    ];
    let path = Path::new("/codex-home/sessions/2000/01/01/rollout-2000-01-01T00-00-00-child.jsonl");
    let outcomes: Vec<RecordOutcome> = rollout_records(path, &lines.join("\n"), 0)
        .iter()
        .map(outcome)
        .collect();
    let copied = RecordOutcome::Skipped(COPIED_HISTORY);
    assert_eq!(outcomes, [RecordOutcome::Malformed, copied, copied]);
}

#[test]
fn review_guardian_and_fork_children_name_their_parent() {
    // `AgentsView` #1656: review and guardian children are subagents with a top-level parent; a
    // fork that no subagent source names is a fork.
    let cases = [
        (
            r#""source":{"subagent":"review"},"parent_thread_id":"parent""#,
            Some(Relation::Subagent),
        ),
        (
            r#""source":{"subagent":{"other":"guardian"}},"thread_source":"guardian_review","parent_thread_id":"parent""#,
            Some(Relation::Subagent),
        ),
        (
            r#""source":"vscode","forked_from_id":"parent""#,
            Some(Relation::Fork),
        ),
        (r#""source":"cli""#, None),
    ];
    for (fields, relation) in cases {
        let line = format!(
            r#"{{"timestamp":"2000-01-01T00:00:00.000Z","type":"session_meta","payload":{{"id":"child","cli_version":"0.169.0",{fields}}}}}"#
        );
        let path =
            Path::new("/codex-home/sessions/2000/01/01/rollout-2000-01-01T00-00-00-child.jsonl");
        let rows = normalize(&rollout_records(path, &line, 0));
        let [CoreRow::Session(session)] = &rows[..] else {
            panic!("one session: {fields}");
        };
        let parent = relation.map(|_| session_id(&native("parent")));
        assert_eq!(
            (session.relation, session.parent_session_id),
            (relation, parent),
            "{fields}"
        );
    }
}

#[test]
fn a_subagent_session_keeps_its_role_under_either_name_and_an_empty_one_as_none() {
    for (fields, agent_type) in [
        (r#","agent_role":"explorer""#, Some("explorer")),
        (r#","agent_type":"worker""#, Some("worker")),
        (r#","agent_role":"""#, None),
        ("", None),
    ] {
        let line = format!(
            r#"{{"timestamp":"2000-01-01T00:00:00.000Z","type":"session_meta","payload":{{"id":"child","cli_version":"0.169.0","source":{{"subagent":{{"thread_spawn":{{"parent_thread_id":"parent"}}}}}}{fields}}}}}"#
        );
        let path =
            Path::new("/codex-home/sessions/2000/01/01/rollout-2000-01-01T00-00-00-child.jsonl");
        let rows = normalize(&rollout_records(path, &line, 0));
        let [CoreRow::Session(session)] = &rows[..] else {
            panic!("one session: {fields}");
        };
        assert_eq!(
            session
                .agent_type
                .as_ref()
                .map(scry_schema::AgentType::as_str),
            agent_type,
            "{fields}"
        );
    }
}

#[test]
fn a_fork_of_a_turnless_parent_writes_none_of_its_parents_history() {
    // `AgentsView` #1578: a fork's parent may have no turns, so its copied history is only the
    // parent's `session_meta` and settings, up to the fork's own settings.
    let rows = normalize(&rollout_records(
        Path::new(CHILD_ROLLOUT),
        &TURNLESS_FORK_LINES.join("\n"),
        0,
    ));
    let [CoreRow::Session(session), CoreRow::Turn(turn)] = &rows[..] else {
        panic!("the fork's session and turn: {rows:?}");
    };
    assert_eq!(
        (
            session.native_id.as_str(),
            session.relation,
            session.parent_session_id
        ),
        (
            "child",
            Some(Relation::Fork),
            Some(session_id(&native("parent")))
        )
    );
    assert_eq!(
        (turn.native_id.as_str(), turn.step.session_id),
        ("child-turn", session_id(&native("child")))
    );
}

#[test]
fn rate_limits_become_one_sample_per_window() {
    let rows = normalize(&all_rollout_records(&fixture()));
    let samples: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::QuotaSample(sample) => Some(sample),
            _ => None,
        })
        .collect();
    // One per call's `token_count`; the estimate after the compaction reports none.
    assert_eq!(samples.len(), fixture().calls.len() + other_calls().len());
    assert!(
        samples
            .iter()
            .all(|sample| sample.window.as_str() == "five_hour"
                && sample.codex_has_credits == Some(false)
                && sample.codex_plan_type.as_ref().map(CodexPlanType::as_str) == Some("plus")
                && sample.fetched_at != received())
    );
}

#[test]
fn response_completed_events_become_tier_facets_without_warm_ups() {
    let fixture = fixture();
    let rows = normalize(&otel_log_records(&fixture));
    let facets: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::LlmCallOtel(facet) => Some(facet),
            _ => None,
        })
        .collect();
    assert_eq!(facets.len(), fixture.calls.len() + other_calls().len());
    for facet in facets {
        let expected = (facet.session_id == session_id(&native("thread-1")))
            .then_some(Speed::Fast)
            .or(Some(Speed::Standard));
        assert_eq!(facet.requested_speed, expected);
    }
}

#[test]
fn a_response_completed_with_no_output_and_no_requested_tier_or_effort_is_a_warm_up() {
    let completed = |output: &str, stamp: Option<(&str, &str)>| {
        let attributes: BTreeMap<String, String> = [
            ("event.name", "codex.sse_event"),
            ("event.kind", "response.completed"),
            ("event.timestamp", "2026-11-02T17:00:00.000Z"),
            ("conversation.id", "c"),
            ("input_token_count", "1"),
            ("cached_token_count", "0"),
            ("output_token_count", output),
        ]
        .into_iter()
        .chain(stamp)
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect();
        outcome(&log(OTEL, 1, "", attributes, BTreeMap::new()))
    };
    assert_eq!(completed("0", None), RecordOutcome::Skipped(WARM_UP));
    // A request's own event carries what it requested, so a call with no output keeps its facet.
    for stamp in [
        ("model_reasoning_effort", "low"),
        ("service_tier", "priority"),
    ] {
        assert_eq!(
            completed("0", Some(stamp)),
            RecordOutcome::Mapped,
            "{stamp:?}"
        );
    }
    assert_eq!(completed("12", None), RecordOutcome::Mapped);
}

#[test]
fn otel_events_without_their_attributes_are_malformed_and_failed_tries_skipped() {
    let event = |name: &str, attributes: &[(&str, &str)]| {
        let mut attributes: BTreeMap<String, String> = attributes
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        attributes.insert("event.name".to_owned(), name.to_owned());
        outcome(&log(OTEL, 1, "", attributes, BTreeMap::new()))
    };
    assert_eq!(
        event("codex.sse_event", &[("event.kind", "response.completed")]),
        RecordOutcome::Malformed
    );
    assert_eq!(
        event(
            "codex.sse_event",
            &[
                ("event.kind", "response.completed"),
                ("error.message", "cut")
            ]
        ),
        RecordOutcome::Skipped(FAILED_TRY)
    );
    // The per-event timing log of a `response.completed`, beside the event that carries its usage.
    assert_eq!(
        event(
            "codex.sse_event",
            &[("event.kind", "response.completed"), ("duration_ms", "40")]
        ),
        RecordOutcome::Skipped(STREAM_EVENT)
    );
    // A completion with a duration whose usage lacks a count, or holds one it can't read.
    for output_tokens in [None, Some("x")] {
        let mut attributes = vec![
            ("event.kind", "response.completed"),
            ("conversation.id", "c"),
            ("event.timestamp", "2026-11-02T17:00:00.000Z"),
            ("input_token_count", "10"),
            ("cached_token_count", "0"),
            ("duration_ms", "40"),
        ];
        attributes.extend(output_tokens.map(|count| ("output_token_count", count)));
        assert_eq!(
            event("codex.sse_event", &attributes),
            RecordOutcome::Malformed,
            "{output_tokens:?}"
        );
    }
    assert_eq!(
        event(
            "codex.sse_event",
            &[("event.kind", "response.output_item.done")]
        ),
        RecordOutcome::Skipped(STREAM_EVENT)
    );
    assert_eq!(event("codex.user_prompt", &[]), RecordOutcome::Malformed);
    assert_eq!(
        event(
            "codex.user_prompt",
            &[
                ("conversation.id", "c"),
                ("event.timestamp", "2026-11-02T17:00:00.000Z"),
                ("prompt_length", "three"),
                ("prompt", "Hi.")
            ]
        ),
        RecordOutcome::Malformed
    );
    assert_eq!(event("codex.tool_result", &[]), RecordOutcome::Malformed);
    assert_eq!(
        event("codex.turn_cost", &[("turn.id", "t")]),
        RecordOutcome::Malformed
    );
    assert_eq!(
        event(
            "codex.turn_cost",
            &[
                ("conversation.id", "c"),
                ("turn.id", "t"),
                ("usage.estimated_usd", "1.+5")
            ]
        ),
        RecordOutcome::Malformed
    );
}

#[test]
fn a_tier_or_turn_cost_speed_names_its_speed() {
    for (tier, speed) in [
        ("priority", Some(Speed::Fast)),
        ("fast", Some(Speed::Fast)),
        ("ultrafast", Some(Speed::Ultrafast)),
        ("default", Some(Speed::Standard)),
        ("flex", Some(Speed::Standard)),
        ("standard", Some(Speed::Standard)),
        ("turbo", None),
    ] {
        assert_eq!(speed_of(tier), speed, "{tier}");
    }
}

#[test]
fn a_tier_facet_names_its_account_only_when_its_event_does() {
    let account = |account_id: Option<&str>| {
        let mut attributes: BTreeMap<String, String> = [
            ("event.name", "codex.sse_event"),
            ("event.kind", "response.completed"),
            ("conversation.id", "thread-1"),
            ("event.timestamp", "2030-01-01T00:00:00.000Z"),
            ("input_token_count", "1200"),
            ("cached_token_count", "0"),
            ("output_token_count", "300"),
        ]
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .into();
        if let Some(account_id) = account_id {
            attributes.insert("user.account_id".to_owned(), account_id.to_owned());
        }
        let rows = normalize(&[log(OTEL, 1, "", attributes, BTreeMap::new())]);
        let [CoreRow::LlmCallOtel(facet)] = &rows[..] else {
            panic!("one tier facet: {rows:?}");
        };
        facet.account.clone()
    };
    assert_eq!(account(Some("account-1")).as_deref(), Some("account-1"));
    assert_eq!(account(None), None);
    // An empty attribute names no account.
    assert_eq!(account(Some("")), None);
}

#[test]
fn a_tier_facet_keeps_its_email_and_its_senders_person_as_written() {
    let attributes: BTreeMap<String, String> = [
        ("event.name", "codex.sse_event"),
        ("event.kind", "response.completed"),
        ("conversation.id", "thread-1"),
        ("event.timestamp", "2030-01-01T00:00:00.000Z"),
        ("input_token_count", "1200"),
        ("cached_token_count", "0"),
        ("output_token_count", "300"),
        ("user.email", "someone@example.com"),
    ]
    .map(|(key, value)| (key.to_owned(), value.to_owned()))
    .into();
    let resource = BTreeMap::from([(envelope::PERSON.to_owned(), "person-1".to_owned())]);
    let rows = normalize(&[log(OTEL, 1, "", attributes, resource)]);
    let [CoreRow::LlmCallOtel(facet)] = &rows[..] else {
        panic!("one tier facet: {rows:?}");
    };
    assert_eq!(
        (facet.user_email.as_deref(), facet.person.as_deref()),
        (Some("someone@example.com"), Some("person-1"))
    );
}

#[test]
fn a_tier_facet_keeps_what_prices_its_call() {
    let attributes: BTreeMap<String, String> = [
        ("event.name", "codex.sse_event"),
        ("event.kind", "response.completed"),
        ("conversation.id", "thread-1"),
        ("event.timestamp", "2030-01-01T00:00:00.000Z"),
        ("model", "gpt-5.5"),
        ("model_reasoning_effort", "xhigh"),
        ("input_token_count", "1200"),
        ("cached_token_count", "0"),
        ("output_token_count", "300"),
        ("reasoning_token_count", "120"),
    ]
    .map(|(key, value)| (key.to_owned(), value.to_owned()))
    .into();
    let rows = normalize(&[log(OTEL, 1, "", attributes, BTreeMap::new())]);
    let [CoreRow::LlmCallOtel(facet)] = &rows[..] else {
        panic!("one tier facet: {rows:?}");
    };
    assert_eq!(
        (
            facet
                .requested_model
                .as_ref()
                .map(scry_schema::ModelId::as_str),
            facet
                .reasoning_effort
                .as_ref()
                .map(scry_schema::ReasoningEffort::as_str),
            facet.output_reasoning,
        ),
        (Some("gpt-5.5"), Some("xhigh"), Some(120))
    );
    // Reasoning stays out of the check, as it stays out of the call's buckets.
    assert_eq!(facet.check.output, Some(300));
}

#[test]
fn a_turn_cost_is_stored_in_nano_dollars_under_its_turn() {
    let attributes = [
        ("event.name", "codex.turn_cost"),
        ("conversation.id", "thread-1"),
        ("turn.id", "turn-1-1"),
        ("usage.estimated_usd", "0.0123456789"),
        ("speed", "priority"),
    ]
    .map(|(key, value)| (key.to_owned(), value.to_owned()));
    let rows = normalize(&[log(OTEL, 1, "", attributes.into(), BTreeMap::new())]);
    let [CoreRow::CodexTurnCost(cost)] = &rows[..] else {
        panic!("one turn cost: {rows:?}");
    };
    assert_eq!(cost.header.event_id, turn_id(&native("turn-1-1")).into());
    assert_eq!(
        (cost.cost_reported_nano_usd, cost.speed),
        (12_345_678, Some(Speed::Fast))
    );
}

#[test]
fn a_session_bills_by_its_start_events_provider_and_sign_in() {
    let attributes = [
        ("event.name", "codex.conversation_starts"),
        ("conversation.id", "thread-1"),
        ("provider_name", "OpenAI"),
        ("auth_mode", "Chatgpt"),
    ]
    .map(|(key, value)| (key.to_owned(), value.to_owned()));
    let rows = normalize(&[log(OTEL, 1, "", attributes.into(), BTreeMap::new())]);
    let [CoreRow::SessionBilling(billing)] = &rows[..] else {
        panic!("one billing row: {rows:?}");
    };
    assert_eq!(
        billing.header.event_id,
        session_id(&native("thread-1")).into()
    );
    assert_eq!(
        (
            billing.provider.as_ref().map(scry_schema::Provider::as_str),
            billing
                .auth_mode
                .as_ref()
                .map(scry_schema::AuthMode::as_str)
        ),
        (Some("OpenAI"), Some("Chatgpt"))
    );
}

/// A resumed thread starts again under the id it stored (core/src/session/session.rs:937, 1436),
/// repeating a stored fact, which counts as a duplicate.
#[test]
fn a_resumed_threads_second_start_counts_as_a_duplicate() {
    let attributes: BTreeMap<_, _> = [
        ("event.name", "codex.conversation_starts"),
        ("conversation.id", "thread-1"),
    ]
    .map(|(key, value)| (key.to_owned(), value.to_owned()))
    .into();
    let starts = |block| log(OTEL, block, "", attributes.clone(), BTreeMap::new());
    let row_keys = |record: &RawRecord| -> BTreeSet<_> {
        rows_of(record)
            .iter()
            .map(|row| (row.table(), row.header().tenant_id, row.header().event_id))
            .collect()
    };
    let (first, second) = (starts(1), starts(2));

    // The loop counts a mapped record none of whose rows is new as a duplicate.
    assert_eq!(outcome(&second), RecordOutcome::Mapped);
    assert!(!row_keys(&first).is_empty());
    assert_eq!(row_keys(&second), row_keys(&first));
}

/// A resumed thread ends at each shutdown, so each run's `SessionEnd` is its own row, and the
/// reader takes the latest; a resent run keeps its row, so it writes no second one.
#[test]
fn each_run_that_ends_a_thread_writes_its_own_end_and_a_resent_run_none() {
    let end = format!(
        r#"{{"hook_event_name":"SessionEnd","session_id":"root","turn_id":"","transcript_path":"{TRANSCRIPT}","cwd":"/work","reason":"other"}}"#
    );
    let runs = [hook(&end, Some("hook-1")), hook(&end, Some("hook-2"))];
    assert_eq!(
        test_util::check_no_duplicates(
            &scry_pipeline::Harness::normalizers(&crate::Codex::default()),
            &runs,
        ),
        [Some(RecordOutcome::Mapped), Some(RecordOutcome::Mapped)]
    );
    let ends: Vec<_> = normalize(&[runs[0].clone(), runs[1].clone(), runs[0].clone()])
        .into_iter()
        .filter_map(|row| match row {
            CoreRow::SessionEnd(end) => Some((end.header.event_id, end.session_id)),
            _ => None,
        })
        .collect();
    let thread = session_id(&native("thread-1"));
    let end_of = |run: &str| {
        EventId::derive_in(
            CoreTable::SessionEnd,
            owner(),
            &[&native("thread-1"), &native(run)],
        )
    };
    assert_eq!(
        ends,
        [(end_of("hook-1"), thread), (end_of("hook-2"), thread)]
    );
}

fn hook(payload: &str, hook_id: Option<&str>) -> RawRecord {
    let attributes = hook_id
        .map(|id| (envelope::HOOK_ID.to_owned(), id.to_owned()))
        .into_iter()
        .collect();
    log(HOOK, 1, payload, attributes, BTreeMap::new())
}

const TRANSCRIPT: &str =
    "/codex-home/sessions/2000/01/01/rollout-2000-01-01T00-00-00-thread-1.jsonl";

/// A `PostModelRequest` payload for turn `turn-1-1` of the thread [`TRANSCRIPT`] names.
fn post_model_request(status: &str, error: Option<&str>, token_usage: Option<&Value>) -> String {
    serde_json::json!({
        "hook_event_name": "PostModelRequest",
        "session_id": "root",
        "turn_id": "turn-1-1",
        "transcript_path": TRANSCRIPT,
        "status": status,
        "error": error,
        "token_usage": token_usage,
    })
    .to_string()
}

#[test]
fn failed_and_cancelled_tries_are_errors_keyed_on_their_hook() {
    let failed = post_model_request(
        "failed",
        Some("stream disconnected before completion: 502"),
        None,
    );
    let rows = normalize(&[hook(&failed, Some("hook-1"))]);
    let [CoreRow::Error(error), CoreRow::ContentErrors(content)] = &rows[..] else {
        panic!("one error and its template: {rows:?}");
    };
    assert_eq!(error.session_id, session_id(&native("thread-1")));
    assert_eq!(error.turn_id, Some(turn_id(&native("turn-1-1"))));
    // A try a retry may recover is no failure; its text is content, kept only as a template.
    assert_eq!(error.error_fingerprint, None);
    assert_eq!(
        error.header.attributes,
        BTreeMap::from([("codex.status".to_owned(), "failed".to_owned())])
    );
    assert_eq!(
        (content.header.event_id, &*content.message_template),
        (
            error.header.event_id,
            "stream disconnected before completion: <num>"
        )
    );
    // A resend keeps the hook's id, so it keys the same row; another try doesn't.
    assert_eq!(normalize(&[hook(&failed, Some("hook-1"))]), rows);
    assert_ne!(
        normalize(&[hook(&failed, Some("hook-2"))])[0]
            .header()
            .event_id,
        error.header.event_id
    );

    // Each status, and whether the try reported usage, against its row's status and whether
    // its cost is unknown.
    let usage =
        serde_json::json!({"input_tokens": 10, "cached_input_tokens": 0, "output_tokens": 0});
    let cases = [
        ("failed", None, Some(("failed", true))),
        ("failed", Some(&usage), Some(("failed", false))),
        ("cancelled", None, Some(("cancelled", true))),
        ("cancelled", Some(&usage), Some(("cancelled", false))),
        ("completed", None, None),
    ];
    for (status, token_usage, expected) in cases {
        let rows = normalize(&[hook(
            &post_model_request(status, None, token_usage),
            Some("hook-3"),
        )]);
        let errors: Vec<_> = rows
            .iter()
            .filter_map(|row| match row {
                CoreRow::Error(error) => Some((
                    error.header.attributes["codex.status"].as_str(),
                    error.is_cost_unknown,
                )),
                _ => None,
            })
            .collect();
        assert_eq!(errors, Vec::from_iter(expected), "{status}");
    }
    let completed = post_model_request("completed", None, None);
    // The tools module counts every hook as a hook run; the conversation module writes nothing
    // more.
    assert_eq!(rows_of(&hook(&completed, Some("hook-3"))), []);
    assert_eq!(
        outcome(&hook(&failed, None)),
        RecordOutcome::Malformed,
        "no scry.hook_id"
    );
}

/// Codex 0.172.0 fires the model-request hooks for a compaction's requests too, and names each
/// try's kind, request id and attempt number.
#[test]
fn a_compaction_try_keeps_its_kind_request_id_and_attempt_number() {
    let failed = serde_json::json!({
        "hook_event_name": "PostModelRequest",
        "kind": "foreground_compaction",
        "request_id": "request-1",
        "attempt_number": 2,
        "session_id": "root",
        "thread_id": "thread-1",
        "turn_id": "turn-1-1",
        "transcript_path": TRANSCRIPT,
        "status": "failed",
        "error": "boom",
        "token_usage": null,
        "response_id": null,
    })
    .to_string();
    let rows = normalize(&[hook(&failed, Some("hook-1"))]);
    let [CoreRow::Error(error), CoreRow::ContentErrors(_)] = &rows[..] else {
        panic!("one error and its template: {rows:?}");
    };
    assert_eq!(
        error.header.attributes,
        BTreeMap::from(
            [
                ("codex.status", "failed"),
                ("codex.kind", "foreground_compaction"),
                ("codex.request_id", "request-1"),
                ("codex.attempt_number", "2"),
            ]
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
        )
    );
}

#[test]
fn a_session_end_hook_ends_its_thread() {
    let end = format!(
        r#"{{"hook_event_name":"SessionEnd","session_id":"root","turn_id":"","transcript_path":"{TRANSCRIPT}","cwd":"/work","reason":"other"}}"#
    );
    let rows = normalize(&[hook(&end, Some("hook-1"))]);
    let [CoreRow::SessionEnd(end)] = &rows[..] else {
        panic!("one session end: {rows:?}");
    };
    assert_eq!(end.session_id, session_id(&native("thread-1")));
    assert_eq!(end.reason, None, "Codex's reason is always `other`");
}

/// A session end that no capture-hook run names can't be keyed apart from the session's other
/// ends.
#[test]
fn a_session_end_without_a_hook_id_is_malformed() {
    let end = format!(
        r#"{{"hook_event_name":"SessionEnd","session_id":"root","transcript_path":"{TRANSCRIPT}"}}"#
    );
    assert_eq!(outcome(&hook(&end, None)), RecordOutcome::Malformed);
}

/// A `SessionStart` payload of `thread`, whose `transcript_path` is null when it keeps no rollout
/// (core/src/session/mod.rs:5527-5539).
fn session_start(thread: &str, transcript_path: Option<&str>, source: &str) -> String {
    serde_json::json!({
        "hook_event_name": "SessionStart",
        "session_id": thread,
        "transcript_path": transcript_path,
        "cwd": "/work/repo",
        "model": "gpt-5.5",
        "permission_mode": "default",
        "source": source,
    })
    .to_string()
}

/// Every listed session's folder comes from a record that states it, including a thread with no
/// rollout, whose hooks are the only records that do.
#[test]
fn every_session_start_writes_its_threads_hook_facet_with_its_folder() {
    for (transcript, thread) in [(Some(TRANSCRIPT), "thread-1"), (None, "thread-9")] {
        for source in ["startup", "resume", "clear", "compact", "fork"] {
            let start = session_start(thread, transcript, source);
            let rows = rows_of(&hook(&start, Some("hook-1")));
            let [CoreRow::SessionHook(facet)] = &rows[..] else {
                panic!("one hook facet: {rows:?}");
            };
            assert_eq!(
                (facet.header.event_id, facet.cwd.as_str()),
                (session_id(&native(thread)).into(), "/work/repo"),
                "{thread} {source}"
            );
        }
    }
}

#[test]
fn an_ephemeral_threads_failed_tries_and_end_land_on_the_thread_its_hooks_name() {
    let failed = r#"{"hook_event_name":"PostModelRequest","session_id":"thread-9","turn_id":"turn-9","transcript_path":null,"status":"failed","error":"boom"}"#;
    let end = r#"{"hook_event_name":"SessionEnd","session_id":"thread-9","transcript_path":null,"reason":"other"}"#;
    // A subagent the ephemeral root spawned: `session_id` is the root, `agent_id` the child.
    let child_failed = r#"{"hook_event_name":"PostModelRequest","session_id":"thread-9","agent_id":"child-1","agent_type":"default","turn_id":"turn-8","transcript_path":null,"status":"failed","error":"boom"}"#;
    let rows = normalize(&[
        hook(failed, Some("hook-1")),
        hook(end, Some("hook-2")),
        hook(child_failed, Some("hook-3")),
    ]);
    let errors: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::Error(error) => Some((error.session_id, error.turn_id)),
            _ => None,
        })
        .collect();
    assert_eq!(
        errors,
        [
            (
                session_id(&native("thread-9")),
                Some(turn_id(&native("turn-9")))
            ),
            (
                session_id(&native("child-1")),
                Some(turn_id(&native("turn-8")))
            ),
        ]
    );
    let ends: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::SessionEnd(end) => Some(end.session_id),
            _ => None,
        })
        .collect();
    assert_eq!(ends, [session_id(&native("thread-9"))]);
}

#[test]
fn a_rate_limit_read_becomes_samples_with_its_account() {
    let answer = r#"{"id":2,"result":{"ordinaryUsageAllowed":true,"rateLimits":{"limitId":"codex","primary":{"usedPercent":12,"windowDurationMins":300,"resetsAt":946684800},"secondary":{"usedPercent":3,"windowDurationMins":10080,"resetsAt":947289600},"credits":{"hasCredits":true,"unlimited":false,"balance":null},"planType":"pro"}}}"#;
    let account = BTreeMap::from([(QUOTA_ACCOUNT.as_str().to_owned(), "acct-1".to_owned())]);
    let rows = normalize(&[log(QUOTA, 1, answer, account, BTreeMap::new())]);
    let samples: Vec<(&str, Option<u32>, Option<bool>)> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::QuotaSample(sample) => Some((
                sample.window.as_str(),
                sample.used_basis_points,
                sample.codex_is_ordinary_usage_allowed,
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        samples,
        [
            ("five_hour", Some(1200), Some(true)),
            ("seven_day", Some(300), Some(true))
        ]
    );
    assert!(rows.iter().all(|row| matches!(
        row,
        CoreRow::QuotaSample(sample)
            if sample.codex_plan_type.as_ref().map(CodexPlanType::as_str) == Some("pro")
                && sample.account.as_deref() == Some("acct-1")
    )));
    // An empty id names no account.
    let empty = BTreeMap::from([(QUOTA_ACCOUNT.as_str().to_owned(), String::new())]);
    let rows = normalize(&[log(QUOTA, 1, answer, empty, BTreeMap::new())]);
    assert!(rows.iter().all(|row| matches!(
        row,
        CoreRow::QuotaSample(sample) if sample.account.is_none()
    )));
    let refused = r#"{"id":2,"error":{"code":-32600,"message":"refused"}}"#;
    assert_eq!(
        outcome(&log(QUOTA, 1, refused, BTreeMap::new(), BTreeMap::new())),
        RecordOutcome::Malformed
    );
}

#[test]
fn a_rate_limit_read_whose_reset_is_past_what_clickhouse_stores_is_malformed() {
    let reset = |at: u64| {
        let answer = format!(
            r#"{{"id":2,"result":{{"rateLimits":{{"primary":{{"usedPercent":12,"resetsAt":{at}}}}}}}}}"#
        );
        outcome(&log(QUOTA, 1, &answer, BTreeMap::new(), BTreeMap::new()))
    };
    // A reset in 2027 maps; one in 2286 is past what a `DateTime64(9)` holds.
    assert_eq!(
        [reset(1_800_000_000), reset(10_000_000_000)],
        [RecordOutcome::Mapped, RecordOutcome::Malformed]
    );
}

#[test]
fn a_window_is_named_by_its_length_and_keeps_it_alike_from_a_rollout_and_a_poll() {
    let rollout = |primary: &str, secondary: &str| {
        let line = format!(
            r#"{{"timestamp":"2030-01-01T00:00:00.000Z","type":"event_msg","payload":{{"type":"token_count","info":null,"rate_limits":{{"primary":{{"used_percent":12.0,{primary}"resets_at":null}},"secondary":{{"used_percent":3.0,{secondary}"resets_at":null}}}}}}}}"#
        );
        let path = Path::new("/codex-home/sessions/2030/01/01/rollout-x.jsonl");
        rollout_records(path, &line, 0).remove(0)
    };
    let poll = |primary: &str, secondary: &str| {
        let answer = format!(
            r#"{{"id":2,"result":{{"rateLimits":{{"primary":{{"usedPercent":12,{primary}"resetsAt":null}},"secondary":{{"usedPercent":3,{secondary}"resetsAt":null}}}}}}}}"#
        );
        log(QUOTA, 1, &answer, BTreeMap::new(), BTreeMap::new())
    };
    let windows = |record: RawRecord| -> Vec<(String, Option<u64>)> {
        normalize(&[record])
            .iter()
            .filter_map(|row| match row {
                CoreRow::QuotaSample(sample) => {
                    Some((sample.window.as_str().to_owned(), sample.window_minutes))
                }
                _ => None,
            })
            .collect()
    };
    // Each length beside a secondary window with no length, which every case keeps by its slot.
    for (minutes, name) in [
        (Some(300), "five_hour"),
        (Some(301), "five_hour"),
        (Some(1_440), "one_day"),
        (Some(10_080), "seven_day"),
        (Some(43_200), "thirty_day"),
        (Some(525_600), "one_year"),
        (Some(4_320), "minutes_4320"),
        (Some(0), "minutes_0"),
        (None, "primary"),
    ] {
        let (in_rollout, in_poll) = minutes.map_or_else(Default::default, |minutes| {
            (
                format!(r#""window_minutes":{minutes},"#),
                format!(r#""windowDurationMins":{minutes},"#),
            )
        });
        let expected = vec![(name.to_owned(), minutes), ("secondary".to_owned(), None)];
        assert_eq!(
            windows(rollout(&in_rollout, "")),
            expected,
            "{minutes:?} in a rollout"
        );
        assert_eq!(
            windows(poll(&in_poll, "")),
            expected,
            "{minutes:?} in a poll"
        );
    } // Two windows whose lengths take one name are two samples.
    assert_eq!(
        windows(rollout(
            r#""window_minutes":300,"#,
            r#""window_minutes":290,"#
        )),
        [
            ("five_hour".to_owned(), Some(300)),
            ("five_hour".to_owned(), Some(290))
        ]
    );
}

#[test]
fn quota_samples_of_two_threads_accounts_limits_or_sources_at_one_instant_stay_apart() {
    // A rollout without a `limit_id` at the poll's own time, as older Codex versions write.
    let rollout_line = r#"{"timestamp":"2030-01-01T00:00:00.000Z","type":"event_msg","payload":{"type":"token_count","info":null,"rate_limits":{"primary":{"used_percent":12.0,"window_minutes":300,"resets_at":null}}}}"#;
    let rollout = |thread: &str| {
        let path =
            format!("/codex-home/sessions/2030/01/01/rollout-2030-01-01T00-00-00-{thread}.jsonl");
        rollout_records(Path::new(&path), rollout_line, 0)
    };
    let poll = |account: &str, limit: &str| {
        let answer = format!(
            r#"{{"id":2,"result":{{"rateLimits":{{"limitId":"{limit}","primary":{{"usedPercent":12,"windowDurationMins":300,"resetsAt":null}}}}}}}}"#
        );
        let account = BTreeMap::from([(QUOTA_ACCOUNT.as_str().to_owned(), account.to_owned())]);
        log(QUOTA, 1, &answer, account, BTreeMap::new())
    };
    let sample_ids = |records: &[RawRecord]| -> Vec<scry_schema::EventId> {
        normalize(records)
            .iter()
            .map(|row| row.header().event_id)
            .collect()
    };
    let cases = [
        (
            "two threads",
            [rollout("thread-1"), rollout("thread-2")].concat(),
        ),
        (
            "two accounts",
            vec![poll("acct-1", "codex"), poll("acct-2", "codex")],
        ),
        (
            "two limits of one account",
            vec![poll("acct-1", "codex"), poll("acct-1", "codex_other")],
        ),
        // Neither names a thread or an account, so only the source tells them apart.
        (
            "a rollout and a poll",
            [
                rollout_records(
                    Path::new("/codex-home/sessions/2030/01/01/rollout-x.jsonl"),
                    rollout_line,
                    0,
                ),
                vec![log(
                    QUOTA,
                    1,
                    r#"{"id":2,"result":{"rateLimits":{"primary":{"usedPercent":12,"windowDurationMins":300,"resetsAt":null}}}}"#,
                    BTreeMap::new(),
                    BTreeMap::new(),
                )],
            ]
            .concat(),
        ),
    ];
    for (case, records) in cases {
        assert_eq!(sample_ids(&records).len(), 2, "{case}");
    }
    // The rollout's percent as basis points.
    assert!(normalize(&rollout("thread-1")).iter().all(|row| matches!(
        row,
        CoreRow::QuotaSample(sample) if sample.used_basis_points == Some(1_200)
    )));
    // The same thread's sample from an archived copy keys the same row.
    let archived = rollout_records(
        Path::new("/codex-home/archived_sessions/rollout-2030-01-01T00-00-00-thread-1.jsonl"),
        rollout_line,
        0,
    );
    assert_eq!(sample_ids(&archived), sample_ids(&rollout("thread-1")));
}

proptest! {
    #[test]
    fn map_never_panics(body in any::<String>(), value in any::<String>()) {
        let attributes: BTreeMap<String, String> = [
            "event.name", "event.kind", "conversation.id", "event.timestamp", "turn.id",
            "usage.estimated_usd", "input_token_count", "output_token_count",
            "cached_token_count", envelope::HOOK_ID, envelope::OFFSET, envelope::FILE,
        ]
        .into_iter()
        .map(|key| (key.to_owned(), value.clone()))
        .collect();
        for stream in crate::calls::STREAMS{
            let _=(stream.read)(&log(stream.stream,1,&body,attributes.clone(),attributes.clone()));
        }
        for stream in [ROLLOUT, OTEL, HOOK, QUOTA] {
            let _ = outcomes(&log(stream, 1, &body, attributes.clone(), attributes.clone()));
        }
    }

    #[test]
    fn map_never_panics_on_a_span(
        name in prop_oneof![
            Just("try_run_sampling_request".to_owned()),
            Just("codex.sampling".to_owned()),
            Just("receiving_stream".to_owned()),
            Just("handle_responses".to_owned()),
            any::<String>(),
        ],
        value in prop_oneof![any::<u64>().prop_map(|count| count.to_string()), any::<String>()],
        ids in any::<(u128, u64, Option<u64>)>(),
        start in any::<i64>(),
        duration_ns in any::<u64>(),
    ) {
        let attributes: BTreeMap<String, String> = [
            "turn_id", "turn.id", "conversation.id", "gen_ai.usage.input_tokens",
            "gen_ai.usage.cache_read.input_tokens", "gen_ai.usage.cache_write.input_tokens",
            "gen_ai.usage.output_tokens",
        ]
        .into_iter()
        .map(|key| (key.to_owned(), value.clone()))
        .collect();
        let (trace, span, parent) = ids;
        let signal = RawSignal::Span(Box::new(scry_pipeline::RawSpan {
            start: DateTime::from_timestamp_nanos(start),
            duration_ns,
            trace_id: format!("{trace:032x}").parse().expect("a valid trace id"),
            span_id: format!("{span:016x}").parse().expect("a valid span id"),
            parent_span_id: parent.map(|parent| format!("{parent:016x}").parse().expect("a valid span id")),
            name,
            status_code: String::new(),
            attributes,
            events: Box::new([]),
        }));
        let _ = outcomes(&record(OTEL, 1, BTreeMap::new(), signal));
    }
}

/// The generator's rollout lines with their file context, OTel log events and spans.
pub(crate) fn fixture_records() -> Vec<RawRecord> {
    let fixture = fixture();
    let mut records = all_rollout_records(&fixture);
    records.extend(otel_log_records(&fixture));
    records.extend(otel_span_records(&fixture));
    records
}

/// Every row the generator's rollouts, OTel log events and a failed and an ending hook map to.
pub(crate) fn fixture_rows() -> Vec<CoreRow> {
    let fixture = fixture();
    let failed = post_model_request("failed", Some("cut"), None);
    let end = format!(
        r#"{{"hook_event_name":"SessionEnd","session_id":"thread-1","turn_id":"","transcript_path":"{TRANSCRIPT}","reason":"other"}}"#
    );
    let records: Vec<RawRecord> = all_rollout_records(&fixture)
        .into_iter()
        .chain(otel_log_records(&fixture))
        .chain([hook(&failed, Some("hook-1")), hook(&end, Some("hook-2"))])
        .collect();
    normalize(&records)
}

#[test]
fn the_tier_join_attaches_every_fixture_call_to_its_response_completed() {
    let fixture = fixture();
    let rows = fixture_rows();
    let tier = TierOf::new();
    let sessions: std::collections::BTreeSet<_> = calls(&rows)
        .iter()
        .map(|call| call.step.session_id)
        .collect();
    let mut attached = Vec::new();
    for session in sessions {
        let unit = scry_schema::Unit::Session(session);
        let unit_rows: Vec<CoreRow> = rows
            .iter()
            .filter(|row| {
                tier.reads().contains(&row.table()) && row.unit(tier.unit()) == Some(unit)
            })
            .cloned()
            .collect();
        for link in tier.link(&scry_pipeline::LinkInput {
            unit,
            rows: &unit_rows,
            related: &[],
            raw: scry_pipeline::RawLines::Read(&[]),
        }) {
            let scry_schema::Link::Edge {
                kind: scry_schema::EdgeKind::TierOf,
                child,
                parent,
            } = link
            else {
                panic!("only tier edges: {link:?}");
            };
            attached.push((child, parent));
        }
    }
    attached.sort_unstable();

    // Each call's own `response.completed`, keyed on its thread and the call's time.
    let other = other_calls();
    let mut expected: Vec<_> = fixture
        .calls
        .iter()
        .chain(&other)
        .map(|call| {
            let at = native(&call.time.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string());
            let facet = scry_schema::EventId::derive_in(
                CoreTable::LlmCallOtel,
                super::owner(),
                &[&call.thread_id, &at],
            );
            (facet, call_id(&call.response_id).into())
        })
        .collect();
    expected.sort_unstable();
    assert_eq!(attached, expected);
    assert!(
        other.iter().any(|call| call.usage.cache_write > 0),
        "a call that writes to the cache attaches by that bucket too"
    );
}

/// The fixture's OTLP spans as raw records, in export order, each with its resource.
fn otel_span_records(fixture: &Fixture) -> Vec<RawRecord> {
    let nanos = |value: &Value| -> i64 {
        value
            .as_str()
            .and_then(|text| text.parse().ok())
            .expect("a time in nanoseconds")
    };
    let resources = fixture.traces["resourceSpans"]
        .as_array()
        .expect("resources");
    resources
        .iter()
        .flat_map(|resource| {
            let spans = resource["scopeSpans"][0]["spans"]
                .as_array()
                .expect("spans");
            spans.iter().map(move |span| (resource, span))
        })
        .enumerate()
        .map(|(index, (resource, span))| {
            let start = nanos(&span["startTimeUnixNano"]);
            let attributes = attribute_map(&span["attributes"]);
            let signal = RawSignal::Span(Box::new(scry_pipeline::RawSpan {
                start: DateTime::from_timestamp_nanos(start),
                duration_ns: u64::try_from(nanos(&span["endTimeUnixNano"]) - start)
                    .expect("a span ends after it starts"),
                trace_id: span["traceId"]
                    .as_str()
                    .expect("a trace")
                    .parse()
                    .expect("valid"),
                span_id: span["spanId"]
                    .as_str()
                    .expect("a span")
                    .parse()
                    .expect("valid"),
                parent_span_id: span["parentSpanId"]
                    .as_str()
                    .map(|id| id.parse().expect("valid")),
                name: span["name"].as_str().expect("a name").to_owned(),
                status_code: String::new(),
                attributes,
                events: Box::new([]),
            }));
            let resource = attribute_map(&resource["resource"]["attributes"]);
            record(OTEL, 20_000 + index as u64, resource, signal)
        })
        .collect()
}

#[test]
fn a_fixture_otel_record_keeps_the_resource_it_was_exported_under() {
    let fixture = fixture();
    let records: Vec<RawRecord> = otel_log_records(&fixture)
        .into_iter()
        .chain(otel_span_records(&fixture))
        .collect();
    let services: std::collections::BTreeSet<Option<&str>> = records
        .iter()
        .map(|record| record.resource.get("service.name").map(String::as_str))
        .collect();
    assert_eq!(
        services,
        [
            Some("codex-app-server"),
            Some("codex_cli_rs"),
            Some("codex_exec")
        ]
        .into()
    );
}

/// What the span linker decided over every turn of `rows`, each turn read as the store reads it:
/// the turn's own rows, and every stored span in the turn's traces, in no particular order.
#[derive(Debug, Default, PartialEq, Eq)]
struct SpanJoin {
    /// Each attached span's call, by the span.
    attached: BTreeMap<scry_schema::EventId, scry_schema::EventId>,
    /// Flagged usage spans.
    flagged: BTreeSet<EventId>,
    /// Calls left without a span facet, compaction calls aside.
    calls_without_facet: usize,
}

fn span_join(rows: &[CoreRow]) -> SpanJoin {
    let linker = SpanOf::new();
    let units: std::collections::BTreeSet<scry_schema::Unit> = rows
        .iter()
        .filter(|row| row.table() == CoreTable::Turn)
        .filter_map(|row| row.unit(scry_schema::UnitKind::Turn))
        .collect();
    let mut join = SpanJoin::default();
    for unit in units {
        let scry_schema::Unit::Turn { turn, .. } = unit else {
            continue;
        };
        let traces: std::collections::BTreeSet<_> = rows
            .iter()
            .filter_map(|row| match row {
                CoreRow::CodexLlmCallSpan(span) if span.turn_id == Some(turn) => {
                    Some(span.trace_id.clone())
                }
                _ => None,
            })
            .collect();
        let mut unit_rows: Vec<CoreRow> = rows
            .iter()
            .filter(|row| match row {
                CoreRow::CodexLlmCallSpan(span) => traces.contains(&span.trace_id),
                _ => linker.reads().contains(&row.table()) && row.unit(linker.unit()) == Some(unit),
            })
            .cloned()
            .collect();
        // The store returns a unit's rows in no defined order.
        unit_rows.reverse();
        for link in linker.link(&scry_pipeline::LinkInput {
            unit,
            rows: &unit_rows,
            related: &[],
            raw: scry_pipeline::RawLines::Read(&[]),
        }) {
            match link {
                scry_schema::Link::Edge {
                    kind: scry_schema::EdgeKind::SpanOf,
                    child,
                    parent,
                } => {
                    let earlier = join.attached.insert(child, parent);
                    assert_eq!(earlier, None, "a span attached twice");
                }
                scry_schema::Link::Mark {
                    kind: scry_schema::MarkKind::FlaggedSpan,
                    child,
                } => {
                    assert!(join.flagged.insert(child), "a span flagged twice");
                }
                other => panic!("only span edges and flags: {other:?}"),
            }
        }
    }
    let compaction_calls: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::Compaction(compaction) => compaction.llm_call_id.map(Into::into),
            _ => None,
        })
        .collect();
    let attached_calls: std::collections::BTreeSet<_> = join.attached.values().copied().collect();
    join.calls_without_facet = calls(rows)
        .iter()
        .map(|call| call.header.event_id)
        .filter(|call| !compaction_calls.contains(call) && !attached_calls.contains(call))
        .count();
    join
}

/// Each stored span of a try that made a call, and that call, as the fixture labels the try's
/// usage span: the usage span, the `receiving_stream` above it, the try above that and the try's
/// `codex.sampling`.
fn true_calls(
    fixture: &Fixture,
    rows: &[CoreRow],
) -> BTreeMap<scry_schema::EventId, scry_schema::EventId> {
    let spans: Vec<&scry_schema::CodexLlmCallSpanRow> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::CodexLlmCallSpan(span) => Some(&**span),
            _ => None,
        })
        .collect();
    let parent_of = |span: &scry_schema::CodexLlmCallSpanRow| {
        spans
            .iter()
            .copied()
            .find(|parent| {
                parent.trace_id == span.trace_id
                    && Some(&parent.span_id) == span.parent_span_id.as_ref()
            })
            .expect("a parent span")
    };
    let mut truth = BTreeMap::new();
    for usage in spans
        .iter()
        .filter(|span| span.kind == scry_schema::CodexSpanKind::HandleResponsesUsage)
    {
        let response_id =
            &fixture.usage_span_calls[&(usage.trace_id.clone(), usage.span_id.clone())];
        let receiving = parent_of(usage);
        let try_span = parent_of(receiving);
        let sampling = spans
            .iter()
            .find(|span| {
                span.kind == scry_schema::CodexSpanKind::Sampling
                    && span.trace_id == try_span.trace_id
                    && span.parent_span_id.as_ref() == Some(&try_span.span_id)
            })
            .expect("the try's codex.sampling span");
        assert_eq!(
            (receiving.kind, try_span.kind),
            (
                scry_schema::CodexSpanKind::ReceivingStream,
                scry_schema::CodexSpanKind::TryRunSamplingRequest
            )
        );
        for span in [usage, &receiving, &try_span, sampling] {
            truth.insert(span.header.event_id, call_id(response_id).into());
        }
    }
    truth
}

#[test]
fn the_codex_join_fixture_attaches_every_try_to_its_call() {
    // The fourth rollout's turn holds a compaction between its two tries, whose call runs under
    // no try.
    let fixture = fixture();
    let records: Vec<RawRecord> = all_rollout_records(&fixture)
        .into_iter()
        .chain(otel_span_records(&fixture))
        .collect();
    let rows = normalize(&records);
    // Each span ends where Codex's export says.
    let ends: BTreeMap<&str, i64> = fixture.traces["resourceSpans"]
        .as_array()
        .expect("resources")
        .iter()
        .flat_map(|resource| {
            resource["scopeSpans"][0]["spans"]
                .as_array()
                .expect("spans")
        })
        .map(|span| {
            let end = span["endTimeUnixNano"]
                .as_str()
                .and_then(|end| end.parse().ok());
            (
                span["spanId"].as_str().expect("an id"),
                end.expect("an end"),
            )
        })
        .collect();
    assert!(rows.iter().all(|row| match row {
        CoreRow::CodexLlmCallSpan(span) => {
            span.end_time.timestamp_nanos_opt() == Some(ends[span.span_id.as_str()])
        }
        _ => true,
    }));
    let join = span_join(&rows);
    assert_eq!((join.flagged.len(), join.calls_without_facet), (0, 0));
    let truth = true_calls(&fixture, &rows);
    assert_eq!(truth.len(), 4 * (fixture.calls.len() + 2));
    assert_eq!(join.attached, truth);
    let cache_writer = call_id(&native("resp-4-before"));
    assert!(
        calls(&rows)
            .iter()
            .any(|call| call.header.event_id == cache_writer.into()
                && call.tokens.cache_write_5m > Some(0)),
        "a call that writes to the cache"
    );
    assert!(
        join.attached
            .values()
            .any(|call| *call == cache_writer.into())
    );
}

fn first_turn_calls() -> [EventId; 3] {
    ["resp-1-1-1", "resp-1-1-2", "resp-1-1-3"].map(|id| EventId::from(call_id(&native(id))))
}

#[test]
fn missing_streams_recover_only_the_surviving_unique_tries() {
    use scry_schema::CodexSpanKind;

    let rows = normalize(&fixture_records());
    let truth = true_calls(&fixture(), &rows);
    let ids = first_turn_calls();
    // Independently lose whole chains, all but sampling, or just the usage leaf.
    let mask_end = 1_u32 << ids.len();
    for lost in 0..mask_end {
        for leaves in 0..mask_end {
            if lost & leaves != 0 {
                continue;
            }
            for keep_sampling in [false, true] {
                // Start each deletion from the full fixture and its independent labels.
                let mut retained = rows.clone();
                retained.retain(|row| {
                    let CoreRow::CodexLlmCallSpan(span) = row else {
                        return true;
                    };
                    let Some(index) = ids
                        .iter()
                        .position(|id| truth.get(&span.header.event_id) == Some(id))
                    else {
                        return true;
                    };
                    if lost & (1 << index) != 0 {
                        return keep_sampling && span.kind == CodexSpanKind::Sampling;
                    }
                    leaves & (1 << index) == 0 || span.kind != CodexSpanKind::HandleResponsesUsage
                });

                let mut expected = truth.clone();
                for (index, id) in ids.iter().enumerate() {
                    let bit = 1 << index;
                    let missing = (lost | leaves) & bit != 0;
                    let earlier = bit - 1;
                    let only_leaf_loss = leaves & earlier != 0 && lost & earlier == 0;
                    if missing || only_leaf_loss {
                        expected.retain(|_, call| call != id);
                    }
                }
                let flagged: BTreeSet<_> = retained
                    .iter()
                    .filter_map(|row| match row {
                        CoreRow::CodexLlmCallSpan(span)
                            if span.kind == CodexSpanKind::HandleResponsesUsage
                                && !expected.contains_key(&span.header.event_id) =>
                        {
                            Some(span.header.event_id)
                        }
                        _ => None,
                    })
                    .collect();
                let join = span_join(&retained);
                assert_eq!(
                    join.attached, expected,
                    "lost {lost:b}, leaves {leaves:b}, sampling {keep_sampling}"
                );
                assert_eq!(join.flagged, flagged);
                assert_eq!(
                    join.calls_without_facet,
                    (lost | leaves).count_ones() as usize + flagged.len()
                );
            }
        }
    }
}

#[test]
fn extra_usage_cannot_hide_a_missing_stream() {
    let mut rows = normalize(&fixture_records());
    let mut truth = true_calls(&fixture(), &rows);
    let [first, second, third] = first_turn_calls();
    rows.retain(|row| truth.get(&row.header().event_id) != Some(&second));
    let mut extra = rows
        .iter()
        .find_map(|row| match row {
            CoreRow::CodexLlmCallSpan(span)
                if span.kind == scry_schema::CodexSpanKind::HandleResponsesUsage
                    && truth.get(&span.header.event_id) == Some(&first) =>
            {
                Some(span.clone())
            }
            _ => None,
        })
        .expect("the first usage");
    let original_id = extra.header.event_id;
    extra.span_id = "0000000000000001".parse().expect("a span id");
    extra.header.event_id = EventId::for_span(
        CoreTable::CodexLlmCallSpan,
        owner(),
        &extra.trace_id,
        &extra.span_id,
    );
    let extra_id = extra.header.event_id;
    rows.push(CoreRow::CodexLlmCallSpan(extra));
    truth.retain(|_, call| ![first, second].contains(call));
    let mut flagged = BTreeSet::from([original_id, extra_id]);
    let join = span_join(&rows);
    assert_eq!(join.attached, truth);
    assert_eq!(join.flagged, flagged);

    // An ambiguous try still counts toward uniqueness on the usage side.
    let mut collision = rows.clone();
    let third_usage = rows
        .iter()
        .find_map(|row| match row {
            CoreRow::CodexLlmCallSpan(span)
                if span.kind == scry_schema::CodexSpanKind::HandleResponsesUsage
                    && truth.get(&span.header.event_id) == Some(&third) =>
            {
                Some(span)
            }
            _ => None,
        })
        .expect("the third usage");
    assert!(flagged.insert(third_usage.header.event_id));
    for row in &mut collision {
        if let CoreRow::CodexLlmCallSpan(span) = row
            && span.header.event_id == extra_id
        {
            span.check = third_usage.check;
        }
    }
    truth.retain(|_, call| *call != third);
    let join = span_join(&collision);
    assert_eq!(join.attached, truth);
    assert_eq!(join.flagged, flagged);

    // The third call still needs positive timing because it is the second numbered try.
    for row in &mut rows {
        if let CoreRow::LlmCall(call) = row
            && call.header.event_id == third
        {
            call.step.end_time = None;
        }
    }
    let join = span_join(&rows);
    assert_eq!(join.flagged, flagged);
    assert_eq!(join.attached, truth);
}

#[test]
fn a_displaced_try_needs_the_recorded_completion_inside_its_parent() {
    use scry_schema::CodexSpanKind;

    let mut rows = normalize(&fixture_records());
    let mut truth = true_calls(&fixture(), &rows);
    let [first, second, _] = first_turn_calls();
    rows.retain(|row| truth.get(&row.header().event_id) != Some(&first));
    truth.retain(|_, call| *call != first);
    let end = calls(&rows)
        .into_iter()
        .find(|call| call.header.event_id == second)
        .and_then(|call| call.step.end_time)
        .expect("a recorded completion");
    let parent = rows
        .iter()
        .find_map(|row| match row {
            CoreRow::CodexLlmCallSpan(span)
                if span.kind == CodexSpanKind::TryRunSamplingRequest
                    && truth.get(&span.header.event_id) == Some(&second) =>
            {
                Some(span.header.event_id)
            }
            _ => None,
        })
        .expect("the second try");

    let tick = TimeDelta::milliseconds(1);
    for (completion, first, last, is_match) in [
        (Some(end), end - tick, end, true),
        (Some(end), end, end + tick, true),
        (None, end - tick, end, false),
        (Some(end), end - tick * 2, end - tick, false),
        (Some(end), end + tick, end + tick * 2, false),
    ] {
        // Vary only the second pair and keep the baseline rows and labels for the next case.
        let mut changed = rows.clone();
        for row in &mut changed {
            match row {
                CoreRow::LlmCall(call) if call.header.event_id == second => {
                    call.step.end_time = completion;
                }
                CoreRow::CodexLlmCallSpan(span) if span.header.event_id == parent => {
                    span.start_time = first;
                    span.end_time = last;
                }
                _ => {}
            }
        }
        let mut expected = truth.clone();
        if !is_match {
            expected.retain(|_, call| *call != second);
        }
        let join = span_join(&changed);
        assert_eq!(join.attached, expected);
        assert_eq!(join.flagged.len(), usize::from(!is_match));
    }

    // The sampling child still supplies the turn, but cannot prove the parent interval.
    rows.retain(|row| row.header().event_id != parent);
    truth.retain(|_, call| *call != second);
    assert_eq!(span_join(&rows).attached, truth);
}

struct TwinTurn {
    rows: Vec<CoreRow>,
    truth: BTreeMap<EventId, EventId>,
    ids: [EventId; 3],
}

#[test]
fn a_twin_cannot_claim_a_completion_in_its_first_millisecond() {
    use scry_schema::CodexSpanKind;

    let TwinTurn {
        mut rows,
        mut truth,
        ids: [first, second, third],
    } = twin_turn();
    let completion = calls(&rows)
        .into_iter()
        .find(|call| call.header.event_id == second)
        .and_then(|call| call.step.end_time)
        .expect("the earlier twin's completion");
    // Only the earlier twin's rollout and the later twin's spans survive.
    // The later twin's try and stream open in the earlier completion's millisecond.
    rows.retain_mut(|row| match row {
        CoreRow::LlmCall(call) => call.header.event_id != third,
        CoreRow::CodexLlmCallSpan(span) => match truth.get(&span.header.event_id) {
            Some(&id) if [first, second].contains(&id) => false,
            Some(&id) if id == third && span.kind != CodexSpanKind::HandleResponsesUsage => {
                span.start_time = completion;
                true
            }
            _ => true,
        },
        _ => true,
    });
    truth.retain(|_, call| ![first, second, third].contains(call));
    let join = span_join(&rows);
    assert_eq!(join.flagged.len(), 1);
    assert_eq!(join.attached, truth);
}

#[test]
fn a_stream_without_usage_can_still_own_the_completion() {
    use scry_schema::CodexSpanKind::{ReceivingStream, Sampling, TryRunSamplingRequest};

    assert_competing_try_blocks_link(&[TryRunSamplingRequest, Sampling, ReceivingStream]);
}

#[test]
fn a_try_without_a_stream_can_still_own_the_completion() {
    use scry_schema::CodexSpanKind::{HandleResponsesUsage, Sampling, TryRunSamplingRequest};

    assert_competing_try_blocks_link(&[TryRunSamplingRequest, Sampling, HandleResponsesUsage]);
    assert_competing_try_blocks_link(&[TryRunSamplingRequest]);
    assert_competing_try_blocks_link(&[Sampling]);
}

fn assert_competing_try_blocks_link(surviving: &[scry_schema::CodexSpanKind]) {
    let TwinTurn {
        mut rows,
        mut truth,
        ids: [first, second, third],
    } = twin_turn();
    let completion = calls(&rows)
        .into_iter()
        .find(|call| call.header.event_id == third)
        .and_then(|call| call.step.end_time)
        .expect("the later twin's completion");
    let mut earlier_usage = None;
    // Lose the first chain, the earlier twin's rollout and part of the later twin's chain.
    rows.retain_mut(|row| match row {
        CoreRow::LlmCall(call) => call.header.event_id != second,
        CoreRow::CodexLlmCallSpan(span) => match truth.get(&span.header.event_id) {
            Some(&id) if id == first => false,
            Some(&id) if id == second => {
                if span.kind == scry_schema::CodexSpanKind::HandleResponsesUsage {
                    earlier_usage = Some(span.header.event_id);
                }
                span.end_time = completion + TimeDelta::milliseconds(1);
                true
            }
            Some(&id) if id == third => surviving.contains(&span.kind),
            _ => true,
        },
        _ => true,
    });
    truth.retain(|_, call| ![first, second, third].contains(call));
    let join = span_join(&rows);
    let rejected = earlier_usage.expect("the earlier twin's usage");
    assert_eq!(join.flagged, BTreeSet::from([rejected]));
    assert_eq!(join.attached, truth);
}

#[test]
fn a_missing_stream_cannot_resolve_displaced_twins() {
    let TwinTurn {
        mut rows,
        mut truth,
        ids,
    } = twin_turn();
    rows.retain(|row| truth.get(&row.header().event_id) != Some(&ids[0]));
    truth.retain(|_, call| !ids.contains(call));
    let join = span_join(&rows);
    assert_eq!(join.attached, truth);
    assert_eq!((join.flagged.len(), join.calls_without_facet), (2, 3));
}

#[test]
fn neither_of_two_crossing_displaced_tries_attaches() {
    let mut rows = normalize(&fixture_records());
    let mut truth = true_calls(&fixture(), &rows);
    let [first, second, third] = first_turn_calls();
    rows.retain(|row| truth.get(&row.header().event_id) != Some(&first));

    // Put another call with no spans at the front so both surviving tries are displaced.
    let mut earlier = calls(&rows)
        .into_iter()
        .find(|call| call.header.event_id == first)
        .expect("first call")
        .clone();
    earlier.request_id = native("resp-earlier");
    earlier.header.event_id = call_id(&earlier.request_id).into();
    earlier.header.ts -= TimeDelta::seconds(1);
    earlier.step.end_time = Some(earlier.header.ts);
    earlier.tokens.output = Some(101);
    rows.push(CoreRow::LlmCall(Box::new(earlier)));
    truth.retain(|_, call| *call != first);
    assert_eq!(span_join(&rows).attached, truth);

    // The third try now starts before the second. Both still contain their completions.
    for row in &mut rows {
        if let CoreRow::CodexLlmCallSpan(span) = row
            && truth.get(&span.header.event_id) == Some(&third)
            && span.kind == scry_schema::CodexSpanKind::TryRunSamplingRequest
        {
            span.start_time -= TimeDelta::seconds(2);
        }
    }
    truth.retain(|_, call| ![second, third].contains(call));
    let join = span_join(&rows);
    assert_eq!(join.attached, truth);
    assert_eq!((join.flagged.len(), join.calls_without_facet), (2, 4));
}

fn twin_turn() -> TwinTurn {
    let fixture = fixture();
    let mut rows = normalize(&fixture_records());
    let truth = true_calls(&fixture, &rows);
    // The first turn has three calls. Give the last two identical buckets.
    let ids = first_turn_calls();
    let twins = &ids[1..];
    let tokens = calls(&rows)
        .into_iter()
        .find(|call| call.header.event_id == ids[1])
        .expect("the first twin")
        .tokens;
    for row in &mut rows {
        match row {
            CoreRow::LlmCall(call) if twins.contains(&call.header.event_id) => call.tokens = tokens,
            CoreRow::CodexLlmCallSpan(span)
                if span.kind == scry_schema::CodexSpanKind::HandleResponsesUsage
                    && twins.contains(&truth[&span.header.event_id]) =>
            {
                span.check = super::token_check(tokens);
            }
            _ => {}
        }
    }

    TwinTurn { rows, truth, ids }
}

#[test]
fn a_missing_twin_usage_flags_the_surviving_try_instead_of_guessing_its_call() {
    let TwinTurn { rows, truth, ids } = twin_turn();
    let twins = &ids[1..];
    // Each one-sided deletion starts from the complete fixture and its independent truth map.
    for kept in 0_u32..8 {
        let mut retained = rows.clone();
        retained.retain(|row| match row {
            CoreRow::CodexLlmCallSpan(span)
                if span.kind == scry_schema::CodexSpanKind::HandleResponsesUsage =>
            {
                let call = truth[&span.header.event_id];
                ids.iter()
                    .position(|id| *id == call)
                    .is_none_or(|index| kept & (1 << index) != 0)
            }
            _ => true,
        });
        let join = span_join(&retained);
        // The first call stands alone. Both twins need their usage and the preceding position.
        let mut expected = truth.clone();
        expected.retain(|_, call| match *call {
            id if id == ids[0] => kept & 0b001 != 0,
            id if twins.contains(&id) => kept == 0b111,
            _ => true,
        });
        assert_eq!(join.attached, expected, "retained usage {kept:03b}");
        let attached = usize::from(kept & 0b001 != 0) + 2 * usize::from(kept == 0b111);
        assert_eq!(join.calls_without_facet, 3 - attached);
        assert_eq!(join.flagged.len(), kept.count_ones() as usize - attached);

        // Losing rollout calls instead shifts the same pairs in the opposite direction.
        let mut fewer_calls = rows.clone();
        fewer_calls.retain(|row| match row {
            CoreRow::LlmCall(call) => ids
                .iter()
                .position(|id| *id == call.header.event_id)
                .is_none_or(|index| kept & (1 << index) != 0),
            _ => true,
        });
        let join = span_join(&fewer_calls);
        assert_eq!(join.attached, expected, "retained calls {kept:03b}");
        assert_eq!(
            join.calls_without_facet,
            kept.count_ones() as usize - attached
        );
        assert_eq!(join.flagged.len(), 3 - attached);
    }
}

#[test]
fn losing_different_calls_and_usage_never_moves_spans_to_another_call() {
    let TwinTurn { rows, truth, ids } = twin_turn();
    let first_turn = EventId::from(turn_id(&native("turn-1-1")));
    for calls in 0_u32..8 {
        for usage in 0_u32..8 {
            let kept = |mask: u32, call| {
                ids.iter()
                    .position(|id| *id == call)
                    .is_some_and(|index| mask & (1 << index) != 0)
            };
            // The linker needs owned rows. Keep only this turn, including every parent span.
            let retained: Vec<_> = rows
                .iter()
                .filter(|row| match row {
                    CoreRow::Turn(turn) => turn.header.event_id == first_turn,
                    CoreRow::LlmCall(call) => kept(calls, call.header.event_id),
                    CoreRow::CodexLlmCallSpan(span) => {
                        let mask = if span.kind == scry_schema::CodexSpanKind::HandleResponsesUsage
                        {
                            usage
                        } else {
                            0b111
                        };
                        truth
                            .get(&span.header.event_id)
                            .is_some_and(|&call| kept(mask, call))
                    }
                    _ => false,
                })
                .cloned()
                .collect();
            let join = span_join(&retained);
            // The distinct first pair survives independently. Both twins require the same
            // positions and counts, even when the same number of different twins survived.
            let expected: BTreeMap<_, _> = truth
                .iter()
                .filter(|&(_, &call)| {
                    kept(calls & usage, call) && (call == ids[0] || calls == usage)
                })
                .map(|(&span, &call)| (span, call))
                .collect();
            assert_eq!(
                join.attached, expected,
                "calls {calls:03b}, usage {usage:03b}"
            );
            let attached = expected.len() / 4;
            assert_eq!(
                join.calls_without_facet,
                calls.count_ones() as usize - attached
            );
            assert_eq!(join.flagged.len(), usage.count_ones() as usize - attached);
        }
    }
}

#[test]
fn an_ambiguous_pair_leaves_the_later_call_at_its_own_position() {
    let mut rows = normalize(&fixture_records());
    let mut expected = true_calls(&fixture(), &rows);
    let [first, second] =
        ["resp-1-1-1", "resp-1-1-2"].map(|id| EventId::from(call_id(&native(id))));
    // Two identical rollout calls, but only the second usage matches their buckets.
    let tokens = calls(&rows)
        .into_iter()
        .find(|call| call.header.event_id == second)
        .expect("the second call")
        .tokens;
    for row in &mut rows {
        if let CoreRow::LlmCall(call) = row
            && call.header.event_id == first
        {
            call.tokens = tokens;
        }
    }
    expected.retain(|_, call| ![first, second].contains(call));
    let join = span_join(&rows);
    assert_eq!(join.attached, expected);
    assert_eq!((join.flagged.len(), join.calls_without_facet), (2, 2));
}

#[test]
fn a_lost_try_never_attaches_another_call() {
    // Each usage span lost in turn. A loss shifts the turn's later tries, which the token check
    // flags; a lost last try flags nothing and shows only as a call without a facet.
    let fixture = fixture();
    let rollout = all_rollout_records(&fixture);
    let spans = otel_span_records(&fixture);
    let all_rows = normalize(
        &rollout
            .iter()
            .cloned()
            .chain(spans.iter().cloned())
            .collect::<Vec<_>>(),
    );
    let truth = true_calls(&fixture, &all_rows);
    let other = other_calls();
    let all_calls: Vec<&Call> = fixture.calls.iter().chain(&other).collect();
    let usage_records: Vec<(usize, &NativeId)> = spans
        .iter()
        .enumerate()
        .filter_map(|(index, record)| match &record.signal {
            RawSignal::Span(span) if span.attributes.contains_key("gen_ai.usage.input_tokens") => {
                let key = (span.trace_id.clone(), span.span_id.clone());
                Some((index, &fixture.usage_span_calls[&key]))
            }
            _ => None,
        })
        .collect();
    assert_eq!(usage_records.len(), fixture.usage_span_calls.len());
    for (dropped, lost_call) in usage_records {
        // The calls of the lost try's turn after its own that a try made.
        let lost = all_calls
            .iter()
            .find(|call| call.response_id == *lost_call)
            .expect("the lost try's call");
        let later = all_calls
            .iter()
            .filter(|call| {
                call.turn_id == lost.turn_id
                    && call.time > lost.time
                    && fixture
                        .usage_span_calls
                        .values()
                        .any(|id| *id == call.response_id)
            })
            .count();
        let records: Vec<RawRecord> = rollout
            .iter()
            .cloned()
            .chain(
                spans
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| *index != dropped)
                    .map(|(_, record)| record.clone()),
            )
            .collect();
        let join = span_join(&normalize(&records));
        for (span, call) in &join.attached {
            assert_eq!(*call, truth[span], "{lost_call}: a wrong attachment");
        }
        assert_eq!(
            (join.flagged.len(), join.calls_without_facet),
            (later, later + 1),
            "{lost_call}"
        );
    }
}

#[test]
fn a_message_takes_the_turn_it_names_over_the_started_one() {
    let lines = [
        r#"{"timestamp":"2000-01-01T00:00:00.000Z","type":"session_meta","payload":{"id":"thread-1","cli_version":"0.169.0"}}"#,
        r#"{"timestamp":"2000-01-01T00:00:01.000Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn-started"}}"#,
        r#"{"timestamp":"2000-01-01T00:00:02.000Z","type":"response_item","payload":{"type":"message","id":"msg-1","role":"user","content":[{"type":"input_text","text":"hi"}],"internal_chat_message_metadata_passthrough":{"turn_id":"turn-named"}}}"#,
        r#"{"timestamp":"2000-01-01T00:00:03.000Z","type":"response_item","payload":{"type":"message","id":"msg-2","role":"assistant","content":[{"type":"output_text","text":"hello"}]}}"#,
    ];
    let rows = normalize(&rollout_records(
        Path::new(TRANSCRIPT),
        &lines.join("\n"),
        0,
    ));
    let turns: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::Message(message) => Some((message.native_id.to_string(), message.turn_id)),
            _ => None,
        })
        .collect();
    assert_eq!(
        turns,
        [
            ("msg-1".to_owned(), Some(turn_id(&native("turn-named")))),
            ("msg-2".to_owned(), Some(turn_id(&native("turn-started"))))
        ]
    );
}

#[test]
fn a_message_is_keyed_on_its_own_id_alone() {
    // Codex gives every message its own id, so the same message in two threads' rollouts is one.
    let line = r#"{"timestamp":"2000-01-01T00:00:02.000Z","type":"response_item","payload":{"type":"message","id":"msg-1","role":"user","content":[{"type":"input_text","text":"hi"}]}}"#;
    let message_ids = |thread: &str| -> Vec<scry_schema::EventId> {
        let path =
            format!("/codex-home/sessions/2000/01/01/rollout-2000-01-01T00-00-00-{thread}.jsonl");
        normalize(&rollout_records(Path::new(&path), line, 0))
            .iter()
            .filter(|row| row.table() == CoreTable::Message)
            .map(|row| row.header().event_id)
            .collect()
    };
    let expected =
        scry_schema::EventId::derive_in(CoreTable::Message, super::owner(), &[&native("msg-1")]);
    assert_eq!(message_ids("thread-1"), [expected]);
    assert_eq!(message_ids("thread-2"), [expected]);
}

#[test]
fn an_otel_prompt_is_a_turnless_user_message_with_its_text_or_marked_withheld() {
    let rows = normalize(&otel_log_records(&fixture()));
    let thread = session_id(&native("thread-5"));
    let contents: BTreeMap<EventId, (&str, &str)> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::ContentMessages(content) => {
                Some((content.header.event_id, (&*content.blocks, &*content.text)))
            }
            _ => None,
        })
        .collect();
    let prompts: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::Message(message) if message.session_id == thread => Some((
                message.role,
                message.turn_id,
                contents.get(&message.header.event_id).copied(),
                message
                    .withheld
                    .as_ref()
                    .map(|withheld| (withheld.by.as_str(), withheld.length)),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        prompts,
        [
            (
                MessageRole::User,
                None,
                Some((
                    r#"[{"text":"Rename the helper.","type":"text"}]"#,
                    "Rename the helper."
                )),
                None
            ),
            (
                MessageRole::User,
                None,
                None,
                Some(("otel.log_user_prompt", 24))
            ),
        ]
    );
}

#[test]
fn an_otel_prompt_is_keyed_on_its_thread_and_record_time() {
    let prompt_id = |thread: &str, logged_at: DateTime<Utc>| -> EventId {
        let mut record = user_prompt("[REDACTED]", "3");
        if let RawSignal::Log(log) = &mut record.signal {
            log.timestamp = logged_at;
            log.attributes
                .insert("conversation.id".to_owned(), thread.to_owned());
        }
        let rows = rows_of(&record);
        let [row] = rows.as_slice() else {
            panic!("one row: {rows:?}");
        };
        row.header().event_id
    };
    let first = prompt_id("thread-1", received());
    // A re-sent or replayed record keys the same row. Two inputs Codex accepts from one batch
    // share a millisecond of `event.timestamp` and may share a length, but not a record time.
    assert_eq!(prompt_id("thread-1", received()), first);
    assert_ne!(
        prompt_id("thread-1", received() + TimeDelta::nanoseconds(1)),
        first
    );
    assert_ne!(prompt_id("thread-2", received()), first);
}

/// A `codex.user_prompt` of thread `thread-1` logging `prompt` and its `length`.
pub(crate) fn user_prompt(prompt: &str, length: &str) -> RawRecord {
    let attributes = [
        ("event.name", "codex.user_prompt"),
        ("conversation.id", "thread-1"),
        ("event.timestamp", "2026-11-05T17:00:00.000Z"),
        ("prompt_length", length),
        ("prompt", prompt),
    ]
    .map(|(key, value)| (key.to_owned(), value.to_owned()))
    .into();
    log(OTEL, 1, "", attributes, BTreeMap::new())
}

#[test]
fn an_otel_prompt_is_withheld_only_when_codex_redacted_text_it_counted() {
    // Each class of prompt Codex logs (otel/src/events/session_telemetry.rs:1152-1185): text
    // sent, text redacted, and an input with no text item, with the setting off or on.
    let cases = [
        ("Hi.", "3", Some("Hi."), None),
        ("[REDACTED]", "24", None, Some(24)),
        ("[REDACTED]", "0", None, None),
        ("", "0", None, None),
    ];
    for (prompt, length, content, withheld_length) in cases {
        let rows = rows_of(&user_prompt(prompt, length));
        let message = rows
            .iter()
            .find_map(|row| match row {
                CoreRow::Message(message) => Some(message),
                _ => None,
            })
            .expect("a message");
        let text = rows.iter().find_map(|row| match row {
            CoreRow::ContentMessages(content) => Some(&*content.text),
            _ => None,
        });
        assert_eq!(
            (
                text,
                message.withheld.as_ref().map(|withheld| withheld.length)
            ),
            (content, withheld_length),
            "{prompt:?} of length {length}"
        );
    }
}

#[test]
fn a_message_with_content_is_never_marked_withheld() {
    let rows = fixture_rows();
    let with_content: BTreeSet<EventId> = rows
        .iter()
        .filter(|row| row.table() == CoreTable::ContentMessages)
        .map(|row| row.header().event_id)
        .collect();
    let messages: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::Message(message) => Some(message),
            _ => None,
        })
        .collect();
    assert!(messages.iter().any(|message| message.withheld.is_some()));
    for message in messages {
        if message.withheld.is_some() {
            assert!(
                !with_content.contains(&message.header.event_id),
                "{}",
                message.native_id
            );
        }
    }
}

#[test]
fn agent_mail_keeps_the_readable_blocks_and_leaves_the_ciphertext_in_raw() {
    let lines = [
        r#"{"timestamp":"2000-01-01T00:00:00.000Z","type":"session_meta","payload":{"id":"thread-1","cli_version":"0.177.3"}}"#,
        r#"{"timestamp":"2000-01-01T00:00:01.000Z","type":"response_item","payload":{"type":"agent_message","id":"am_1","author":"/root","recipient":"/root/worker","content":[{"type":"input_text","text":"Sender: /root"},{"type":"encrypted_content","encrypted_content":"opaque"}],"internal_chat_message_metadata_passthrough":{"turn_id":"turn-1"}}}"#,
    ];
    let records = rollout_records(Path::new(TRANSCRIPT), &lines.join("\n"), 0);
    let record = &records[1];
    assert_eq!(outcome(record), RecordOutcome::Mapped);
    let [CoreRow::Message(message), CoreRow::ContentMessages(content)] = &rows_of(record)[..]
    else {
        panic!("a message and its content");
    };
    assert_eq!(message.native_id.as_str(), "am_1");
    assert_eq!(message.turn_id, Some(turn_id(&native("turn-1"))));
    assert_eq!(&*content.text, "Sender: /root");
    assert_eq!(
        &*content.blocks,
        r#"[{"text":"Sender: /root","type":"input_text"}]"#
    );
    let extra: Vec<_> = normalizers()
        .iter()
        .filter_map(|normalizer| {
            scry_pipeline::Normalized::new(normalizer.as_ref(), record).counted
        })
        .flat_map(|counted| counted.extra_fields)
        .map(|field| field.path)
        .collect();
    assert_eq!(extra, ["payload.author", "payload.recipient"]);
}

#[test]
fn reasoning_is_an_assistant_message_of_its_summary_and_raw_text_without_its_ciphertext() {
    let lines = [
        r#"{"timestamp":"2000-01-01T00:00:00.000Z","type":"session_meta","payload":{"id":"thread-1","cli_version":"0.169.0"}}"#,
        r#"{"timestamp":"2000-01-01T00:00:01.000Z","type":"response_item","payload":{"type":"reasoning","id":"rs_1","summary":[{"type":"summary_text","text":"Plan."}],"content":[{"type":"reasoning_text","text":"Think."}],"encrypted_content":"c2VjcmV0","internal_chat_message_metadata_passthrough":{"turn_id":"turn-1"}}}"#,
    ];
    let rows = normalize(&rollout_records(
        Path::new(TRANSCRIPT),
        &lines.join("\n"),
        0,
    ));
    let messages: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::Message(message) => {
                Some((message.native_id.to_string(), message.role, message.turn_id))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        messages,
        [(
            "rs_1".to_owned(),
            MessageRole::Assistant,
            Some(turn_id(&native("turn-1")))
        )]
    );
    let contents: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::ContentMessages(content) => {
                Some((content.blocks.to_string(), content.text.to_string()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        contents,
        [(
            r#"[{"text":"Plan.","type":"summary_text"},{"text":"Think.","type":"reasoning_text"}]"#
                .to_owned(),
            "Plan.\nThink.".to_owned()
        )]
    );
}

#[test]
fn a_handle_responses_span_without_usage_is_skipped() {
    // Codex opens one per stream event; only the last carries the usage.
    let mut record = otel_span_records(&fixture())
        .into_iter()
        .find(|record| matches!(&record.signal, RawSignal::Span(span) if span.attributes.contains_key("gen_ai.usage.input_tokens")))
        .expect("a usage span");
    let RawSignal::Span(span) = &mut record.signal else {
        panic!("a span");
    };
    span.attributes
        .retain(|key, _| !key.starts_with("gen_ai.usage."));
    assert_eq!(outcome(&record), RecordOutcome::Skipped(STREAM_EVENT_SPAN));
}

#[test]
fn a_sampling_span_that_ends_past_what_clickhouse_stores_is_malformed() {
    let sampling = otel_span_records(&fixture())
        .into_iter()
        .find(|record| matches!(&record.signal, RawSignal::Span(span) if span.name == "codex.sampling"))
        .expect("a sampling span");
    assert_eq!(outcome(&sampling), RecordOutcome::Mapped);
    // Past an `i64` of nanoseconds, and 292 years, which from the fixture's 2000 passes 2262,
    // the last year a `DateTime64(9)` holds.
    for duration_ns in [u64::MAX, i64::MAX.cast_unsigned()] {
        let mut record = sampling.clone();
        let RawSignal::Span(span) = &mut record.signal else {
            panic!("a span");
        };
        span.duration_ns = duration_ns;
        assert_eq!(outcome(&record), RecordOutcome::Malformed, "{duration_ns}");
    }
}

#[test]
fn a_try_found_by_its_try_span_or_its_sampling_span_alone_still_attaches() {
    let fixture = fixture();
    let rollout = all_rollout_records(&fixture);
    let spans = otel_span_records(&fixture);
    let truth = true_calls(
        &fixture,
        &normalize(&[rollout.clone(), spans.clone()].concat()),
    );
    for lost in ["try_run_sampling_request", "codex.sampling"] {
        let kept = spans
            .iter()
            .filter(|record| !matches!(&record.signal, RawSignal::Span(span) if span.name == lost))
            .cloned();
        let join = span_join(&normalize(
            &rollout.iter().cloned().chain(kept).collect::<Vec<_>>(),
        ));
        // Every try's spans but the lost one, each on its own call.
        assert_eq!(
            (join.flagged.len(), join.attached.len()),
            (0, truth.len() / 4 * 3),
            "{lost}"
        );
        for (span, call) in &join.attached {
            assert_eq!(*call, truth[span], "{lost}");
        }
    }
}

#[test]
fn a_turn_is_marked_with_who_its_trigger_says_started_it() {
    let started = |attribution: &str| {
        let line = format!(
            r#"{{"timestamp":"2000-01-01T00:00:01.000Z","type":"event_msg","payload":{{"type":"task_started","turn_id":"turn-1"{attribution}}}}}"#
        );
        let lines = [
            r#"{"timestamp":"2000-01-01T00:00:00.000Z","type":"session_meta","payload":{"id":"thread-1","cli_version":"0.169.0"}}"#,
            &line,
        ];
        normalize(&rollout_records(
            Path::new(TRANSCRIPT),
            &lines.join("\n"),
            0,
        ))
        .into_iter()
        .find_map(|row| match row {
            CoreRow::Turn(turn) => Some(turn.started_by),
            _ => None,
        })
        .expect("a turn row")
    };
    let trigger = |name: &str| {
        format!(r#","turn_attribution":{{"turn_id":"turn-1","turn_trigger":"{name}"}}"#)
    };
    for (name, starter) in [
        ("user", Some(TurnStarter::Person)),
        ("exec", Some(TurnStarter::Person)),
        ("queue", Some(TurnStarter::Person)),
        ("realtime", Some(TurnStarter::Harness)),
        ("goal", Some(TurnStarter::Harness)),
        ("guardian_review", Some(TurnStarter::Harness)),
        ("memory_consolidation", Some(TurnStarter::Harness)),
        ("daemon_recovery", Some(TurnStarter::Harness)),
        ("automation", Some(TurnStarter::Harness)),
        ("mcp_event", Some(TurnStarter::Harness)),
        ("automation_cron_scheduled", Some(TurnStarter::Harness)),
        ("automation_cron_run_now", Some(TurnStarter::Harness)),
        ("automation_heartbeat_scheduled", Some(TurnStarter::Harness)),
        ("automation_heartbeat_run_now", Some(TurnStarter::Harness)),
        ("agent", Some(TurnStarter::Harness)),
        ("a_new_trigger", None),
    ] {
        assert_eq!(started(&trigger(name)), starter, "{name}");
    }
    // A client that names no trigger, and an older record without the attribution.
    assert_eq!(
        started(r#","turn_attribution":{"turn_id":"turn-1","turn_trigger":null}"#),
        None
    );
    assert_eq!(started(""), None);
    // A turn started on behalf of another inherits its trigger, but no person started it.
    for attribution in [
        r#","turn_attribution":{"turn_id":"turn-1","turn_trigger":"user","parent_turn_id":"turn-0"}"#,
        r#","turn_attribution":{"turn_id":"turn-1","turn_trigger":null,"parent_turn_id":"turn-0","initiating_agent_path":"/root"}"#,
    ] {
        assert_eq!(
            started(attribution),
            Some(TurnStarter::Harness),
            "{attribution}"
        );
    }
    assert_eq!(
        started(
            r#","turn_attribution":{"turn_id":"turn-1","turn_trigger":"user","parent_turn_id":null}"#
        ),
        Some(TurnStarter::Person)
    );
}

#[test]
fn a_calls_model_is_its_own_records_before_the_turns() {
    let requested = |model: &str| {
        let line = format!(
            r#"{{"timestamp":"2000-01-01T00:00:02.000Z","type":"token_usage_record","payload":{{"thread_id":"thread-1","turn_id":"turn-1","session_id":"thread-1","root_turn_id":"turn-1","response_id":"resp-1"{model},"usage":{{"input_tokens":3,"cached_input_tokens":0,"output_tokens":2,"reasoning_output_tokens":0,"total_tokens":5}}}}}}"#
        );
        let lines = [
            r#"{"timestamp":"2000-01-01T00:00:00.000Z","type":"session_meta","payload":{"id":"thread-1","cli_version":"0.180.0"}}"#,
            r#"{"timestamp":"2000-01-01T00:00:01.000Z","type":"turn_context","payload":{"turn_id":"turn-1","model":"gpt-turn"}}"#,
            &line,
        ];
        normalize(&rollout_records(
            Path::new(TRANSCRIPT),
            &lines.join("\n"),
            0,
        ))
        .into_iter()
        .find_map(|row| match row {
            CoreRow::LlmCall(call) => Some(call.requested_model),
            _ => None,
        })
        .expect("a call row")
        .map(|model| model.to_string())
    };
    assert_eq!(
        requested(r#","model":"gpt-request""#).as_deref(),
        Some("gpt-request")
    );
    assert_eq!(requested("").as_deref(), Some("gpt-turn"));
}

// A session's replay reads the records `Harness::ids` places in the session and writes only the
// session's rows of them.
#[test]
fn every_row_names_the_session_its_record_names() {
    let fixture = fixture();
    let failed = post_model_request("failed", Some("cut"), None);
    let end = format!(
        r#"{{"hook_event_name":"SessionEnd","session_id":"thread-1","turn_id":"","transcript_path":"{TRANSCRIPT}","reason":"other"}}"#
    );
    let records = all_rollout_records(&fixture)
        .into_iter()
        .chain(otel_log_records(&fixture))
        .chain(otel_span_records(&fixture))
        .chain([hook(&failed, Some("hook-1")), hook(&end, Some("hook-2"))])
        .chain(
            fixture
                .hooks
                .iter()
                .enumerate()
                .map(|(index, payload)| hook(payload, Some(&format!("hook-fixture-{index}")))),
        )
        // A parent, and a subagent and a fork that copy its history: a copied line that
        // wrote a row would key it again under the child's session.
        .chain(rollout_records(
            Path::new(&CHILD_ROLLOUT.replace("child", "parent")),
            &SUBAGENT_LINES[1..4].join("\n"),
            50_000,
        ))
        .chain(rollout_records(
            Path::new(CHILD_ROLLOUT),
            &SUBAGENT_LINES.join("\n"),
            100_000,
        ))
        .chain(rollout_records(
            Path::new(&CHILD_ROLLOUT.replace("child", "fork")),
            &TURNLESS_FORK_LINES.join("\n").replace("child", "fork"),
            200_000,
        ));
    let records: Vec<_> = records.collect();
    scry_pipeline::test_util::assert_one_session_and_row_per_key(
        &crate::Codex::default(),
        &records,
    );
    let checked = assert_rows_name_their_records_session(&crate::Codex::default(), records);
    assert!(checked > 50, "the fixture maps to rows ({checked})");
}

#[test]
fn every_conversation_normalizer_is_at_its_version() {
    // A version change replays raw into new rows, so it is a deliberate edit here.
    let versions: Vec<(String, u32)> = normalizers()
        .iter()
        .map(|normalizer| (normalizer.id().to_string(), normalizer.version()))
        .collect();
    let expected = [("rollout", 12), ("otel", 12), ("hook", 6), ("quota", 3)]
        .map(|(name, version)| (format!("codex.conversation.{name}"), version));
    assert_eq!(versions, expected);
}

#[test]
fn an_event_time_outside_nanoseconds_cannot_enter_a_call_list() {
    let read = crate::calls::STREAMS[1].read;
    let mut raw = otel_log_records(&fixture())
        .into_iter()
        .find(|raw| read(raw).is_ok_and(|lines| !lines.is_empty()))
        .expect("a response");
    let RawSignal::Log(log) = &mut raw.signal else {
        unreachable!()
    };
    log.attributes
        .insert("event.timestamp".into(), "2500-01-01T00:00:01Z".into());
    assert!(read(&raw).is_err());
}

#[test]
fn completed_events_cover_only_their_model() {
    let records = otel_log_records(&fixture());
    let lines: Vec<_> = records
        .iter()
        .flat_map(|raw| (crate::calls::STREAMS[1].read)(raw).expect("event"))
        .collect();
    assert_eq!(lines.len(), fixture().calls.len() + other_calls().len());
    for line in lines {
        let scry_count::Held::Model(call) = line.holds else {
            panic!("model")
        };
        assert_eq!(call.origin, scry_count::LineOrigin::ModelTelemetry);
    }
}
