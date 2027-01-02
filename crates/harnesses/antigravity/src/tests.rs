use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use chrono::DateTime;
use proptest::prelude::*;
use scry_pipeline::{RecordOutcome, RowContext, test_util};
use scry_schema::test_util::columns_set_for;
use scry_schema::{CoreRow, StepStatus, TokenBuckets, ToolCategory};

use super::*;

const FIXTURE: &str = include_str!("../tests/fixtures/agy-1.5.30.jsonl");
const CONVERSATION: &str = "00000000-0000-4000-8000-000000000042";

fn snapshot() -> RawRecord {
    let mut raw = records(CONVERSATION, "{}").remove(0);
    raw.stream = metadata::STREAM.parse().expect("valid stream");
    let RawSignal::Log(log) = &mut raw.signal else {
        panic!("log")
    };
    log.attributes.clear();
    log.body = serde_json::json!({
        "conversation_id": CONVERSATION, "modified": "2026-01-01T00:01:00Z",
        "observed_at":"2026-01-01T00:01:05Z",
        "title": "Sample task", "workspace": "/project/with spaces",
        "generations": [{"step_index": 1, "start":"2026-01-01T00:00:00.123Z",
            "end":"2026-01-01T00:00:01.987Z","ttft_ms":450,"output_reasoning":22,
            "response_model":"gemini-test"}]
    })
    .to_string();
    raw
}

fn records(session: &str, text: &str) -> Vec<RawRecord> {
    let mut ctx = FileContext::default();
    let mut offset = 0;
    let mut records = Vec::new();
    for line in text.lines() {
        update_context(line.as_bytes(), &mut ctx);
        let file = format!(
            "/test/antigravity-cli/brain/{session}/.system_generated/logs/transcript_full.jsonl"
        );
        records.push(RawRecord {
            block: 1,
            offset: u64::try_from(offset).expect("fixture size"),
            tenant_id: "00000000-0000-0000-0000-000000000001"
                .parse()
                .expect("tenant"),
            stream: STREAM.parse().expect("stream"),
            host: None,
            harness_version: None,
            resource: ctx
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_owned()))
                .collect(),
            signal: RawSignal::Log(RawLog {
                timestamp: DateTime::UNIX_EPOCH,
                event_name: String::new(),
                body: line.to_owned(),
                attributes: BTreeMap::from([
                    (envelope::FILE.into(), file),
                    (envelope::OFFSET.into(), offset.to_string()),
                ]),
                trace_id: None,
                span_id: None,
            }),
        });
        offset += line.len() + 1;
    }
    records
}

#[test]
fn fixed_transcripts_map_each_planner_step_once() {
    let readers = Antigravity.normalizers();
    for index in 1..=5 {
        let text = fs::read_to_string(format!(
            "../../known-totals/tests/corpus/antigravity/{index}.jsonl"
        ))
        .expect("fixed transcript");
        let mut calls = std::collections::BTreeSet::new();
        for raw in records(CONVERSATION, &text) {
            assert_eq!(test_util::outcome(&readers, &raw), RecordOutcome::Mapped);
            for row in test_util::rows(&readers, &raw) {
                if let CoreRow::LlmCall(call) = row {
                    assert!(calls.insert(call.header.event_id));
                }
            }
        }
        assert_eq!(calls.len(), index);
    }
}

#[test]
fn only_full_transcripts_own_steps() {
    for (path, expected) in [
        (
            "antigravity-cli/brain/a/.system_generated/logs/transcript_full.jsonl",
            1,
        ),
        (
            "antigravity/brain/a/.system_generated/logs/transcript_full.jsonl.zst",
            1,
        ),
        (
            "antigravity-cli/brain/a/.system_generated/logs/transcript.jsonl",
            0,
        ),
        (
            "antigravity-cli/brain/a/.system_generated/logs/chunks/transcript_full/00000000.jsonl",
            0,
        ),
        ("antigravity-cli/history.jsonl", 0),
    ] {
        let count = DEF.surfaces.iter().filter(|surface| {
            matches!(surface, SurfaceSpec::JsonlTail(tail) if tail.matches(Path::new(path)))
        }).count();
        assert_eq!(count, expected, "{path}");
    }
}

