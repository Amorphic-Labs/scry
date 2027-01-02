//! Each block of a reply can be the only surviving copy of its usage.

use chrono::{DateTime, Utc};
use scry_count::{CallKey, CallLine, Held, LineOrigin, ModelCallLine};
use scry_pipeline::{CallReading, CallStream, RawRecord, RawSignal, call_tokens};
use scry_schema::{
    AttributeKey, EventId, ModelId, NativeId,
    UncountedReason::{Damaged, ImplausibleTokens},
    UsageSource,
};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};
use std::sync::LazyLock;

use crate::{
    OTEL, TRANSCRIPT,
    capture::{self, lenient},
    normalize::{
        ForkedFrom,
        conversation::{
            call_id, otel, owner, session_id, session_tokens,
            transcript::{Usage, fork_launcher},
        },
        inventory,
        tools::tool_call_id,
    },
};

pub(super) const STREAMS: &[CallStream] = &[
    CallStream {
        stream: TRANSCRIPT,
        version: 3,
        read: transcript,
    },
    CallStream {
        stream: OTEL,
        version: 1,
        read: telemetry,
    },
];
pub(crate) static PRECEDING_TIME: LazyLock<AttributeKey> =
    LazyLock::new(|| "claude-code.preceding_time".parse().expect("attribute key"));

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Line<'a> {
    #[serde(rename = "type")]
    kind: String,
    session_id: NativeId,
    #[serde(default, deserialize_with = "lenient")]
    agent_id: Option<NativeId>,
    is_sidechain: Option<bool>,
    timestamp: Option<DateTime<Utc>>,
    #[serde(default, deserialize_with = "lenient")]
    uuid: Option<NativeId>,
    forked_from: Option<ForkedFrom>,
    #[serde(default, deserialize_with = "lenient")]
    request_session_id: Option<NativeId>,
    #[serde(default, deserialize_with = "lenient")]
    request_id: Option<NativeId>,
    #[serde(default, deserialize_with = "lenient")]
    requested_model: Option<ModelId>,
    is_api_error_message: Option<bool>,
    tool_use_result: Option<serde::de::IgnoredAny>,
    #[serde(borrow)]
    message: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Reply<'a> {
    #[serde(default, deserialize_with = "lenient")]
    id: Option<NativeId>,
    #[serde(default, deserialize_with = "lenient")]
    model: Option<ModelId>,
    #[serde(default, deserialize_with = "lenient")]
    stop_reason: Option<String>,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Block {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default, deserialize_with = "lenient")]
    id: Option<NativeId>,
}

fn transcript(raw: &RawRecord) -> CallReading {
    let RawSignal::Log(log) = &raw.signal else {
        return Ok(Vec::new());
    };
    let line: Line = serde_json::from_str(&log.body).map_err(|_| Damaged)?;
    let time = line
        .timestamp
        .filter(|t| t.timestamp_nanos_opt().is_some())
        .or_else(|| raw.resource.get(PRECEDING_TIME.as_str())?.parse().ok());
    if line.kind == "cost-state" {
        return session_tokens::readings(raw, log, time);
    }
    let Some(at) = time else {
        return Ok(Vec::new());
    };
    let agent = capture::line_agent(line.agent_id.as_ref(), line.is_sidechain);
    let session = session_id(agent.unwrap_or(&line.session_id));
    let mut lines = Vec::new();
    let mut push = |holds| lines.push(CallLine { session, at, holds });
    let from = line
        .forked_from
        .as_ref()
        .and_then(|f| f.session_id.as_ref())
        .or_else(|| {
            capture::copied_request(
                Some(&line.kind),
                Some(&line.session_id),
                line.request_session_id.as_ref(),
                agent.is_some(),
            )
        });
    let copied = from.is_some() || capture::is_fork_copy(raw, line.forked_from.as_ref());
    if let Some(parent) = from.or(agent.map(|_| &line.session_id)) {
        push(Held::Parent(session_id(parent)));
    }
    if !copied && matches!(line.kind.as_str(), "user" | "queue-operation" | "system") {
        push(Held::Own);
    }
    let Some(message) = line.message else {
        return Ok(lines);
    };
    if line.kind == "user"
        && agent.is_some()
        && line.is_sidechain == Some(true)
        && line.tool_use_result.is_none()
        && let Ok(user) = serde_json::from_str::<Value>(message.get())
        && let Some(tool) = user["content"]
            .as_array()
            .and_then(|blocks| fork_launcher(blocks))
    {
        push(Held::CopiesEnd);
        push(Held::LaunchedBy(tool_call_id(&tool)));
    }
    if line.kind != "assistant" || line.is_api_error_message == Some(true) {
        return Ok(lines);
    }
    let reply: Reply = serde_json::from_str(message.get()).map_err(|_| Damaged)?;
    if let Some(blocks) = reply
        .content
        .and_then(|v| serde_json::from_str::<Vec<&RawValue>>(v.get()).ok())
    {
        for block in blocks {
            if let Ok(block) = serde_json::from_str::<Block>(block.get())
                && block.kind == "tool_use"
                && let Some(tool) = block.id
            {
                push(Held::Tool {
                    id: tool_call_id(&tool),
                    is_copied: copied,
                });
            }
        }
    }
    let Some(model) = reply.model.as_ref().or(line.requested_model.as_ref()) else {
        return Ok(lines);
    };
    if model.as_str() == "<synthetic>" {
        return Ok(lines);
    }
    let origin = if copied {
        LineOrigin::Copied {
            from: from.map(session_id),
            has_new_time: false,
        }
    } else {
        LineOrigin::Own
    };
    let id = line.key(raw, reply.id.as_ref()).ok_or(Damaged)?;
    let mut call = model_call(id, model.clone(), origin, reply)?;
    call.position = raw.file_position(session);
    push(Held::Model(call));
    Ok(lines)
}

