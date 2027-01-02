//! The synthetic harness's normalizers: transcript lines to sessions, turns, calls and their end
//! facts, and OTLP call events to the call's OTel facet.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use scry_pipeline::{
    Field, KindDeclaration, MapOutcome, MappedRows, Normalizer, RawInput, RawRecord, RawSignal,
    RowContext, StreamInventory,
};
use scry_schema::{
    ClaudeCodeAttribution, CoreRow, CoreTable, EventId, HarnessKind, LlmCallOtelRow, LlmCallRow,
    ModelId, NativeId, NormalizerId, Owner, RawTable, RecordKind, Relation, SessionEndRow,
    SessionId, SessionRow, Speed, StepHeader, StepStatus, StreamName, TokenBuckets, TokenCheck,
    TurnEndRow, TurnId, TurnRow,
};
use serde::Deserialize;

/// The OTLP event name of a call's latency record.
pub(crate) const CALL_EVENT: &str = "synthetic.call";

/// The transcript line types the transcript normalizer maps, [`Line`]'s variants, with the
/// fields the generator writes on each.
const READ_LINES: [(&str, &[Field]); 5] = [
    ("session", SESSION_FIELDS),
    ("turn", TURN_FIELDS),
    ("call", CALL_FIELDS),
    ("turn_end", TURN_END_FIELDS),
    ("session_end", SESSION_END_FIELDS),
];

/// The reason a line's `type` is dropped.
const KIND_REASON: &str = "the line's kind, which routes it";

const SESSION_FIELDS: &[Field] = &[
    Field::dropped("type", KIND_REASON),
    Field::column("session_id", "core_session.native_id"),
    Field::column("parent_session_id", "core_session.parent_session_id"),
    Field::column("version", "core_session.harness_version"),
    Field::column("ts", "core_session.ts"),
];

const TURN_FIELDS: &[Field] = &[
    Field::dropped("type", KIND_REASON),
    Field::column("session_id", "core_turn.session_id"),
    Field::column("turn_id", "core_turn.native_id"),
    Field::column("ts", "core_turn.start_time"),
];

const CALL_FIELDS: &[Field] = &[
    Field::dropped("type", KIND_REASON),
    Field::column("session_id", "core_llm_call.session_id"),
    Field::column("turn_id", "core_llm_call.turn_id"),
    Field::column("call_id", "core_llm_call.request_id"),
    Field::column("ts", "core_llm_call.start_time"),
    Field::column("model", "core_llm_call.requested_model"),
    Field::column("speed", "core_llm_call.speed"),
    Field::column("input_uncached", "core_llm_call.input_uncached"),
    Field::column("cache_read", "core_llm_call.cache_read"),
    Field::column("cache_write_5m", "core_llm_call.cache_write_5m"),
    Field::column("cache_write_1h", "core_llm_call.cache_write_1h"),
    Field::column("output", "core_llm_call.output"),
    Field::dropped(
        "note",
        "a secret the generator plants for the sanitizer to tag",
    ),
];

const TURN_END_FIELDS: &[Field] = &[
    Field::dropped("type", KIND_REASON),
    Field::column("session_id", "core_turn_end.session_id"),
    Field::column("turn_id", "core_turn_end.turn_id"),
    Field::column("ts", "core_turn_end.end_time"),
    Field::column("status", "core_turn_end.status"),
];

const SESSION_END_FIELDS: &[Field] = &[
    Field::dropped("type", KIND_REASON),
    Field::column("session_id", "core_session_end.session_id"),
    Field::column("ts", "core_session_end.end_time"),
    Field::column("status", "core_session_end.status"),
];

/// The attributes of a call event, and its resource's.
const CALL_EVENT_FIELDS: &[Field] = &[
    Field::column("session_id", "core_llm_call_otel.session_id"),
    Field::column("turn_id", "core_llm_call_otel.turn_id"),
    Field::column("call_id", "core_llm_call_otel.event_id"),
    Field::column("duration_ms", "core_llm_call_otel.duration_ms"),
    Field::column("ttft_ms", "core_llm_call_otel.ttft_ms"),
    Field::column("http_status", "core_llm_call_otel.http_status"),
    Field::dropped("resource.service.name", "routes the record to its stream"),
];

