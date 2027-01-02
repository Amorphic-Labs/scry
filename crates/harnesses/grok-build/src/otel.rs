//! Grok's external schema v1 (`xai-grok-telemetry/src/external/{emit,schema}.rs`
//! at 2bdd1d6a). `api_request` is emitted on `ModelResponseReceived`. The parallel
//! token metrics and the prompt ledger must not add to its counts.

use scry_pipeline::{Field, MapOutcome, NativeIds, RawLog, RawRecord, RawSignal, RowContext};
use scry_schema::{
    ClaudeCodeAttribution, CoreRow, CoreTable, EventId, LlmCallId, LlmCallOtelRow, LlmCallRow,
    NativeId, RecordKind, SessionEndRow, StepHeader, StepStatus, TokenBuckets, TokenCheck,
};

use crate::rows::{Attributes, Place};
use crate::{LogRows, OTEL, OWNER, Reader, session_id, start_time};

pub(super) const REQUEST: &str = "grok_code.api_request";
const END: &str = "grok_code.session_end";

fn kind(raw: &RawRecord) -> Option<RecordKind> {
    let RawSignal::Log(log) = &raw.signal else {
        return None;
    };
    log.event_name.parse().ok()
}

pub(super) fn reader() -> Reader {
    let request = [
        Field::column("session.id", "core_llm_call.session_id"),
        Field::column("turn_number", "core_llm_call.turn_id"),
        Field::column("event.sequence", "core_llm_call.request_id"),
        Field::column("prompt.id", "core_llm_call.attributes"),
        Field::column("model", "core_llm_call.requested_model"),
        Field::column("duration_ms", "core_llm_call_otel.duration_ms"),
        Field::column("stop_reason", "core_llm_call.attributes"),
        Field::column("input_tokens", "core_llm_call.input_uncached"),
        Field::column("output_tokens", "core_llm_call.output"),
        Field::column("reasoning_tokens", "core_llm_call.output_reasoning"),
        Field::column("cache_read_tokens", "core_llm_call.cache_read"),
        Field::column("cache_creation_tokens", "core_llm_call.attributes"),
        Field::column(
            "cost_usd_micros",
            "core_llm_call_otel.cost_reported_nano_usd",
        ),
        Field::column("user.id", "core_llm_call_otel.account"),
        Field::column("user.email", "core_llm_call_otel.user_email"),
    ];
    let end = [
        Field::column("session.id", "core_session_end.session_id"),
        Field::column("event.sequence", "core_session_end.event_id"),
        Field::column("duration_secs", "core_session_end.attributes"),
        Field::column("model", "core_session_end.attributes"),
        Field::column("turn_count", "core_session_end.attributes"),
        Field::column("tool_call_count", "core_session_end.attributes"),
        Field::column("compaction_count", "core_session_end.attributes"),
    ];
    let read = [(REQUEST, &request[..]), (END, &end[..])].map(|(name, fields)| {
        let fields = fields
            .iter()
            .copied()
            .chain([
                Field::dropped(
                    "resource.service.version",
                    "the store stamps the version on each row header",
                ),
                Field::dropped("resource.service.name", "identifies the OTLP stream"),
                Field::dropped("resource.grok_code.schema.version", "only v1 is mapped"),
            ])
            .collect();
        (name, fields)
    });
    Reader::new(
        OTEL,
        kind,
        read,
        &[
            "grok_code.user_prompt",
            "grok_code.assistant_response",
            "grok_code.turn_completed",
            "grok_code.tool_result",
            "grok_code.compaction",
            "grok_code.contextual_tip",
        ],
        map,
    )
}

// The sequence is process-local and can restart on resume. Emission time
// travels with the event across retries; the raw block and offset do not.
fn request_id(log: &RawLog) -> Option<NativeId> {
    let sequence = log.attributes.get("event.sequence")?.parse::<u64>().ok()?;
    let timestamp = log.timestamp.timestamp_nanos_opt()?;
    format!("{timestamp}:{sequence}").parse().ok()
}

pub(super) fn ids(log: &RawLog) -> NativeIds {
    let mut ids = NativeIds {
        session: log
            .attributes
            .get("session.id")
            .and_then(|id| id.parse().ok()),
        ..NativeIds::default()
    };
    if log.event_name == REQUEST {
        ids.turn = log
            .attributes
            .get("turn_number")
            .and_then(|id| id.parse::<u64>().ok()?.to_string().parse().ok());
        ids.call = request_id(log);
    }
    ids
}

