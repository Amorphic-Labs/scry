//! Keep the rollout holder separate from the thread whose totals it copied.

use crate::{
    OTEL, ROLLOUT, capture,
    normalize::{
        conversation::{
            Usage, call_id, owner,
            rollout::{Calendar, TokenInfo, TotalUsage},
            session_id, speed_of, stamped,
        },
        tools::tool_call,
    },
};
use chrono::{DateTime, Utc};
use scry_count::{CallKey, CallLine, Held, LineOrigin, ModelCallLine};
use scry_pipeline::{CallReading, CallStream, RawRecord, RawSignal, call_tokens, envelope};
use scry_schema::{
    CoreTable, EventId, NativeId, SessionId, Speed,
    UncountedReason::{self, Damaged, ImplausibleTokens},
    UsageSource,
};
use serde::Deserialize;
use serde_json::Value;

pub(super) const STREAMS: &[CallStream] = &[
    CallStream {
        stream: ROLLOUT,
        version: 3,
        read: rollout,
    },
    CallStream {
        stream: OTEL,
        version: 2,
        read: telemetry,
    },
];

#[derive(Deserialize)]
struct Line {
    timestamp: Option<DateTime<Utc>>,
    #[serde(flatten)]
    item: Payload,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Payload {
    SessionMeta {
        payload: Meta,
    },
    TokenUsageRecord {
        payload: Record,
    },
    ResponseItem {
        payload: Response,
    },
    EventMsg {
        payload: Event,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Meta {
    id: NativeId,
    forked_from_id: Option<NativeId>,
    parent_thread_id: Option<NativeId>,
    source: Option<Value>,
}

#[derive(Deserialize)]
struct Record {
    thread_id: NativeId,
    turn_id: Option<Value>,
    response_id: NativeId,
    model: Option<String>,
    usage: Usage,
    // A damaged running total cannot invalidate the response's own counts.
    thread_token_usage: Option<Value>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Response {
    FunctionCall {
        call_id: NativeId,
    },
    CustomToolCall {
        call_id: NativeId,
    },
    Message {
        role: Option<String>,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Event {
    TaskStarted,
    TokenCount {
        info: Option<TokenInfo>,
    },
    #[serde(other)]
    Other,
}

#[derive(Clone, Copy)]
struct Reading<'a> {
    position: Option<(EventId, u64)>,
    session: SessionId,
    at: DateTime<Utc>,
    model: Option<&'a str>,
    tier: Option<&'a str>,
    origin: LineOrigin,
}

impl Reading<'_> {
    fn line(&self, holds: Held) -> CallLine {
        CallLine {
            session: self.session,
            at: self.at,
            holds,
        }
    }

    fn model_call(
        &self,
        id: CallKey,
        usage: Usage,
        source: UsageSource,
    ) -> Result<CallLine, UncountedReason> {
        if usage.is_implausible(self.model) {
            return Err(ImplausibleTokens);
        }
        let model = self
            .model
            .filter(|_| source != UsageSource::Unexplained)
            .and_then(|s| s.parse().ok());
        let speed = match self.tier {
            None if self.origin == LineOrigin::ModelTelemetry => Some(Speed::Standard),
            tier => tier.and_then(speed_of),
        };
        Ok(self.line(Held::Model(ModelCallLine {
            position: self.position,
            id,
            model,
            tokens: call_tokens(usage.buckets(), None)?,
            reasoning: u32::try_from(usage.counts()[4]).map_err(|_| ImplausibleTokens)?,
            parts: Box::default(),
            is_finished: true,
            origin: self.origin,
            source,
            speed,
            service_tier: self.tier.and_then(|t| t.parse().ok()),
            region: None,
        })))
    }

    fn totals(&self, raw: &RawRecord, thread: &NativeId, info: TokenInfo) -> CallReading {
        if info.is_damaged(raw) {
            return Err(ImplausibleTokens);
        }
        if stamped(raw, &capture::IN_FORWARDED_REVIEW).is_some() {
            return Ok(Vec::new());
        }
        let readings = if matches!(self.origin, LineOrigin::Copied { .. }) {
            if stamped(raw, &capture::COPY_HAS_RECORDS).is_some() {
                return Ok(Vec::new());
            }
            info.copied_usage().into_iter().collect()
        } else {
            if stamped(raw, &capture::COPY_BASELINE).is_some_and(|total| info.repeats(total)) {
                return Ok(Vec::new());
            }
            info.counted_usage(raw, self.at, Calendar::AtQuery)
        };
        readings
            .into_iter()
            .map(|reading| {
                let call = EventId::derive(owner(), &[thread, &reading.name]);
                self.model_call(
                    CallKey::RunningTotal {
                        call,
                        offset: raw.file_offset().ok_or(Damaged)?,
                    },
                    reading.usage,
                    reading.source,
                )
            })
            .collect()
    }
}

fn rollout(raw: &RawRecord) -> CallReading {
    let RawSignal::Log(log) = &raw.signal else {
        return Ok(Vec::new());
    };
    let Line { timestamp, item } = serde_json::from_str(&log.body).map_err(|_| Damaged)?;
    let at = timestamp
        .filter(|t| t.timestamp_nanos_opt().is_some())
        .or_else(|| stamped(raw, &capture::PRECEDING_TIME)?.parse().ok())
        .ok_or(Damaged)?;
    let inherited = stamped(raw, &capture::INHERITED_BY).and_then(|s| s.parse::<NativeId>().ok());
    let file = log
        .attributes
        .get(envelope::FILE)
        .and_then(|path| capture::thread_of(path));
    let inherited_copy = inherited.is_some();
    let holder = file
        .or(inherited)
        .or_else(|| match &item {
            Payload::SessionMeta { payload } => Some(payload.id.clone()),
            Payload::TokenUsageRecord { payload } => Some(payload.thread_id.clone()),
            _ => None,
        })
        .ok_or(Damaged)?;
    let session = session_id(&holder);
    let from = stamped(raw, &capture::COPIED_FROM).and_then(|s| s.parse::<NativeId>().ok());
    let model = stamped(raw, &capture::COPY_MODEL).or_else(|| stamped(raw, &capture::MODEL));
    let copied = match &item {
        Payload::TokenUsageRecord { payload } => payload.thread_id != holder,
        _ => from.is_some() || inherited_copy,
    };
    let reading = Reading {
        position: if matches!(
            &item,
            Payload::TokenUsageRecord { .. }
                | Payload::EventMsg {
                    payload: Event::TokenCount { .. }
                }
        ) {
            raw.file_position(session)
        } else {
            None
        },
        session,
        at,
        model,
        tier: stamped(raw, &capture::THREAD_SERVICE_TIER),
        origin: if copied {
            LineOrigin::Copied {
                from: from.as_ref().map(session_id),
                has_new_time: true,
            }
        } else {
            LineOrigin::Own
        },
    };
    read_item(raw, item, reading, &holder, from.as_ref())
}

fn read_item(
    raw: &RawRecord,
    item: Payload,
    reading: Reading<'_>,
    holder: &NativeId,
    from: Option<&NativeId>,
) -> CallReading {
    let copied = matches!(reading.origin, LineOrigin::Copied { .. });
    let Reading { session, at, .. } = reading;
    let line = |holds| CallLine { session, at, holds };
    match item {
        Payload::SessionMeta { payload } if &payload.id == holder => {
            let mut lines = vec![line(Held::Own)];
            let parent = payload
                .forked_from_id
                .or(payload.parent_thread_id)
                .or_else(|| {
                    payload
                        .source?
                        .pointer("/subagent/thread_spawn/parent_thread_id")?
                        .as_str()?
                        .parse()
                        .ok()
                });
            if let Some(parent) = parent {
                lines.push(line(Held::Parent(session_id(&parent))));
            }
            Ok(lines)
        }
        Payload::TokenUsageRecord { payload } => {
            let Record {
                response_id,
                model,
                usage,
                thread_id,
                turn_id,
                thread_token_usage,
            } = payload;
            // A repeated record can follow the next turn's model change.
            let same_turn = turn_id
                .as_ref()
                .and_then(Value::as_str)
                .zip(stamped(raw, &capture::MODEL_TURN).or_else(|| stamped(raw, &capture::TURN_ID)))
                .is_none_or(|(record, turn)| record == turn);
            let mut reading = Reading {
                model: model.as_deref().or(reading.model.filter(|_| same_turn)),
                ..reading
            };
            let key = CallKey::Request {
                call: call_id(&response_id),
                message: 0,
            };
            if copied {
                reading.origin = LineOrigin::Copied {
                    from: Some(session_id(&thread_id)),
                    has_new_time: true,
                };
            }
            let mut lines = vec![reading.model_call(key, usage, UsageSource::Recorded)?];
            if let Some(total) =
                thread_token_usage.and_then(|v| serde_json::from_value::<TotalUsage>(v).ok())
            {
                lines.push(line(Held::CoveredTotal(EventId::derive(
                    owner(),
                    &[&thread_id, &total.response_name()],
                ))));
            }
            Ok(lines)
        }
        Payload::EventMsg {
            payload: Event::TokenCount { info: Some(info) },
        } => {
            if copied && from.is_none() {
                return Ok(vec![line(Held::CopiedWithoutCounts)]);
            }
            reading.totals(raw, from.unwrap_or(holder), info)
        }
        Payload::EventMsg {
            payload: Event::TaskStarted,
        } if !copied => Ok(vec![line(Held::Own)]),
        Payload::ResponseItem {
            payload: Response::FunctionCall { call_id } | Response::CustomToolCall { call_id },
        } => Ok(vec![line(Held::Tool {
            id: tool_call(&call_id),
            is_copied: copied,
        })]),
        Payload::ResponseItem {
            payload: Response::Message { role },
        } if copied && role.as_deref() == Some("assistant") => {
            Ok(vec![line(Held::CopiedWithoutCounts)])
        }
        Payload::SessionMeta { .. }
        | Payload::ResponseItem { .. }
        | Payload::EventMsg { .. }
        | Payload::Other => Ok(Vec::new()),
    }
}

fn telemetry(raw: &RawRecord) -> CallReading {
    let RawSignal::Log(log) = &raw.signal else {
        return Ok(Vec::new());
    };
    let text = |key: &str| log.attributes.get(key).map(String::as_str);
    if capture::event_name(log) != "codex.sse_event"
        || text("event.kind") != Some("response.completed")
        || text("error.message").is_some()
        || text("input_token_count").is_none()
    {
        return Ok(Vec::new());
    }
    let number = |key| {
        text(key)
            .map(str::parse::<u64>)
            .transpose()
            .map_err(|_| Damaged)
    };
    let output = number("output_token_count")?.ok_or(Damaged)?;
    let tier = text("service_tier");
    if output == 0 && tier.is_none() && text("model_reasoning_effort").is_none() {
        return Ok(Vec::new());
    }
    let usage = Usage::of([
        number("input_token_count")?.ok_or(Damaged)?,
        number("cached_token_count")?.ok_or(Damaged)?,
        number("cache_write_token_count")?.unwrap_or_default(),
        output,
        number("reasoning_token_count")?.unwrap_or_default(),
    ]);
    let thread = text("conversation.id")
        .and_then(|s| s.parse().ok())
        .ok_or(Damaged)?;
    let time = text("event.timestamp")
        .and_then(|s| s.parse::<NativeId>().ok())
        .ok_or(Damaged)?;
    let reading = Reading {
        position: None,
        session: session_id(&thread),
        at: time
            .as_str()
            .parse::<DateTime<Utc>>()
            .ok()
            .filter(|at| at.timestamp_nanos_opt().is_some())
            .ok_or(Damaged)?,
        model: text("model"),
        tier,
        origin: LineOrigin::ModelTelemetry,
    };
    let event = EventId::derive_in(CoreTable::LlmCallOtel, owner(), &[&thread, &time]);
    let key = CallKey::Request {
        call: scry_schema::LlmCallId::from_bytes(*event.as_bytes()),
        message: 0,
    };
    Ok(vec![reading.model_call(
        key,
        usage,
        UsageSource::Recorded,
    )?])
}