/// One transcript line, as the generator writes it. Every id is globally unique, so an
/// `event_id` derives from the thing's own id alone.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Line {
    /// A session starts, below `parent_session_id` when it is a subagent.
    Session {
        session_id: NativeId,
        parent_session_id: Option<NativeId>,
        ts: DateTime<Utc>,
    },
    /// A turn starts.
    Turn {
        session_id: NativeId,
        turn_id: NativeId,
        ts: DateTime<Utc>,
    },
    /// A model call, with its tokens; a missing bucket is unknown.
    Call {
        session_id: NativeId,
        turn_id: NativeId,
        call_id: NativeId,
        ts: DateTime<Utc>,
        model: ModelId,
        speed: Option<Speed>,
        #[serde(flatten)]
        tokens: TokenBuckets,
    },
    /// A turn ends.
    TurnEnd {
        session_id: NativeId,
        turn_id: NativeId,
        ts: DateTime<Utc>,
        status: StepStatus,
    },
    /// A session ends.
    SessionEnd {
        session_id: NativeId,
        ts: DateTime<Utc>,
        status: StepStatus,
    },
}

/// A synthetic normalizer's identity: the one raw log stream it reads, which also names it, and
/// the harness kind its rows carry.
struct LogStream {
    id: NormalizerId,
    inputs: [RawInput; 1],
    kind: HarnessKind,
}

impl LogStream {
    /// The normalizer of `stream`, the only one that reads it: it maps and counts `kinds`, the
    /// kinds `kind_of` reads, each with its fields.
    fn new(
        kind: HarnessKind,
        stream: StreamName,
        kind_of: fn(&RawRecord) -> Option<RecordKind>,
        kinds: &[(&str, &[Field])],
    ) -> Self {
        let id: NormalizerId = stream
            .as_str()
            .parse()
            .expect("a stream name is a normalizer id");
        let declared = kinds.iter().map(|(name, fields)| {
            let name = name.parse().expect("a declared kind is valid");
            (
                name,
                KindDeclaration::read(id.clone(), [], (*fields).into()),
            )
        });
        let inventory = StreamInventory::new(RawTable::Logs, stream, kind_of, id.clone(), declared);
        Self {
            id,
            inputs: [RawInput {
                inventory: Arc::new(inventory),
            }],
            kind,
        }
    }
}

/// The fields a transcript line's kind is read from.
#[derive(Deserialize)]
struct LineKind<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
}

/// A transcript line's `type`.
fn line_kind(record: &RawRecord) -> Option<RecordKind> {
    let RawSignal::Log(log) = &record.signal else {
        return None;
    };
    let line = serde_json::from_str::<LineKind<'_>>(&log.body).ok()?;
    line.kind.parse().ok()
}

/// An OTLP event's name.
fn event_kind(record: &RawRecord) -> Option<RecordKind> {
    let RawSignal::Log(log) = &record.signal else {
        return None;
    };
    log.event_name.parse().ok()
}

/// Maps transcript lines to `core_session`, `core_turn`, `core_llm_call`, `core_turn_end` and
/// `core_session_end` rows; a line that breaks the generator's shape is malformed.
pub(crate) struct TranscriptNormalizer(LogStream);

impl TranscriptNormalizer {
    pub(crate) fn new(kind: HarnessKind, stream: StreamName) -> Self {
        Self(LogStream::new(kind, stream, line_kind, &READ_LINES))
    }
}

impl Normalizer for TranscriptNormalizer {
    fn id(&self) -> &NormalizerId {
        &self.0.id
    }

    fn version(&self) -> u32 {
        2
    }