fn model_call(
    id: CallKey,
    model: ModelId,
    origin: LineOrigin,
    reply: Reply<'_>,
) -> Result<ModelCallLine, scry_schema::UncountedReason> {
    let stopped = reply.stop_reason.is_some();
    let mut call = ModelCallLine {
        position: None,
        id,
        model: Some(model),
        tokens: None,
        reasoning: 0,
        parts: Box::default(),
        is_finished: stopped,
        origin,
        source: UsageSource::Recorded,
        speed: None,
        service_tier: None,
        region: None,
    };
    if let Some(usage) = reply.usage {
        if usage.is_implausible(call.model.as_ref()) {
            return Err(ImplausibleTokens);
        }
        // A streamed block can carry placeholder output and iterations until the stop line.
        call.tokens = call_tokens(usage.counts.buckets(stopped), None)?;
        if stopped {
            call.parts = usage
                .iterations()
                .map(|(part, buckets)| {
                    Ok((
                        part.model.clone(),
                        call_tokens(buckets, None)?.ok_or(Damaged)?,
                    ))
                })
                .collect::<Result<_, _>>()?;
            if !usage.iterations.as_ref().is_some_and(Vec::is_empty) {
                call.reasoning = u32::try_from(
                    usage
                        .output_tokens_details
                        .and_then(|d| d.thinking_tokens)
                        .unwrap_or_default(),
                )
                .map_err(|_| ImplausibleTokens)?;
            }
        }
        call.speed = usage.speed;
        call.service_tier = usage.service_tier;
        call.region = usage.inference_geo;
    }
    Ok(call)
}

// Zero is reserved for a request whose message was never recorded.
fn tag(id: &NativeId) -> u32 {
    let event = call_id(id);
    u32::from_le_bytes(
        event.as_bytes()[..4]
            .try_into()
            .expect("an event id has sixteen bytes"),
    )
    .max(1)
}

impl Line<'_> {
    fn key(&self, raw: &RawRecord, message: Option<&NativeId>) -> Option<CallKey> {
        let stamped = |key: &AttributeKey| raw.resource.get(key.as_str())?.parse::<NativeId>().ok();
        let prior_message = stamped(&capture::MESSAGE_ID);
        let message = message.or(prior_message.as_ref());
        if let Some(first) = stamped(&capture::REPLY_LINE) {
            return Some(CallKey::Message {
                message: call_id(message.unwrap_or(&first)).into(),
                line: tag(&first),
            });
        }
        let prior = stamped(&capture::REUSED_REQUEST).or_else(|| {
            stamped(&capture::REPLY_KEY)
                .filter(|id| Some(id) != message && Some(id) != self.uuid.as_ref())
        });
        if let Some(request) = self.request_id.as_ref().or(prior.as_ref()) {
            return Some(CallKey::Request {
                call: call_id(request),
                message: message.map_or(0, tag),
            });
        }
        let original = self
            .forked_from
            .as_ref()
            .and_then(|f| f.message_uuid.as_ref())
            .or(self.uuid.as_ref())?;
        Some(CallKey::Message {
            message: call_id(message.unwrap_or(original)).into(),
            line: tag(original),
        })
    }
}

fn telemetry(raw: &RawRecord) -> CallReading {
    let RawSignal::Log(log) = &raw.signal else {
        return Ok(Vec::new());
    };
    if inventory::event_name(log) != "api_request" {
        return Ok(Vec::new());
    }
    let ids = capture::ids(raw);
    let native = ids.session.ok_or(Damaged)?;
    let text = |key: &str| log.attributes.get(key).map(String::as_str);
    let (call, origin) = if let Some(request) = ids.call {
        (call_id(&request), LineOrigin::Telemetry)
    } else {
        let id = |key| {
            text(key)
                .and_then(|t| t.parse::<NativeId>().ok())
                .ok_or(Damaged)
        };
        let call = EventId::derive(
            owner(),
            &[&native, &id("event.timestamp")?, &id("event.sequence")?],
        );
        let origin = if text("query_source").is_some_and(otel::is_transcript_query) {
            LineOrigin::SessionTelemetry
        } else {
            LineOrigin::Telemetry
        };
        (call, origin)
    };
    Ok(vec![CallLine {
        session: session_id(&native),
        at: log.timestamp,
        holds: Held::Model(ModelCallLine {
            position: None,
            id: CallKey::Request { call, message: 0 },
            model: text("model").and_then(|s| s.parse().ok()),
            tokens: call_tokens(otel::readings(log)?, None)?,
            reasoning: 0,
            parts: Box::default(),
            is_finished: true,
            origin,
            source: UsageSource::Recorded,
            speed: otel::requested_speed(text("speed")),
            service_tier: None,
            region: None,
        }),
    }])
}