#[test]
fn detection_reports_the_installed_version_and_recommends_no_edits() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    let dir = tempfile::tempdir().expect("temporary directory");
    let host = HostContext {
        roots: Roots::new(dir.path().into(), |_| None, None),
        search_path: Box::new([dir.path().into()]),
        scry_binary: "/bin/scry".into(),
        otlp_http_port: 4318,
        hook_port: 4319,
    };
    assert_eq!(
        runtime.block_on(Antigravity.detect(&host)).install,
        Install::Absent
    );
    let binary = dir.path().join(BINARY);
    fs::write(
        &binary,
        "#!/bin/sh\n[ \"$#\" -eq 1 ] && [ \"$1\" = --version ] && echo 1.6.1\n",
    )
    .expect("writes binary");
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).expect("chmod");
    let detected = runtime.block_on(Antigravity.detect(&host));
    assert_eq!(
        detected.install,
        Install::Found {
            binary,
            version: Some("1.6.1".parse().expect("version"))
        }
    );
    assert!(
        Antigravity
            .telemetry_plan(&host, &detected)
            .edits
            .is_empty()
    );
}

#[test]
fn replay_keys_are_scoped_to_the_conversation_and_not_the_file_position() {
    let normalizers = Antigravity.normalizers();
    let mut steps = records("a", FIXTURE);
    let other = records("b", FIXTURE);
    assert_ne!(
        Antigravity.ids(&steps[0]).session,
        Antigravity.ids(&other[0]).session
    );
    steps.extend(other);
    steps.push(snapshot());
    test_util::check_inventories(&normalizers);
    test_util::check_fields(&normalizers, &steps);
    test_util::check_read_kinds(&normalizers, &steps);
    test_util::assert_one_session_and_row_per_key(&Antigravity, &steps);
    for step in &steps {
        assert_eq!(
            test_util::outcome(&normalizers, step),
            RecordOutcome::Mapped
        );
        let rows = test_util::rows(&normalizers, step);
        for other in [HarnessKind::ClaudeCode, HarnessKind::Codex] {
            assert_eq!(columns_set_for(&other, &rows), []);
        }
        // Simulate redelivery from another block without changing the original record.
        let mut copy = step.clone();
        copy.block += 1;
        if let RawSignal::Log(log) = &mut copy.signal {
            log.attributes.insert(envelope::OFFSET.into(), "999".into());
        }
        let keys = |rows: &[CoreRow]| {
            rows.iter()
                .map(|r| (r.table(), r.header().event_id))
                .collect::<Vec<_>>()
        };
        assert_eq!(keys(&rows), keys(&test_util::rows(&normalizers, &copy)));
    }
    assert!(test_util::assert_rows_name_their_records_session(&Antigravity, steps) > 0);
}

#[test]
fn measurements_join_the_transcript_call_without_duplicating_usage() {
    let normalizers = Antigravity.normalizers();
    let steps = records(CONVERSATION, FIXTURE);
    let call = test_util::rows(&normalizers, &steps[1])
        .into_iter()
        .find_map(|row| match row {
            CoreRow::LlmCall(call) => Some(call),
            _ => None,
        })
        .expect("planner call");
    let rows = test_util::rows(&normalizers, &snapshot());
    let [
        CoreRow::SessionEvent(title),
        CoreRow::SessionEvent(workspace),
        CoreRow::AntigravityGeneration(generation),
    ] = rows.as_slice()
    else {
        panic!("two identity facts and one measurement")
    };
    assert_eq!(title.title.as_deref(), Some("Sample task"));
    assert_eq!(workspace.title.as_deref(), Some("/project/with spaces"));
    assert_eq!(
        scry_schema::EventId::from(generation.llm_call_id),
        call.header.event_id
    );
    assert_eq!(generation.session_id, call.step.session_id);
    assert_eq!(generation.ttft_ms, Some(450));
    assert_eq!(
        (generation.end_time - generation.start_time).num_milliseconds(),
        1864
    );
}