    fn inputs(&self) -> &[RawInput] {
        &self.0.inputs
    }

    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        let RawSignal::Log(log) = &record.raw().signal else {
            return MapOutcome::Malformed;
        };
        let Ok(line) = serde_json::from_str::<Line>(&log.body) else {
            return MapOutcome::Malformed;
        };
        let owner = Owner::Harness(&self.0.kind);
        let session = |id: &NativeId| SessionId::derive(owner, &[id]);
        let turn = |id: &NativeId| TurnId::derive(owner, &[id]);
        let row = match line {
            Line::Session {
                session_id,
                parent_session_id,
                ts,
            } => CoreRow::Session(Box::new(SessionRow {
                header: record.header(session(&session_id).into(), ts, BTreeMap::new()),
                harness: self.0.kind.clone(),
                entrypoint: None,
                cwd: None,
                git_branch: None,
                codex_git_commit: None,
                git_repository_url: None,
                parent_session_id: parent_session_id.as_ref().map(session),
                root_session_id: None,
                relation: parent_session_id.map(|_| Relation::Subagent),
                spawned_by: None,
                agent_type: None,
                native_id: session_id,
            })),
            Line::Turn {
                session_id,
                turn_id,
                ts,
            } => CoreRow::Turn(Box::new(TurnRow {
                header: record.header(turn(&turn_id).into(), ts, BTreeMap::new()),
                step: step(session(&session_id), None, ts),
                native_id: turn_id,
                started_by: None,
                codex_model_context_window: None,
            })),
            Line::Call {
                session_id,
                turn_id,
                call_id,
                ts,
                model,
                speed,
                tokens,
            } => CoreRow::LlmCall(Box::new(LlmCallRow {
                header: record.header(call(owner, &call_id), ts, BTreeMap::new()),
                step: step(session(&session_id), Some(turn(&turn_id)), ts),
                request_id: call_id,
                claude_code_api_request_id: None,
                claude_code_agent_id: None,
                claude_code_agent_name: None,
                source_offset: None,
                requested_model: Some(model.clone()),
                served_model: Some(model),
                reasoning_effort: None,
                output_reasoning: None,
                tokens,
                service_tier: None,
                claude_code_inference_geo: None,
                speed,
                requested_speed: speed,
            })),
            // A turn's end names its turn, so it takes the turn's `event_id` and needs no link.
            Line::TurnEnd {
                session_id,
                turn_id,
                ts,
                status,
            } => CoreRow::TurnEnd(Box::new(TurnEndRow {
                header: record.header(turn(&turn_id).into(), ts, BTreeMap::new()),
                session_id: session(&session_id),
                turn_id: Some(turn(&turn_id)),
                end_time: ts,
                status,
                claude_code_fast_mode_state: None,
                codex_ttft_ms: None,
            })),
            // A session's end is a report of its own; the generator ends each session once.
            Line::SessionEnd {
                session_id,
                ts,
                status,
            } => CoreRow::SessionEnd(Box::new(SessionEndRow {
                header: record.header(
                    EventId::derive_in(CoreTable::SessionEnd, owner, &[&session_id]),
                    ts,
                    BTreeMap::new(),
                ),
                session_id: session(&session_id),
                end_time: ts,
                status,
                reason: None,
            })),
        };
        MapOutcome::Mapped(MappedRows::from(row))
    }
}

/// The step header of a step that starts at `ts` and whose end, if any, comes in a later line.
const fn step(session_id: SessionId, turn_id: Option<TurnId>, ts: DateTime<Utc>) -> StepHeader {
    StepHeader {
        session_id,
        root_session_id: None,
        turn_id,
        parent_event_id: None,
        start_time: ts,
        end_time: None,
        status: StepStatus::Unknown,
        trace_id: None,
        span_id: None,
    }
}

/// The `event_id` of call `id`, which its OTel facet shares.
fn call(owner: Owner<'_>, id: &NativeId) -> EventId {
    EventId::<LlmCallRow>::derive(owner, &[id]).into()
}

/// Maps the OTLP `synthetic.call` events to the call's `core_llm_call_otel` facet; an event
/// without its ids, or with a number that doesn't parse, is malformed.
pub(crate) struct OtelNormalizer(LogStream);

impl OtelNormalizer {
    pub(crate) fn new(kind: HarnessKind, stream: StreamName) -> Self {
        Self(LogStream::new(
            kind,
            stream,
            event_kind,
            &[(CALL_EVENT, CALL_EVENT_FIELDS)],
        ))
    }
}

impl Normalizer for OtelNormalizer {
    fn id(&self) -> &NormalizerId {
        &self.0.id
    }

    fn version(&self) -> u32 {
        1
    }

