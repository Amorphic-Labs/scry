//! Synthetic calls live in the transcript. The matching log only adds attribution.
use crate::{DEF, TRANSCRIPT};
use chrono::{DateTime, Utc};
use scry_count::{CallKey, CallLine, Held, LineOrigin, ModelCallLine};
use scry_pipeline::{CallReading, CallStream, RawRecord, RawSignal, call_tokens};
use scry_schema::{
    LlmCallId, ModelId, Owner, SessionId, TokenBuckets, UncountedReason::Damaged, UsageSource,
};
use scry_schema::{NativeId, Speed};
use serde::Deserialize;

pub(super) const STREAMS: &[CallStream] = &[CallStream {
    stream: TRANSCRIPT,
    version: 1,
    read,
}];

#[derive(Deserialize)]
struct Line {
    session_id: NativeId,
    ts: DateTime<Utc>,
    #[serde(flatten)]
    body: Body,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Body {
    Session {
        parent_session_id: Option<NativeId>,
    },
    Call {
        call_id: NativeId,
        model: Option<ModelId>,
        speed: Option<Speed>,
        #[serde(flatten)]
        tokens: TokenBuckets,
    },
    #[serde(other)]
    Other,
}

fn read(raw: &RawRecord) -> CallReading {
    let RawSignal::Log(log) = &raw.signal else {
        return Ok(Vec::new());
    };
    let line: Line = serde_json::from_str(&log.body).map_err(|_| Damaged)?;
    line.ts.timestamp_nanos_opt().ok_or(Damaged)?;
    let owner = Owner::Harness(&DEF.kind);
    let session = SessionId::derive(owner, &[&line.session_id]);
    let holds = match line.body {
        Body::Session {
            parent_session_id: Some(id),
        } => Held::Parent(SessionId::derive(owner, &[&id])),
        Body::Session {
            parent_session_id: None,
        }
        | Body::Other => Held::Own,
        Body::Call {
            call_id,
            model,
            speed,
            tokens,
        } => Held::Model(ModelCallLine {
            position: None,
            id: CallKey::Request {
                call: LlmCallId::derive(owner, &[&call_id]),
                message: 0,
            },
            model,
            tokens: call_tokens(tokens, None)?,
            reasoning: 0,
            parts: Box::default(),
            is_finished: true,
            origin: LineOrigin::Own,
            source: UsageSource::Recorded,
            speed,
            service_tier: None,
            region: None,
        }),
    };
    Ok(vec![CallLine {
        session,
        at: line.ts,
        holds,
    }])
}
