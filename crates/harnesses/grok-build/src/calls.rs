//! Grok's updates identify the original tool, while only telemetry records model requests.
use crate::{OTEL, OWNER, UPDATES, otel, session_id};
use chrono::DateTime;
use scry_count::{CallKey, CallLine, Held, LineOrigin, ModelCallLine};
use scry_pipeline::{CallReading, CallStream, RawRecord, RawSignal, call_tokens};
use scry_schema::{CoreTable, EventId, NativeId, UncountedReason::ImplausibleTokens};
use scry_schema::{LlmCallId, TokenBuckets, UncountedReason::Damaged, UsageSource};
use serde::Deserialize;

pub(super) const STREAMS: &[CallStream] = &[
    CallStream {
        stream: UPDATES,
        version: 1,
        read: update,
    },
    CallStream {
        stream: OTEL,
        version: 1,
        read: request,
    },
];

#[derive(Deserialize)]
struct Line {
    timestamp: Option<i64>,
    params: Params,
}

#[derive(Deserialize)]
struct Params {
    #[serde(rename = "sessionId")]
    session: NativeId,
    #[serde(rename = "_meta", default)]
    meta: Meta,
    update: Update,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Meta {
    event_id: Option<NativeId>,
    agent_timestamp_ms: Option<i64>,
}

#[derive(Deserialize)]
#[serde(tag = "sessionUpdate", rename_all = "snake_case")]
enum Update {
    ToolCall {
        #[serde(rename = "toolCallId")]
        id: NativeId,
    },
    #[serde(other)]
    Other,
}

fn update(raw: &RawRecord) -> CallReading {
    let RawSignal::Log(log) = &raw.signal else {
        return Ok(Vec::new());
    };
    let Line {
        timestamp,
        params:
            Params {
                session: native,
                meta,
                update,
            },
    } = serde_json::from_str(&log.body).map_err(|_| Damaged)?;
    let at = match meta.agent_timestamp_ms {
        Some(ms) => DateTime::from_timestamp_millis(ms),
        None => DateTime::from_timestamp(timestamp.ok_or(Damaged)?, 0),
    }
    .filter(|at| at.timestamp_nanos_opt().is_some())
    .ok_or(Damaged)?;
    let session = session_id(&native);
    let line = |holds| CallLine { session, at, holds };
    let source = meta
        .event_id
        .as_ref()
        .and_then(|id| crate::updates::original_session(id, &native));
    let mut lines = Vec::new();
    if let Some(parent) = &source {
        lines.push(line(Held::Parent(session_id(parent))));
    } else if matches!(update, Update::Other) {
        lines.push(line(Held::Own));
    }
    if let Update::ToolCall { id } = update {
        let id = EventId::derive_in(
            CoreTable::ToolCall,
            OWNER,
            &[source.as_ref().unwrap_or(&native), &id],
        );
        lines.push(line(Held::Tool {
            id,
            is_copied: source.is_some(),
        }));
    }
    Ok(lines)
}

fn request(raw: &RawRecord) -> CallReading {
    let RawSignal::Log(log) = &raw.signal else {
        return Ok(Vec::new());
    };
    if log.event_name != otel::REQUEST
        || raw
            .resource
            .get("grok_code.schema.version")
            .is_some_and(|v| v != "v1")
    {
        return Ok(Vec::new());
    }
    let ids = otel::ids(log);
    let session = ids.session.ok_or(Damaged)?;
    let call = LlmCallId::derive(OWNER, &[&session, &ids.call.ok_or(Damaged)?]);
    let number = |name: &str| {
        log.attributes
            .get(name)
            .map(|s| s.parse::<u64>())
            .transpose()
            .map_err(|_| Damaged)
    };
    let read = number("cache_read_tokens")?;
    let write = number("cache_creation_tokens")?;
    let input = match (number("input_tokens")?, read, write) {
        (Some(total), Some(read), Some(write)) => Some(
            total
                .checked_sub(read)
                .and_then(|n| n.checked_sub(write))
                .ok_or(Damaged)?,
        ),
        _ => None,
    };
    let tokens = TokenBuckets {
        input_uncached: input,
        cache_read: read,
        cache_write_5m: None,
        cache_write_1h: None,
        output: number("output_tokens")?,
    };
    Ok(vec![CallLine {
        session: session_id(&session),
        // Grok emits the event at completion. A damaged duration still leaves that time.
        at: crate::start_time(log.timestamp, number("duration_ms").ok().flatten())
            .unwrap_or(log.timestamp),
        holds: Held::Model(ModelCallLine {
            position: None,
            id: CallKey::Request { call, message: 0 },
            model: log.attributes.get("model").and_then(|m| m.parse().ok()),
            tokens: call_tokens(tokens, write)?,
            reasoning: u32::try_from(number("reasoning_tokens")?.unwrap_or_default())
                .map_err(|_| ImplausibleTokens)?,
            parts: Box::default(),
            is_finished: true,
            origin: LineOrigin::Own,
            source: UsageSource::Recorded,
            speed: None,
            service_tier: None,
            region: None,
        }),
    }])
}