    fn inputs(&self) -> &[RawInput] {
        &self.0.inputs
    }

    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        let RawSignal::Log(log) = &record.raw().signal else {
            return MapOutcome::Malformed;
        };
        let id = |key: &str| log.attributes.get(key)?.parse::<NativeId>().ok();
        let (Some(session_id), Some(call_id)) = (id("session_id"), id("call_id")) else {
            return MapOutcome::Malformed;
        };
        let number = |key: &str| log.attributes.get(key).map(|n| n.parse()).transpose();
        let (Ok(duration_ms), Ok(ttft_ms), Ok(http_status)) = (
            number("duration_ms"),
            number("ttft_ms"),
            log.attributes
                .get("http_status")
                .map(|n| n.parse::<u16>())
                .transpose(),
        ) else {
            return MapOutcome::Malformed;
        };
        let owner = Owner::Harness(&self.0.kind);
        MapOutcome::Mapped(MappedRows::from(CoreRow::LlmCallOtel(Box::new(
            LlmCallOtelRow {
                header: record.header(call(owner, &call_id), log.timestamp, BTreeMap::new()),
                session_id: SessionId::derive(owner, &[&session_id]),
                turn_id: id("turn_id").map(|turn| TurnId::derive(owner, &[&turn])),
                duration_ms,
                ttft_ms,
                http_status,
                requested_model: None,
                reasoning_effort: None,
                output_reasoning: None,
                cost_reported_nano_usd: None,
                service_tier: None,
                requested_speed: None,
                account: None,
                user_email: None,
                claude_code_organization_id: None,
                claude_code_user_id: None,
                person: None,
                claude_code_attribution: ClaudeCodeAttribution::default(),
                check: TokenCheck::default(),
            },
        ))))
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone as _;
    use proptest::prelude::*;
    use scry_pipeline::test_util::outcome;
    use scry_pipeline::{RawLog, RecordOutcome};

    use super::*;

    fn kind() -> HarnessKind {
        "synthetic".parse().expect("valid kind")
    }

    fn transcript() -> TranscriptNormalizer {
        TranscriptNormalizer::new(kind(), "synthetic.transcript".parse().expect("valid"))
    }

    fn otel() -> OtelNormalizer {
        OtelNormalizer::new(kind(), "synthetic.otel".parse().expect("valid"))
    }

    fn log(event_name: &str, body: &str, attributes: &[(&str, &str)]) -> RawRecord {
        RawRecord {
            block: 3,
            offset: 1,
            tenant_id: "0b1d6f5e-3c2a-4f7b-9e8d-1a2b3c4d5e6f"
                .parse()
                .expect("valid"),
            stream: "synthetic.transcript".parse().expect("valid"),
            resource: BTreeMap::new(),
            host: None,
            harness_version: None,
            signal: RawSignal::Log(RawLog {
                timestamp: Utc
                    .with_ymd_and_hms(2026, 10, 1, 0, 0, 9)
                    .single()
                    .expect("valid"),
                event_name: event_name.to_owned(),
                body: body.to_owned(),
                attributes: attributes
                    .iter()
                    .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                    .collect(),
                trace_id: None,
                span_id: None,
            }),
        }
    }

    fn rows(normalizer: &dyn Normalizer, raw: &RawRecord) -> Vec<CoreRow> {
        match normalizer.map(RowContext::new(raw, 1)) {
            MapOutcome::Mapped(rows) => rows.into_rows().into_vec(),
            outcome => panic!("not mapped: {outcome:?}"),
        }
    }

    fn native(id: &str) -> NativeId {
        id.parse().expect("valid id")
    }

    #[test]
    fn the_transcript_normalizer_maps_exactly_the_line_types_it_reads() {
        let records: Vec<RawRecord> = crate::generate::Generated::new()
            .transcripts
            .iter()
            .flat_map(|transcript| &transcript.lines)
            .map(|line| log("", line, &[]))
            .collect();
        let normalizers: [Box<dyn Normalizer>; 1] = [Box::new(transcript())];
        scry_pipeline::test_util::check_read_kinds(&normalizers, &records);
    }