#[test]
fn title_and_workspace_reversions_at_one_cli_timestamp_survive_replay() {
    let normalizers = Antigravity.normalizers();
    let event_ids = |title: &str, second: u8| {
        let mut raw = snapshot();
        let RawSignal::Log(log) = &mut raw.signal else {
            panic!("log")
        };
        let mut body: serde_json::Value = serde_json::from_str(&log.body).expect("snapshot");
        body["title"] = title.into();
        body["workspace"] = format!("/project/{title}").into();
        body["observed_at"] = format!("2026-01-01T00:01:{second:02}Z").into();
        log.body = body.to_string();
        test_util::rows(&normalizers, &raw)
            .into_iter()
            .filter_map(|row| match row {
                CoreRow::SessionEvent(event) => Some(event.header.event_id),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let original = event_ids("first", 5);
    let renamed = event_ids("second", 20);
    let reverted = event_ids("first", 35);
    assert_eq!(reverted, event_ids("first", 35));
    assert_eq!(original.len(), 2);
    assert_eq!(renamed.len(), 2);
    assert_eq!(reverted.len(), 2);
    assert_eq!(
        original
            .into_iter()
            .chain(renamed)
            .chain(reverted)
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        6
    );
}

#[test]
fn an_unreadable_workspace_preserves_the_folder_but_an_explicit_null_clears_it() {
    let normalizers = Antigravity.normalizers();
    let mut raw = snapshot();
    let RawSignal::Log(log) = &raw.signal else {
        panic!("log")
    };
    let mut body: serde_json::Value = serde_json::from_str(&log.body).expect("snapshot");
    body.as_object_mut().expect("object").remove("workspace");
    for cleared in [false, true] {
        if cleared {
            body["workspace"] = serde_json::Value::Null;
        }
        if let RawSignal::Log(log) = &mut raw.signal {
            log.body = body.to_string();
        }
        let rows = test_util::rows(&normalizers, &raw);
        let folder = rows.iter().find_map(|row| match row {
            CoreRow::SessionEvent(event)
                if event.kind.as_str() == scry_schema::ANTIGRAVITY_WORKSPACE_EVENT_KIND =>
            {
                Some(event.title.as_deref())
            }
            _ => None,
        });
        assert_eq!(folder, cleared.then_some(None));
        assert!(
            rows.iter()
                .any(|row| matches!(row, CoreRow::AntigravityGeneration(_)))
        );
    }
}

#[test]
fn the_first_usable_step_owns_the_session_even_without_an_initial_prompt() {
    let normalizers = Antigravity.normalizers();
    let system = r#"{"type":"SYSTEM_MESSAGE","step_index":0,"created_at":"2026-01-01T00:00:00Z","source":"SYSTEM","status":"DONE","content":"Welcome"}"#;
    let response = r#"{"type":"PLANNER_RESPONSE","step_index":1,"created_at":"2026-01-01T00:00:01Z","source":"MODEL","status":"DONE","content":"Ready"}"#;
    let prompt = r#"{"type":"USER_INPUT","step_index":2,"created_at":"2026-01-01T00:00:02Z","source":"USER_EXPLICIT","status":"DONE","content":"Continue"}"#;
    for (lines, first) in [
        (vec![system, response, prompt], 0),
        (vec!["broken", response, prompt], 1),
        (vec![r#"{"type":"USER_INPUT","step_index":0}"#, prompt], 1),
        (vec![r#"{"type":"NEW_KIND"}"#, response], 1),
        (vec![prompt], 0),
    ] {
        let steps = records("demo", &lines.join("\n"));
        test_util::check_no_duplicates(&normalizers, &steps);
        let mapped = steps
            .iter()
            .flat_map(|raw| test_util::rows(&normalizers, raw));
        let stored = scry_schema::TableRows::group(mapped);
        let sessions: Vec<_> = stored
            .iter()
            .flat_map(scry_schema::TableRows::rows)
            .filter_map(|row| match row {
                CoreRow::Session(session) => Some(session),
                _ => None,
            })
            .collect();
        let [session] = sessions.as_slice() else {
            panic!("expected one session for {lines:?}")
        };
        assert_eq!(session.native_id.as_str(), "demo");
        assert_eq!(session.header.raw_ref, steps[first].raw_ref());
        assert!(test_util::assert_rows_name_their_records_session(&Antigravity, steps) > 0);
    }
}

#[test]
fn later_batches_keep_the_first_session_time_even_when_delivered_first() {
    let normalizers = Antigravity.normalizers();
    let steps = records("demo", FIXTURE);
    let expected = "2026-01-01T00:00:00Z"
        .parse::<DateTime<chrono::Utc>>()
        .expect("fixture time");
    for step in steps.iter().rev() {
        let rows = test_util::rows(&normalizers, step);
        let session = rows
            .iter()
            .find_map(|row| match row {
                CoreRow::Session(session) => Some(session),
                _ => None,
            })
            .expect("each independently delivered step can establish the session");
        assert_eq!(session.header.ts, expected);
        assert_eq!(session.header.raw_ref, step.raw_ref());
    }
}

#[test]
fn calls_keep_exclusive_buckets_tool_order_and_turn_boundaries() {
    let rows = fixture_rows();

    // Cache hits can exceed uncached input. An absent bucket differs from zero.
    let calls: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::LlmCall(call) => Some(call),
            _ => None,
        })
        .collect();
    let [first, second, third] = calls.as_slice() else {
        panic!("three calls")
    };
    let copies: Vec<_> = records("a", FIXTURE)
        .iter()
        .flat_map(|raw| (calls::STREAMS[0].read)(raw).expect("a fixture step"))
        .filter_map(|line| match line.holds {
            scry_count::Held::Model(call) => Some((call.id.event(), line.at, call.tokens)),
            _ => None,
        })
        .collect();
    assert_eq!(copies.len(), calls.len());
    for (copy, call) in copies.into_iter().zip(&calls) {
        assert_eq!(
            copy,
            (
                call.header.event_id,
                call.step.start_time,
                scry_pipeline::call_tokens(call.tokens, None).expect("tokens")
            )
        );
    }
    assert_eq!(first.step.turn_id, second.step.turn_id);
    assert_ne!(second.step.turn_id, third.step.turn_id);
    assert_eq!(
        second.tokens,
        TokenBuckets {
            input_uncached: Some(25),
            cache_read: Some(110),
            cache_write_5m: None,
            cache_write_1h: None,
            output: Some(10),
        }
    );
    assert_eq!(third.tokens, TokenBuckets::default());
    assert!(second.served_model.is_none());
    assert_eq!(second.header.attributes["antigravity.step_index"], "4");

    // A resumed prompt starts a turn; the following system notice does not.
    let messages: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::Message(message) => Some(message),
            _ => None,
        })
        .collect();
    let [
        prompt,
        requests,
        read,
        command,
        reply,
        resumed,
        notice,
        final_reply,
    ] = messages.as_slice()
    else {
        panic!("two prompts, three planner messages, two results and one notice")
    };
    assert_eq!(prompt.turn_id, first.step.turn_id);
    assert_eq!(
        requests.llm_call_id.map(Into::into),
        Some(first.header.event_id)
    );
    for result in [read, command] {
        assert_eq!(result.is_injected, Some(true));
        assert_eq!(result.turn_id, first.step.turn_id);
        assert_eq!(result.llm_call_id, None);
    }
    assert_eq!(
        reply.llm_call_id.map(Into::into),
        Some(second.header.event_id)
    );
    assert_eq!(resumed.turn_id, third.step.turn_id);
    assert_eq!(notice.role, scry_schema::MessageRole::System);
    assert_eq!(notice.turn_id, resumed.turn_id);
    assert_eq!(final_reply.turn_id, resumed.turn_id);
    assert!(rows.iter().any(|row| matches!(row, CoreRow::ContentMessages(content)
        if content.header.event_id == reply.header.event_id && &*content.text == "One check failed.")));
}

fn fixture_rows() -> Vec<CoreRow> {
    let normalizers = Antigravity.normalizers();
    records("a", FIXTURE)
        .iter()
        .flat_map(|raw| test_util::rows(&normalizers, raw))
        .collect()
}

#[test]
fn two_tools_in_one_planner_step_have_separate_payloads_and_outcomes() {
    let rows = fixture_rows();
    assert!(
        rows.iter()
            .any(|row| matches!(row, CoreRow::ContentToolIo(io)
        if io.arguments.contains("git status")))
    );
    let read = rows
        .iter()
        .find_map(|row| match row {
            CoreRow::ContentToolResults(result) if result.result.ends_with("sample text") => {
                Some(result)
            }
            _ => None,
        })
        .expect("read result");
    assert!(read.result.starts_with("Created At: "));
    let end = rows
        .iter()
        .find_map(|row| match row {
            CoreRow::ToolCallEnd(end) if end.header.event_id == read.header.event_id => Some(end),
            _ => None,
        })
        .expect("matching end");
    assert_eq!(end.result_size_bytes, Some(11));
    assert!(
        rows.iter()
            .any(|row| matches!(row, CoreRow::ToolCallShell(_)))
    );
    for (category, status) in [
        (ToolCategory::FileRead, StepStatus::Ok),
        (ToolCategory::Shell, StepStatus::Error),
    ] {
        let tool = rows
            .iter()
            .find_map(|row| match row {
                CoreRow::ToolCall(tool) if tool.category == Some(category) => Some(tool),
                _ => None,
            })
            .expect("tool");
        assert!(
            rows.iter()
                .any(|row| matches!(row, CoreRow::ToolCallEnd(end)
            if end.header.event_id == tool.header.event_id && end.status == status))
        );
    }
    assert!(
        rows.iter()
            .all(|row| row.header().harness_version.is_none())
    );
}

#[test]
fn gaps_do_not_attach_results_to_the_wrong_tool() {
    let normalizers = Antigravity.normalizers();
    let with_gap = FIXTURE
        .lines()
        .take(2)
        .chain(FIXTURE.lines().skip(3))
        .collect::<Vec<_>>()
        .join("\n");
    let steps = records("a", &with_gap);
    assert_eq!(
        test_util::outcome(&normalizers, &steps[2]),
        RecordOutcome::Unmapped
    );
    assert_eq!(
        test_util::outcome(&normalizers, &steps[3]),
        RecordOutcome::Mapped
    );
}

#[test]
fn malformed_and_unrecognized_records_have_distinct_health_counts() {
    let normalizers = Antigravity.normalizers();
    let steps = records(
        "a",
        "broken\n{\"type\":\"NEW_KIND\"}\n{\"type\":\"USER_INPUT\"}",
    );
    let outcomes: Vec<_> = steps
        .iter()
        .map(|step| test_util::outcome(&normalizers, step))
        .collect();
    assert_eq!(
        outcomes,
        [
            RecordOutcome::Malformed,
            RecordOutcome::Unmapped,
            RecordOutcome::Malformed
        ]
    );
}

#[test]
fn a_rejected_non_prompt_breaks_the_tool_batch_but_keeps_the_turn() {
    let normalizers = Antigravity.normalizers();
    let mut lines = FIXTURE.lines();
    let prompt = lines.next().expect("initial prompt");
    let planner = lines.next().expect("two pending tools");
    let response = lines.nth(2).expect("final response");
    for (bad, keeps_turn) in [
        (
            r#"{"type":"PLANNER_RESPONSE","step_index":2,"created_at":"2026-01-01T00:00:01Z","source":"MODEL","status":"DONE","tool_calls":[{"args":{}}]}"#,
            true,
        ),
        (r#"{"type":"SYSTEM_MESSAGE"}"#, true),
        (r#"{"type":"GENERIC","step_index":2}"#, true),
        (r#"{"type":"USER_INPUT","step_index":2}"#, false),
        ("broken", false),
    ] {
        let steps = records("a", &[prompt, planner, bad, response].join("\n"));
        assert_eq!(
            test_util::outcome(&normalizers, &steps[2]),
            RecordOutcome::Malformed
        );
        assert!(!steps[2].resource.contains_key(BATCH.as_str()));
        let turn = test_util::rows(&normalizers, &steps[0])
            .into_iter()
            .find_map(|row| match row {
                CoreRow::Turn(turn) => Some(turn.header.event_id),
                _ => None,
            })
            .expect("prompt starts a turn");
        let rows = test_util::rows(&normalizers, &steps[3]);
        let call = rows
            .iter()
            .find_map(|row| match row {
                CoreRow::LlmCall(call) => Some(call),
                _ => None,
            })
            .expect("response writes a call");
        assert_eq!(
            call.step.turn_id.map(Into::into),
            keeps_turn.then_some(turn),
            "{bad}"
        );
    }
}

#[test]
fn an_unstorable_completion_rejects_only_its_own_tool_result() {
    let normalizers = Antigravity.normalizers();
    let mut lines = FIXTURE.lines().take(4).collect::<Vec<_>>();
    lines[2] = r#"{"type":"GENERIC","step_index":2,"created_at":"2026-01-01T00:00:01Z","source":"MODEL","status":"DONE","content":"Created At: 2026-01-01T00:00:01Z\nCompleted At: 2500-01-01T00:00:00Z\noutput"}"#;
    let steps = records("demo", &lines.join("\n"));
    assert_eq!(
        test_util::outcome(&normalizers, &steps[2]),
        RecordOutcome::Malformed
    );
    assert_eq!(
        test_util::outcome(&normalizers, &steps[3]),
        RecordOutcome::Mapped
    );
    let reader = &normalizers[0];
    assert!(matches!(
        reader.map(RowContext::new(&steps[2], reader.version())),
        scry_pipeline::MapOutcome::Malformed
    ));
}

#[test]
fn rejected_parents_never_stamp_the_next_step() {
    let normalizers = Antigravity.normalizers();
    let steps = records(
        "a",
        r#"{"type":"USER_INPUT","step_index":0,"created_at":"2026-01-01T00:00:00Z","source":"USER_EXPLICIT","status":"DONE"}
{"type":"PLANNER_RESPONSE","step_index":1,"created_at":"2026-01-01T00:00:01Z","source":"MODEL","status":"DONE","tool_calls":[{"args":{}}]}
{"type":"GENERIC","step_index":2,"created_at":"2026-01-01T00:00:02Z","source":"MODEL","status":"DONE","content":"Created At: 2026-01-01T00:00:02Z\nCompleted At: 2026-01-01T00:00:03Z\noutput"}"#,
    );
    assert_eq!(
        test_util::outcome(&normalizers, &steps[0]),
        RecordOutcome::Malformed
    );
    assert_eq!(Antigravity.ids(&steps[1]).turn, None);
    assert_eq!(
        test_util::outcome(&normalizers, &steps[1]),
        RecordOutcome::Malformed
    );
    assert_eq!(
        test_util::outcome(&normalizers, &steps[2]),
        RecordOutcome::Unmapped
    );
}

#[test]
fn an_unknown_field_survives_without_entering_metadata() {
    let raw = records(
        "a",
        r#"{"type":"USER_INPUT","step_index":0,"created_at":"2026-01-01T00:00:00Z","source":"USER_EXPLICIT","status":"DONE","content":"question","model":{"new_field":"private payload"}}"#,
    );
    let normalizers = Antigravity.normalizers();
    let counted = test_util::counted(&normalizers, &raw[0]);
    assert_eq!(counted.outcome, RecordOutcome::Mapped);
    assert_eq!(counted.extra_fields.len(), 1);
    let rows = test_util::rows(&normalizers, &raw[0]);
    assert!(rows.iter().all(|row| {
        row.header()
            .attributes
            .values()
            .all(|v| v != "private payload")
    }));
}

proptest! {
    #[test]
    fn arbitrary_measurements_never_panic(text in any::<String>(), start in any::<i64>(), end in any::<i64>(), ttft_ms in any::<u64>()) {
        let normalizer = metadata::Measurements::default();
        let mut raw = snapshot();
        let body = serde_json::json!({
            "conversation_id": CONVERSATION, "modified": "2026-01-01T00:01:00Z",
            "observed_at":"2026-01-01T00:01:05Z",
            "workspace": format!("/{text}"),
            "generations": [{"step_index":1,"start":chrono::DateTime::from_timestamp_nanos(start),
                "end":chrono::DateTime::from_timestamp_nanos(end),"ttft_ms":ttft_ms}]
        });
        for input in [text, body.to_string()] {
            if let RawSignal::Log(log) = &mut raw.signal {
                log.body = input;
            }
            let _ = Antigravity.ids(&raw);
            let _ = (calls::STREAMS[0].read)(&raw);
            let _ = normalizer.map(RowContext::new(&raw, 1));
        }
    }

    #[test]
    fn arbitrary_paths_and_batch_stamps_never_panic(path in any::<String>(), stamp in any::<String>()) {
        let mut raw = records("a", FIXTURE).remove(2);
        raw.resource.insert(BATCH.to_string(), stamp);
        if let RawSignal::Log(log) = &mut raw.signal {
            log.attributes.insert(envelope::FILE.into(), path);
        }
        let _ = Antigravity.ids(&raw);
    }

    #[test]
    fn arbitrary_lines_never_panic(line in any::<String>()) {
        let normalizer = normalize::Transcript::default();
        for raw in records("a", &line) {
            let _ = Antigravity.ids(&raw);
            let _ = normalizer.map(RowContext::new(&raw, 1));
        }
    }
}

#[test]
fn a_planner_time_outside_nanoseconds_cannot_enter_a_call_list() {
    let raw = records(
        CONVERSATION,
        r#"{"type":"PLANNER_RESPONSE","created_at":"2500-01-01T00:00:01Z","step_index":1}"#,
    );
    assert!((calls::STREAMS[0].read)(&raw[0]).is_err());
}

#[test]
fn the_planner_call_survives_unreadable_tool_arguments() {
    let raw = records(
        CONVERSATION,
        r#"{"type":"PLANNER_RESPONSE","created_at":"2026-01-01T00:00:01Z","step_index":1,"model":"demo","input_tokens":4,"output_tokens":8,"content":42,"tool_calls":[{},null]}"#,
    );
    let lines = (calls::STREAMS[0].read)(&raw[0]).expect("planner");
    let scry_count::Held::Model(call) = &lines[0].holds else {
        panic!("model")
    };
    assert_eq!(
        call.tokens,
        scry_count::Tokens::from_readings([Some(4), None, None, None, Some(8), None])
            .expect("readings")
    );
    assert_eq!(lines.len(), 3);
    assert_ne!(lines[1].holds, lines[2].holds);
}
