//! Evidence a reader can take from one record, without its text.

use chrono::{DateTime, Utc};
use scry_schema::{
    EventId, InferenceGeo, LlmCallId, ModelId, ServiceTier, SessionId, Speed, UsageSource,
};
use serde::{Deserialize, Serialize};

use crate::Tokens;

/// One contribution to a session's list.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CallLine {
    /// The session whose file or telemetry holds it.
    pub session: SessionId,
    /// Time on the line, or the preceding time when it has none.
    pub at: DateTime<Utc>,
    /// Evidence from this record.
    pub holds: Held,
}

/// The kinds of evidence used to count a session.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Held {
    /// A version of a reply, or usage known only from a total.
    Model(ModelCallLine),
    /// A tool invocation.
    Tool {
        /// The tool call's event id.
        id: EventId,
        /// True for an inherited invocation.
        is_copied: bool,
    },
    /// An unmarked prompt or other session line. A later directive can mark it as copied.
    Own,
    /// A fork directive. Earlier lines are copies.
    CopiesEnd,
    /// A fork, spawn or resume names this parent.
    Parent(SessionId),
    /// The tool invocation that started this subagent.
    LaunchedBy(EventId),
    /// Copied history has no usage readings to recover if its parent is missing.
    CopiedWithoutCounts,
    /// A response id already accounts for this thread-and-total id. A fork
    /// may copy just the total, leaving out the response record.
    CoveredTotal(LlmCallId),
}

/// The observations for one version. Only the winning version supplies usage.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ModelCallLine {
    /// Source file identity and byte offset. Positions order records only within one file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<(EventId, u64)>,
    /// Evidence for matching this call across sessions.
    pub id: CallKey,
    /// Served model, falling back to the requested one.
    pub model: Option<ModelId>,
    /// None when every bucket is missing.
    pub tokens: Option<Tokens>,
    /// Reasoning is part of output, never an additional charge.
    pub reasoning: u32,
    /// When present, these iterations replace the usage above for pricing and summing.
    pub parts: Box<[(Option<ModelId>, Tokens)]>,
    /// A final reply supersedes a partial reply.
    pub is_finished: bool,
    /// Where this holder got the line.
    pub origin: LineOrigin,
    /// Whether these counts describe a single call or a remainder.
    pub source: UsageSource,
    /// Served speed, else requested speed.
    pub speed: Option<Speed>,
    /// Provider's service tier.
    pub service_tier: Option<ServiceTier>,
    /// Inference region.
    pub region: Option<InferenceGeo>,
}

/// A request id disambiguates reused message ids. Without one the original line
/// or a link between the histories must also agree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum CallKey {
    /// A provider request or response.
    Request {
        /// The stored call id.
        call: LlmCallId,
        /// Hash of the message id, zero if absent.
        message: u32,
    },
    /// A running total names a response within a Codex thread. A later turn
    /// can repeat the same total under a different model.
    RunningTotal {
        /// The stored thread-and-total id.
        call: LlmCallId,
        /// The record's byte offset in the rollout.
        offset: u64,
    },
    /// A message without a request id.
    Message {
        /// The message's event id.
        message: EventId,
        /// Hash of the original line id.
        line: u32,
    },
}

impl CallKey {
    /// The lookup key for call facts.
    pub fn event(self) -> EventId {
        match self {
            Self::Request { call, .. } | Self::RunningTotal { call, .. } => call.into(),
            Self::Message { message, .. } => message,
        }
    }
}

/// How the reader recognized a copy or a telemetry fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum LineOrigin {
    /// No copy mark.
    Own,
    /// A line from another file.
    Copied {
        /// The named source, if any.
        from: Option<SessionId>,
        /// The copy has lost its original timestamp.
        has_new_time: bool,
    },
    /// A request facet, suppressed by a file record with its id in any session.
    Telemetry,
    /// A Claude Code facet with no id, suppressed by any file call in this session.
    SessionTelemetry,
    /// A Codex facet, suppressed by a file call of this model in this session.
    ModelTelemetry,
}