    #[test]
    fn every_field_a_generated_record_carries_is_declared() {
        let generated = crate::generate::Generated::new();
        let lines = generated
            .transcripts
            .iter()
            .flat_map(|transcript| &transcript.lines)
            .map(|line| log("", line, &[]));
        let events = generated.call_events.iter().map(|event| {
            let attributes: Vec<(&str, &str)> = event
                .attributes
                .iter()
                .map(|(key, value)| (*key, value.as_str()))
                .collect();
            RawRecord {
                stream: "synthetic.otel".parse().expect("valid"),
                resource: BTreeMap::from([(
                    "service.name".to_owned(),
                    crate::SERVICE_NAME.to_owned(),
                )]),
                ..log(CALL_EVENT, &event.body, &attributes)
            }
        });
        let records: Vec<RawRecord> = lines.chain(events).collect();
        let normalizers: [Box<dyn Normalizer>; 2] = [Box::new(transcript()), Box::new(otel())];
        scry_pipeline::test_util::check_fields(&normalizers, &records);
    }

    #[test]
    fn a_subagent_session_names_its_parent_and_leaves_its_root_to_the_linker() {
        let raw = log(
            "",
            r#"{"type":"session","version":"1.0.0","session_id":"s-2","parent_session_id":"s-1","ts":"2026-10-01T00:00:00Z"}"#,
            &[],
        );
        let [CoreRow::Session(session)] = &rows(&transcript(), &raw)[..] else {
            panic!("one session row");
        };
        let owner = Owner::Harness(&session.harness);
        assert_eq!(
            session.header.event_id,
            SessionId::derive(owner, &[&native("s-2")]).into()
        );
        assert_eq!(
            session.parent_session_id,
            Some(SessionId::derive(owner, &[&native("s-1")]))
        );
        assert_eq!(session.relation, Some(Relation::Subagent));
        assert_eq!(session.root_session_id, None);
    }

    #[test]
    fn a_call_keeps_its_buckets_and_its_facet_shares_its_id() {
        let line = log(
            "",
            r#"{"type":"call","session_id":"s-1","turn_id":"t-1","call_id":"c-1","ts":"2026-10-01T00:00:05Z","model":"synth-large","speed":"fast","input_uncached":12,"cache_read":300,"output":40}"#,
            &[],
        );
        let [CoreRow::LlmCall(call)] = &rows(&transcript(), &line)[..] else {
            panic!("one call row");
        };
        assert_eq!(
            call.tokens,
            TokenBuckets {
                input_uncached: Some(12),
                cache_read: Some(300),
                cache_write_5m: None,
                cache_write_1h: None,
                output: Some(40),
            }
        );
        assert_eq!(
            call.served_model,
            Some("synth-large".parse().expect("valid"))
        );
        assert_eq!(call.speed, Some(Speed::Fast));
        assert!(call.step.turn_id.is_some());
        let copies = (crate::calls::STREAMS[0].read)(&line).expect("a call");
        let scry_count::Held::Model(copy) = &copies[0].holds else {
            panic!("model")
        };
        assert_eq!(copies.len(), 1);
        assert_eq!(copy.id.event(), call.header.event_id);
        assert_eq!(copies[0].at, call.step.start_time);
        assert_eq!(
            copy.tokens,
            scry_pipeline::call_tokens(call.tokens, None).expect("tokens")
        );
        assert_eq!(copy.speed, call.speed);

        let event = log(
            CALL_EVENT,
            "",
            &[
                ("session_id", "s-1"),
                ("turn_id", "t-1"),
                ("call_id", "c-1"),
                ("duration_ms", "1830"),
                ("ttft_ms", "410"),
                ("http_status", "200"),
            ],
        );
        let [CoreRow::LlmCallOtel(facet)] = &rows(&otel(), &event)[..] else {
            panic!("one facet row");
        };
        assert_eq!(facet.header.event_id, call.header.event_id);
        assert_eq!(facet.session_id, call.step.session_id);
        assert_eq!(facet.turn_id, call.step.turn_id);
        assert_eq!(
            (facet.duration_ms, facet.ttft_ms, facet.http_status),
            (Some(1830), Some(410), Some(200))
        );
    }