fn map(record: RowContext<'_>, log: &RawLog) -> LogRows {
    if record
        .raw()
        .resource
        .get("grok_code.schema.version")
        .is_some_and(|version| version != "v1")
    {
        return Err(MapOutcome::Unmapped);
    }
    let native = ids(log);
    let session = native.session.ok_or(MapOutcome::Malformed)?;
    match log.event_name.as_str() {
        END => {
            let key = request_id(log).ok_or(MapOutcome::Malformed)?;
            let id = EventId::derive_in(CoreTable::SessionEnd, OWNER, &[&session, &key]);
            let attributes = [
                "duration_secs",
                "model",
                "turn_count",
                "tool_call_count",
                "compaction_count",
            ]
            .into_iter()
            .filter_map(|key| {
                Some((
                    format!("grok-build.{key}"),
                    log.attributes.get(key)?.clone(),
                ))
            })
            .collect();
            Ok(vec![CoreRow::SessionEnd(Box::new(SessionEndRow {
                header: record.header(id, log.timestamp, attributes),
                session_id: session_id(&session),
                end_time: log.timestamp,
                status: StepStatus::Unknown,
                reason: None,
            }))])
        }
        REQUEST => {
            let place = Place {
                record,
                session,
                turn: native.turn,
                at: log.timestamp,
            };
            request(&place, log, native.call.ok_or(MapOutcome::Malformed)?)
        }
        _ => Err(MapOutcome::Unmapped),
    }
}

fn request(place: &Place<'_>, log: &RawLog, request_id: NativeId) -> LogRows {
    let attr = |key| log.attributes.get(key).map(String::as_str);
    let number = |key| {
        attr(key)
            .map(str::parse::<u64>)
            .transpose()
            .map_err(|_| MapOutcome::Malformed)
    };
    let duration_ms = number("duration_ms")?;
    let model = attr("model")
        .map(str::parse::<scry_schema::ModelId>)
        .transpose()
        .map_err(|_| MapOutcome::Malformed)?;
    let cache_read = number("cache_read_tokens")?;
    let cache_creation = number("cache_creation_tokens")?;
    let input = number("input_tokens")?;
    let output = number("output_tokens")?;
    let output_reasoning = number("reasoning_tokens")?;
    // input_tokens is the full prompt. Grok gives no cache write lifetime,
    // so retain that count separately instead of pretending it is a 5m write.
    let input_uncached = match (input, cache_read, cache_creation) {
        (Some(total), Some(read), Some(write)) => Some(
            total
                .checked_sub(read)
                .and_then(|rest| rest.checked_sub(write))
                .ok_or(MapOutcome::Malformed)?,
        ),
        _ => None,
    };
    let mut attributes = Attributes::new();
    for (source, name) in [
        ("cache_creation_tokens", "cache_creation_tokens"),
        ("prompt.id", "otel_prompt_id"),
        ("stop_reason", "stop_reason"),
        ("event.sequence", "event_sequence"),
    ] {
        if let Some(value) = attr(source) {
            attributes.insert(format!("grok-build.{name}"), value.into());
        }
    }
    let id = LlmCallId::derive(OWNER, &[&place.session, &request_id]);
    let step = StepHeader {
        start_time: start_time(log.timestamp, duration_ms)?,
        end_time: Some(log.timestamp),
        trace_id: log.trace_id.clone(),
        span_id: log.span_id.clone(),
        ..place.step(StepStatus::Ok)
    };
    let cost = number("cost_usd_micros")?
        .map(|micros| micros.checked_mul(1_000).ok_or(MapOutcome::Malformed))
        .transpose()?;
    let facet = LlmCallOtelRow {
        header: place
            .record
            .header(id.into(), log.timestamp, Attributes::new()),
        session_id: step.session_id,
        turn_id: step.turn_id,
        duration_ms,
        ttft_ms: None,
        http_status: None,
        requested_model: model.clone(),
        reasoning_effort: None,
        output_reasoning,
        cost_reported_nano_usd: cost,
        service_tier: None,
        requested_speed: None,
        account: attr("user.id").map(Into::into),
        user_email: attr("user.email").map(Into::into),
        claude_code_organization_id: None,
        claude_code_user_id: None,
        person: place.record.raw().person().map(Into::into),
        claude_code_attribution: ClaudeCodeAttribution::default(),
        check: TokenCheck::default(),
    };
    let call = LlmCallRow {
        header: place.record.header(id.into(), step.start_time, attributes),
        step,
        request_id,
        requested_model: model,
        served_model: None,
        tokens: TokenBuckets {
            input_uncached,
            cache_read,
            cache_write_5m: None,
            cache_write_1h: None,
            output,
        },
        output_reasoning,
        source_offset: None,
        claude_code_api_request_id: None,
        claude_code_agent_id: None,
        claude_code_agent_name: None,
        claude_code_inference_geo: None,
        reasoning_effort: None,
        service_tier: None,
        speed: None,
        requested_speed: None,
    };
    Ok(vec![
        CoreRow::LlmCall(Box::new(call)),
        CoreRow::LlmCallOtel(Box::new(facet)),
    ])
}
