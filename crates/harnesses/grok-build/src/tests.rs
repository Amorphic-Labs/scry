use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use chrono::DateTime;
use proptest::prelude::*;
use scry_pipeline::{RecordOutcome, envelope, test_util};
use scry_schema::{StepStatus, ToolCategory};

use super::*;

const FIXTURE: &str = include_str!("../tests/fixtures/updates.jsonl");

fn raw(stream: &str, body: &str) -> RawRecord {
    RawRecord {
        block: 1,
        offset: 1,
        tenant_id: "00000000-0000-0000-0000-000000000001"
            .parse()
            .expect("tenant"),
        stream: stream.parse().expect("stream"),
        host: None,
        harness_version: None,
        resource: BTreeMap::new(),
        signal: RawSignal::Log(RawLog {
            timestamp: DateTime::from_timestamp(1_767_225_602, 0).expect("time"),
            event_name: String::new(),
            body: body.to_owned(),
            attributes: BTreeMap::new(),
            trace_id: None,
            span_id: None,
        }),
    }
}

fn update(ctx: &mut FileContext, line: &str) -> RawRecord {
    updates::stamp(line.as_bytes(), ctx);
    let mut record = raw(UPDATES, line);
    record.resource = ctx
        .iter()
        .map(|(key, text)| (key.to_string(), text.to_owned()))
        .collect();
    let RawSignal::Log(log) = &mut record.signal else {
        unreachable!()
    };
    log.attributes.insert(
        envelope::FILE.into(),
        "/data/sessions/%2Fwork%2Fsample/demo/updates.jsonl".into(),
    );
    record
}

fn event(name: &str, attributes: &[(&str, &str)]) -> RawRecord {
    let mut record = raw(OTEL, "");
    let RawSignal::Log(log) = &mut record.signal else {
        unreachable!()
    };
    log.event_name = name.into();
    log.attributes = [("session.id", "demo"), ("event.sequence", "12")]
        .iter()
        .chain(attributes)
        .map(|(key, text)| ((*key).into(), (*text).into()))
        .collect();
    record
}

fn request() -> RawRecord {
    event(
        "grok_code.api_request",
        &[
            ("model", "grok-test"),
            ("turn_number", "0"),
            ("prompt.id", "unrelated-uuid"),
            ("input_tokens", "125"),
            ("cache_read_tokens", "100"),
            ("cache_creation_tokens", "5"),
            ("output_tokens", "20"),
            ("reasoning_tokens", "7"),
            ("duration_ms", "500"),
            ("cost_usd_micros", "34"),
        ],
    )
}

