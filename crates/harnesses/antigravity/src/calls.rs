//! Planner steps count even when their text or a tool's arguments cannot be read.
use crate::{Conversation, STREAM, step_id, tool_id};
use chrono::{DateTime, Utc};
use scry_count::{CallKey, CallLine, Held, LineOrigin, ModelCallLine};
use scry_pipeline::{CallReading, CallStream, RawRecord, RawSignal, call_tokens};
use scry_schema::{CoreTable, EventId, HarnessKind};
use scry_schema::{
    LlmCallId, ModelId, Owner, SessionId, TokenBuckets, UncountedReason::Damaged, UsageSource,
};
use serde::Deserialize;

pub(super) const STREAMS: &[CallStream] = &[CallStream {
    stream: STREAM,
    version: 1,
    read,
}];

#[derive(Deserialize)]
struct Line {
    #[serde(rename = "type")]
    kind: String,
    created_at: DateTime<Utc>,
    step_index: u64,
    model: Option<ModelId>,
    input_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    output_tokens: Option<u64>,
    #[serde(default)]
    tool_calls: Vec<serde::de::IgnoredAny>,
}

fn read(raw: &RawRecord) -> CallReading {
    let RawSignal::Log(log) = &raw.signal else {
        return Ok(Vec::new());
    };
    let native = Conversation::from_log(log).ok_or(Damaged)?.session;
    let owner = Owner::Harness(&HarnessKind::Antigravity);
    let session = SessionId::derive(owner, &[&native]);
    let step: Line = serde_json::from_str(&log.body).map_err(|_| Damaged)?;
    step.created_at.timestamp_nanos_opt().ok_or(Damaged)?;
    let line = |holds| CallLine {
        session,
        at: step.created_at,
        holds,
    };
    if step.kind != "PLANNER_RESPONSE" {
        return Ok(vec![line(Held::Own)]);
    }
    let call = LlmCallId::derive(owner, &[&native, &step_id(step.step_index)]);
    let tokens = TokenBuckets {
        input_uncached: step.input_tokens,
        cache_read: step.cache_read_tokens,
        cache_write_5m: None,
        cache_write_1h: None,
        output: step.output_tokens,
    };
    let mut lines = vec![line(Held::Model(ModelCallLine {
        position: None,
        id: CallKey::Request { call, message: 0 },
        model: step.model,
        tokens: call_tokens(tokens, None)?,
        reasoning: 0,
        parts: Box::default(),
        is_finished: true,
        origin: LineOrigin::Own,
        source: UsageSource::Recorded,
        speed: None,
        service_tier: None,
        region: None,
    }))];
    for (ordinal, _) in (0_u64..).zip(step.tool_calls) {
        let id = EventId::derive_in(
            CoreTable::ToolCall,
            owner,
            &[&native, &tool_id(step.step_index, ordinal)],
        );
        lines.push(line(Held::Tool {
            id,
            is_copied: false,
        }));
    }
    Ok(lines)
}