    #[test]
    fn end_facts_name_their_steps() {
        let turn = log(
            "",
            r#"{"type":"turn","session_id":"s-1","turn_id":"t-1","ts":"2026-10-01T00:00:01Z"}"#,
            &[],
        );
        let end = log(
            "",
            r#"{"type":"turn_end","session_id":"s-1","turn_id":"t-1","ts":"2026-10-01T00:00:09Z","status":"ok"}"#,
            &[],
        );
        let ([turn], [end]) = (
            &rows(&transcript(), &turn)[..],
            &rows(&transcript(), &end)[..],
        ) else {
            panic!("one row each");
        };
        assert_eq!(turn.header().event_id, end.header().event_id);
        assert_eq!(end.turn_id(), turn.turn_id());

        let session = log(
            "",
            r#"{"type":"session","session_id":"s-1","ts":"2026-10-01T00:00:00Z"}"#,
            &[],
        );
        let session_end = log(
            "",
            r#"{"type":"session_end","session_id":"s-1","ts":"2026-10-01T00:01:00Z","status":"ok"}"#,
            &[],
        );
        assert_eq!(
            rows(&transcript(), &session)[0].session_id(),
            rows(&transcript(), &session_end)[0].session_id()
        );
    }

    #[test]
    fn bad_records_are_malformed_and_other_kinds_unmapped() {
        for body in ["not json", r#"{"type":"turn"}"#] {
            assert_eq!(
                transcript().map(RowContext::new(&log("", body, &[]), 1)),
                MapOutcome::Malformed,
                "{body}"
            );
        }
        let malformed = [
            &[("session_id", "s-1")][..],
            &[
                ("session_id", "s-1"),
                ("call_id", "c-1"),
                ("duration_ms", "-1"),
            ],
            &[
                ("session_id", "s-1"),
                ("call_id", "c-1"),
                ("http_status", "70000"),
            ],
        ];
        for attributes in malformed {
            assert_eq!(
                otel().map(RowContext::new(&log(CALL_EVENT, "", attributes), 1)),
                MapOutcome::Malformed,
                "{attributes:?}"
            );
        }
        let unknown = log("", r#"{"type":"unknown"}"#, &[]);
        assert_eq!(
            outcome(&[Box::new(transcript())], &unknown),
            RecordOutcome::Unmapped
        );
        let other = RawRecord {
            stream: "synthetic.otel".parse().expect("valid"),
            ..log("synthetic.other", "", &[])
        };
        assert_eq!(
            outcome(&[Box::new(otel())], &other),
            RecordOutcome::Unmapped
        );
    }

    #[test]
    fn a_call_time_outside_nanoseconds_cannot_enter_a_call_list() {
        let body =
            r#"{"type":"call","session_id":"example","call_id":"one","ts":"2500-01-01T00:00:00Z"}"#;
        assert!((crate::calls::STREAMS[0].read)(&log("", body, &[])).is_err());
    }

    #[test]
    fn missing_tokens_are_distinct_from_an_explicit_zero() {
        let read = |output: &str| {
            let body = format!(
                r#"{{"type":"call","session_id":"example","call_id":"one","ts":"2026-10-01T00:00:00Z","turn_id":false,"output":{output}}}"#
            );
            let lines = (crate::calls::STREAMS[0].read)(&log("", &body, &[])).expect("call");
            let scry_count::Held::Model(call) = &lines[0].holds else {
                panic!("model")
            };
            call.tokens
        };
        assert_eq!(read("null"), None);
        assert_eq!(
            read("0"),
            scry_count::Tokens::from_readings([None, None, None, None, Some(0), None])
                .expect("zero")
        );
    }

    proptest! {
        #[test]
        fn map_never_panics(body in any::<String>(), value in any::<String>()) {
            let _ = (crate::calls::STREAMS[0].read)(&log("", &body, &[]));
            let _ = transcript().map(RowContext::new(&log("", &body, &[]), 1));
            let attributes = [
                ("session_id", value.as_str()),
                ("call_id", value.as_str()),
                ("duration_ms", value.as_str()),
                ("http_status", value.as_str()),
            ];
            let _ = otel().map(RowContext::new(&log(CALL_EVENT, &body, &attributes), 1));
        }
    }
}