#[test]
fn a_report_of_an_unreadable_sdk_store_counts_as_a_malformed_run() {
    let report = raw(SDK, r#"{"read_error":"sdk_index"}"#);
    let counted = test_util::counted(&GrokBuild.normalizers(), &report);
    assert_eq!(counted.kind.expect("the stream's one kind").as_str(), "run");
    assert_eq!(counted.outcome, RecordOutcome::Malformed);
}

#[test]
fn fixed_updates_keep_turn_totals_without_inventing_requests() {
    let readers = GrokBuild.normalizers();
    for index in 1..=5 {
        let text = fs::read_to_string(format!(
            "../../known-totals/tests/corpus/grok-build/{index}.jsonl"
        ))
        .expect("fixed updates");
        let mut ctx = FileContext::default();
        let mut turns = std::collections::BTreeSet::new();
        for line in text.lines() {
            let raw = update(&mut ctx, line);
            assert_eq!(test_util::outcome(&readers, &raw), RecordOutcome::Mapped);
            for row in test_util::rows(&readers, &raw) {
                assert!(!matches!(row, CoreRow::LlmCall(_)));
                if let CoreRow::TurnEnd(end) = row {
                    assert!(end.header.attributes.contains_key("grok-build.model_calls"));
                    assert!(turns.insert(end.turn_id));
                }
            }
        }
        assert_eq!(turns.len(), index);
    }
}

#[test]
fn only_request_events_count_usage_and_they_join_by_index() {
    let readers = GrokBuild.normalizers();
    let mut ctx = FileContext::default();
    let mut records: Vec<_> = FIXTURE.lines().map(|line| update(&mut ctx, line)).collect();
    records.extend([request(), event("grok_code.session_end", &[]), raw(SDK,
        r#"{"agent_id":"agent-a","run_id":"run-1","turn_number":1,"status":"FINISHED","started_at":"2026-01-01T00:01:00Z","finished_at":"2026-01-01T00:01:03Z","result":"Done","usage_json":"{\"inputTokens\":500,\"outputTokens\":12}"}"#)]);
    test_util::check_inventories(&readers);
    test_util::check_fields(&readers, &records);
    let rows: Vec<_> = records
        .iter()
        .flat_map(|raw| test_util::rows(&readers, raw))
        .collect();
    let calls: Vec<_> = rows
        .iter()
        .filter_map(|row| {
            if let CoreRow::LlmCall(call) = row {
                Some(call)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(calls.len(), 1);
    let call = calls[0];
    assert_eq!(call.tokens.input_uncached, Some(20));
    assert_eq!(call.tokens.cache_read, Some(100));
    assert_eq!(call.tokens.cache_write_5m, None);
    assert_eq!(
        call.header.attributes["grok-build.cache_creation_tokens"],
        "5"
    );
    assert_eq!(call.tokens.output, Some(20));
    assert_eq!(call.output_reasoning, Some(7));
    assert_eq!(call.step.start_time.timestamp_millis(), 1_767_225_601_500);
    let copies: Vec<_> = records
        .iter()
        .flat_map(|raw| {
            GrokBuild
                .call_streams()
                .iter()
                .filter(|s| s.stream == raw.stream.as_str())
                .flat_map(|s| (s.read)(raw).expect("a fixture record"))
        })
        .filter_map(|line| match line.holds {
            scry_count::Held::Model(call) => {
                Some((call.id.event(), line.at, call.tokens, call.reasoning))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        copies,
        [(
            call.header.event_id,
            call.step.start_time,
            scry_count::Tokens::from_readings([Some(20), Some(100), None, None, Some(20), Some(5)])
                .expect("readings"),
            7
        )]
    );
    assert!(rows.iter().any(|r| matches!(r, CoreRow::TurnEnd(end) if end.turn_id == call.step.turn_id && end.header.attributes["grok-build.input_tokens"] == "265")));
    assert!(rows.iter().any(|r| matches!(r, CoreRow::LlmCallOtel(facet) if facet.header.event_id == call.header.event_id && facet.cost_reported_nano_usd == Some(34_000))));
    assert!(rows.iter().any(|r| matches!(r, CoreRow::TurnEnd(end) if end.header.attributes.get("grok-build.input_tokens").is_some_and(|count| count == "500"))));
}

#[test]
fn tool_results_join_by_id_in_reverse_order_and_progress_is_not_an_end() {
    let readers = GrokBuild.normalizers();
    let mut ctx = FileContext::default();
    let rows: Vec<_> = FIXTURE
        .lines()
        .flat_map(|line| test_util::rows(&readers, &update(&mut ctx, line)))
        .collect();
    let tools: Vec<_> = rows
        .iter()
        .filter_map(|r| {
            if let CoreRow::ToolCall(tool) = r {
                Some(tool)
            } else {
                None
            }
        })
        .collect();
    let ends: Vec<_> = rows
        .iter()
        .filter_map(|r| {
            if let CoreRow::ToolCallEnd(end) = r {
                Some(end)
            } else {
                None
            }
        })
        .collect();
    assert_eq!((tools.len(), ends.len()), (2, 2));
    assert_eq!(tools[0].category, Some(ToolCategory::Shell));
    assert_eq!(tools[0].name.as_str(), "bash");
    assert_eq!(tools[0].header.event_id, ends[1].header.event_id);
    assert_eq!(tools[1].header.event_id, ends[0].header.event_id);
    assert_eq!(ends[0].status, StepStatus::Error);
    assert_eq!(ends[1].status, StepStatus::Ok);
    assert!(rows.iter().any(|r| matches!(r, CoreRow::Session(session) if session.cwd.as_ref().is_some_and(|p| p.as_str() == "/work/sample"))));
}

#[test]
fn damage_to_a_prompt_detaches_the_next_reply_but_keeps_the_session() {
    let mut ctx = FileContext::default();
    let readers = GrokBuild.normalizers();
    let mut lines = FIXTURE.lines();
    let prompt = update(&mut ctx, lines.next().expect("prompt"));
    let bad = update(
        &mut ctx,
        r#"{"params":{"update":{"sessionUpdate":"agent_message_chunk"}}}"#,
    );
    assert_eq!(test_util::outcome(&readers, &bad), RecordOutcome::Malformed);
    let reply = lines.next().expect("reply");
    assert_eq!(
        GrokBuild.ids(&prompt).turn,
        GrokBuild.ids(&update(&mut ctx, reply)).turn
    );
    let bad = update(
        &mut ctx,
        r#"{"params":{"update":{"sessionUpdate":"user_message_chunk"}}}"#,
    );
    assert_eq!(test_util::outcome(&readers, &bad), RecordOutcome::Malformed);
    let detached = update(&mut ctx, reply);
    assert!(GrokBuild.ids(&detached).turn.is_none());
    assert!(
        test_util::rows(&readers, &detached)
            .iter()
            .any(|r| matches!(r, CoreRow::Session(_)))
    );
}

#[test]
fn replay_does_not_rekey_a_request_but_a_restarted_exporter_can_reuse_a_sequence() {
    let readers = GrokBuild.normalizers();
    let mut record = request();
    let id = |raw: &RawRecord| {
        test_util::rows(&readers, raw)
            .into_iter()
            .find_map(|row| match row {
                CoreRow::LlmCall(call) => Some(call.header.event_id),
                _ => None,
            })
            .expect("a request")
    };
    let original = id(&record);
    record.block += 1;
    record.offset += 7;
    assert_eq!(original, id(&record));
    let RawSignal::Log(log) = &mut record.signal else {
        unreachable!()
    };
    log.timestamp += chrono::TimeDelta::milliseconds(1);
    assert_ne!(original, id(&record));
}

#[test]
fn impossible_or_missing_counters_do_not_become_a_zero_measurement() {
    let readers = GrokBuild.normalizers();
    let incomplete = event(
        "grok_code.api_request",
        &[("input_tokens", "40"), ("output_tokens", "0")],
    );
    let calls = test_util::rows(&readers, &incomplete);
    assert!(calls.iter().any(|row| matches!(row, CoreRow::LlmCall(call)
        if call.tokens.input_uncached.is_none() && call.tokens.cache_read.is_none()
           && call.tokens.output == Some(0))));
    for record in [
        event(
            "grok_code.api_request",
            &[
                ("input_tokens", "1"),
                ("cache_read_tokens", "2"),
                ("cache_creation_tokens", "0"),
            ],
        ),
        event(
            "grok_code.api_request",
            &[("duration_ms", "18446744073709551615")],
        ),
        event(
            "grok_code.api_request",
            &[("cost_usd_micros", "18446744073709551615")],
        ),
    ] {
        assert_eq!(
            test_util::outcome(&readers, &record),
            RecordOutcome::Malformed
        );
    }
}

#[test]
fn a_forks_inherited_prompt_does_not_create_a_second_turn() {
    let mut ctx = FileContext::default();
    let inherited = update(
        &mut ctx,
        r#"{"timestamp":20,"method":"session/update","params":{"sessionId":"child","_meta":{"eventId":"00000000-0000-0000-0000-000000000001-12"},"update":{"sessionUpdate":"user_message_chunk","_meta":{"promptIndex":0},"content":{"type":"text","text":"parent"}}}}"#,
    );
    let readers = GrokBuild.normalizers();
    assert_eq!(test_util::rows(&readers, &inherited), Vec::<CoreRow>::new());
    let next = update(
        &mut ctx,
        r#"{"timestamp":21,"method":"session/update","params":{"sessionId":"child","_meta":{"eventId":"child-13"},"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"child"}}}}"#,
    );
    assert_eq!(GrokBuild.ids(&next).turn, None);
    assert!(
        test_util::rows(&readers, &next)
            .iter()
            .any(|row| matches!(row, CoreRow::Message(_)))
    );
}

#[test]
fn a_rewind_without_an_event_id_still_distinguishes_the_replacement() {
    let mut ctx = FileContext::default();
    let prompt = FIXTURE.lines().next().expect("prompt");
    let first = GrokBuild
        .ids(&update(&mut ctx, prompt))
        .turn
        .expect("first");
    let marker = r#"{"timestamp":1767225610,"method":"_x.ai/session/update","params":{"sessionId":"demo","update":{"sessionUpdate":"rewind_marker","target_prompt_index":0}}}"#;
    updates::stamp(marker.as_bytes(), &mut ctx);
    let next = GrokBuild
        .ids(&update(&mut ctx, prompt))
        .turn
        .expect("replacement");
    assert_ne!(first, next);
}

#[test]
fn turn_totals_fit_the_generated_timeline_integer_contract() {
    const MAX: u64 = (1 << 53) - 1;
    for field in ["inputTokens", "outputTokens"] {
        for count in [MAX, MAX + 1] {
            let usage: rows::Usage =
                serde_json::from_value(serde_json::json!({field:count})).expect("usage");
            assert_eq!(usage.record(&mut BTreeMap::new()).is_ok(), count == MAX);
        }
    }
}

proptest! {
    #[test]
    fn outside_input_never_panics(body in any::<String>()) {
        let mut ctx = FileContext::default();
        let readers = GrokBuild.normalizers();
        for record in [update(&mut ctx, &body), raw(SDK, &body), event("grok_code.api_request", &[("duration_ms", &body)])] {
            for stream in GrokBuild.call_streams(){let _=(stream.read)(&record);}
            let _ = GrokBuild.ids(&record);
            let _ = test_util::rows(&readers, &record);
        }
    }
}

#[tokio::test]
async fn detection_finds_the_first_dotted_number_its_binary_prints() {
    let folder = tempfile::tempdir().expect("tempdir");
    let host = HostContext {
        roots: Roots::new(folder.path().to_owned(), |_| None, None),
        search_path: Box::new([folder.path().to_owned()]),
        scry_binary: "/bin/scry".into(),
        otlp_http_port: 4318,
        hook_port: 4319,
    };
    assert_eq!(GrokBuild.detect(&host).await, Detection::default());

    let binary = folder.path().join("grok");
    fs::write(&binary, "#!/bin/sh\necho 'grok 0.1.2 (abc1234)'\n").expect("writes");
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).expect("makes it executable");
    assert_eq!(
        GrokBuild.detect(&host).await.install,
        Install::Found {
            binary,
            version: Some("0.1.2".parse().expect("a valid version")),
        }
    );
}

#[test]
fn a_tool_time_outside_nanoseconds_cannot_enter_a_call_list() {
    let raw = update(
        &mut FileContext::default(),
        r#"{"timestamp":16725225600,"params":{"sessionId":"example","update":{"sessionUpdate":"tool_call","toolCallId":"one"}}}"#,
    );
    assert!((calls::STREAMS[0].read)(&raw).is_err());
}

#[test]
fn a_request_across_midnight_counts_on_the_day_it_started() {
    let raw = event("grok_code.api_request", &[("duration_ms", "3000")]);
    let lines = (calls::STREAMS[1].read)(&raw).expect("usage");
    let rows = test_util::rows(&GrokBuild.normalizers(), &raw);
    let start = rows.iter().find_map(|row| match row {
        CoreRow::LlmCall(call) => Some(call.header.ts),
        _ => None,
    });
    assert_eq!(Some(lines[0].at), start);
}

#[test]
fn calls_keep_the_unknown_cache_lifetime_and_the_original_tool_id() {
    use scry_count::{Held, Tokens};
    let mut raw = request();
    let RawSignal::Log(log) = &mut raw.signal else {
        unreachable!()
    };
    log.attributes.insert("duration_ms".into(), "bad".into());
    let lines = (calls::STREAMS[1].read)(&raw).expect("usage");
    let Held::Model(call) = &lines[0].holds else {
        panic!("model")
    };
    assert_eq!(
        call.tokens,
        Tokens::from_readings([Some(20), Some(100), None, None, Some(20), Some(5)])
            .expect("readings")
    );
    assert_eq!(call.reasoning, 7);
    let original = "00000000-0000-0000-0000-000000000001";
    let read = |session: &str| {
        let body = serde_json::json!({"timestamp":21,"params":{"sessionId":session,"_meta":{"eventId":format!("{original}-2")},"update":{"sessionUpdate":"tool_call","toolCallId":"tool"}}});
        (calls::STREAMS[0].read)(&update(&mut FileContext::default(), &body.to_string()))
            .expect("tool")
    };
    let own = read(original);
    let copy = read("child");
    let Held::Tool { id, .. } = own[0].holds else {
        panic!("tool")
    };
    assert_eq!(copy[0].holds, Held::Parent(own[0].session));
    assert_eq!(
        copy[1].holds,
        Held::Tool {
            id,
            is_copied: true
        }
    );
}
