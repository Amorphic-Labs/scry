//! `core_llm_call`, token buckets, the call's OTel facet `core_llm_call_otel`, and the
//! single-harness call tables: Claude Code's end fact, iterations, request attempts, the request
//! replay records' content and the facts of its parts, model fallbacks, Codex's spans and
//! Antigravity's planner measurements.

use std::num::NonZeroU32;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{CoreRow, RowHeader, StepHeader};
use crate::class::Column;
use crate::name::check_non_empty;
use crate::{
    AgentType, ClaudeCodeApiRequestId, CoreTable, EventId, HarnessKind, LlmCallId, ModelId,
    NativeId, Owner, SessionId, Sha256Hash, SpanId, TraceId, TurnId,
};

string_enum! {
    /// A call's speed, served or requested. Fast mode is not a service tier.
    pub enum Speed {
        /// The standard speed (Codex `default`, `flex` or no tier).
        Standard => "standard",
        /// Claude Code fast mode, Codex `priority`.
        Fast => "fast",
        /// Codex `ultrafast`.
        Ultrafast => "ultrafast",
    }
}

string_newtype! {
    /// A provider's service tier, as the provider spells it (`standard`, `priority`).
    pub struct ServiceTier, checked by check_non_empty;
}

string_newtype! {
    /// Where a provider ran the inference, as it reports it (Claude `inference_geo`).
    pub struct InferenceGeo, checked by check_non_empty;
}

string_newtype! {
    /// How hard a request asked the model to reason, as the harness spells it (Claude Code and
    /// Codex `low`, `medium`, `high`, `xhigh`).
    pub struct ReasoningEffort, checked by check_non_empty;
}

string_enum! {
    /// Where the tokens of a stored call line come from, its `source`. A `core_llm_call` row whose
    /// tokens aren't one recorded response's states it as its [`USAGE_SOURCE_ATTRIBUTE`] attribute.
    pub enum UsageSource {
        /// The harness recorded the response and its usage. Its row carries no attribute.
        Recorded => "recorded",
        /// The rise of a running total between two readings, of one model and day, that no recorded
        /// response explains.
        WorkedOut => "worked_out",
        /// What a running total holds that no response explains and no two readings place: its model
        /// and day are unknown, and the row's time is when the total showed it.
        Unexplained => "unexplained",
        /// What Claude Code's running total of a session ([`CLAUDE_CODE_SESSION_TOKENS_METRIC`])
        /// holds past the calls its transcripts list, such as a compaction's: the model is known,
        /// and the turn isn't. No `core_llm_call` row has it, since the calls it stands for are
        /// known only as a sum.
        Unlisted => "unlisted",
    }
}

impl UsageSource {
    /// Whether a line from this source is one call's. A running total's remainder is the sum of any
    /// number of calls, so no count of calls holds it, and its prompt tokens say nothing of how much
    /// context one call used.
    pub const fn is_call(self) -> bool {
        match self {
            Self::Recorded | Self::WorkedOut => true,
            Self::Unexplained | Self::Unlisted => false,
        }
    }
}

/// The attribute of a `core_llm_call` row that isn't one recorded response: its [`UsageSource`].
pub const USAGE_SOURCE_ATTRIBUTE: &str = "scry.usage_source";

/// The `core_session_metric` metric of Claude Code's running total of a session's tokens.
///
/// Its transcript's `cost-state` lines write it, subagents and unlisted calls included: one
/// cumulative sum per `model` and `type`, a [`SessionTokenType`].
pub const CLAUDE_CODE_SESSION_TOKENS_METRIC: &str = "cost-state.modelUsage";

/// The attribute of a [`CLAUDE_CODE_SESSION_TOKENS_METRIC`] point that holds its line's byte offset in
/// the session's file: the line states no time, so its place says which calls it counts.
pub const CLAUDE_CODE_SOURCE_OFFSET_ATTRIBUTE: &str = "claude-code.source_offset";

string_enum! {
    /// The `type` of a [`CLAUDE_CODE_SESSION_TOKENS_METRIC`] point: which tokens it counts.
    pub enum SessionTokenType {
        /// Input tokens neither read from nor written to a cache.
        Input => "input",
        /// Input tokens read from a cache.
        CacheRead => "cache_read",
        /// Input tokens written to a cache, for five minutes or an hour.
        CacheWrite => "cache_write",
        /// The input tokens of `cache_write` written to a cache that lives one hour. Claude Code
        /// counts them only since a later release than the total, so they can be fewer than they were.
        CacheWriteOneHour => "cache_write_1h",
        /// Output tokens.
        Output => "output",
    }
}

/// The five exclusive token buckets of a call. Null means unknown on that harness version:
/// `sum` skips it and coverage counts it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenBuckets {
    /// Input tokens neither read from nor written to a cache.
    pub input_uncached: Option<u64>,
    /// Input tokens read from a cache.
    pub cache_read: Option<u64>,
    /// Input tokens written to a cache that lives five minutes.
    pub cache_write_5m: Option<u64>,
    /// Input tokens written to a cache that lives one hour.
    pub cache_write_1h: Option<u64>,
    /// Output tokens.
    pub output: Option<u64>,
}

/// A `core_llm_call` row: one logical model request, the row that counts tokens.
///
/// The one exception is a facet with no call of its own (a Claude Code side request, a Codex
/// call no rollout call of its session and model covers), whose check buckets count as its
/// call's tokens through `scry_query::calls_sql`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmCallRow {
    /// The row header.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The step header.
    #[serde(flatten)]
    pub step: StepHeader,
    /// The request id the call is keyed on (Claude Code `requestId`, Codex `response_id`). A Claude
    /// Code compaction whose response had no request id is keyed on its event instead, and holds the
    /// event's `event.timestamp` here, which isn't unique.
    pub request_id: NativeId,
    /// The call's own attempt: the `core_claude_code_api_request` row its `requestRef` names,
    /// which holds the request's digest and requested speed.
    pub claude_code_api_request_id: Option<ClaudeCodeApiRequestId>,
    /// Claude Code's `agentId`: null in a session's main transcript, set in a subagent's.
    pub claude_code_agent_id: Option<NativeId>,
    /// The subagent type that made the call, from Claude Code's `attributionAgent`, as written;
    /// null in a session's main transcript.
    pub claude_code_agent_name: Option<AgentType>,
    /// The record's byte offset in its file (`scry.offset`), which orders a chain.
    pub source_offset: Option<u64>,
    /// The model the harness asked for.
    pub requested_model: Option<ModelId>,
    /// The model the provider reports it served.
    pub served_model: Option<ModelId>,
    /// The reasoning effort the request asked for (Claude Code `effort`, Codex
    /// `turn_context.effort`).
    pub reasoning_effort: Option<ReasoningEffort>,
    /// The token buckets.
    #[serde(flatten)]
    pub tokens: TokenBuckets,
    /// The reasoning tokens, a part of `output` that is never added to the buckets; null when
    /// the harness doesn't count them apart.
    pub output_reasoning: Option<u64>,
    /// The provider's service tier.
    pub service_tier: Option<ServiceTier>,
    /// Where Anthropic ran the inference (Claude Code `inference_geo`).
    pub claude_code_inference_geo: Option<InferenceGeo>,
    /// The speed the server reports it ran.
    pub speed: Option<Speed>,
    /// The speed requested, from Codex's thread tier or a Claude Code compaction's OTel request.
    /// A Claude Code transcript call keeps it on its attempt row.
    pub requested_speed: Option<Speed>,
}

pub(super) const COLUMNS: &[Column] = &[
    Column::meta("request_id"),
    Column::meta("claude_code_api_request_id"),
    Column::meta("claude_code_agent_id"),
    Column::meta("claude_code_agent_name"),
    Column::meta("source_offset"),
    Column::meta("requested_model"),
    Column::meta("served_model"),
    Column::meta("reasoning_effort"),
    Column::meta("input_uncached"),
    Column::meta("cache_read"),
    Column::meta("cache_write_5m"),
    Column::meta("cache_write_1h"),
    Column::meta("output"),
    Column::meta("output_reasoning"),
    Column::meta("service_tier"),
    Column::meta("claude_code_inference_geo"),
    Column::meta("speed"),
    Column::meta("requested_speed"),
];

/// Antigravity's local generation measurements. This facet never creates a call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AntigravityGenerationRow {
    /// The measurement revision's identity and provenance.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The conversation containing the planner step.
    pub session_id: SessionId,
    /// The transcript call the planner step identifies.
    pub llm_call_id: LlmCallId,
    /// When the planner step was created, at the database's full precision.
    pub start_time: DateTime<Utc>,
    /// When the planner finished generating its response.
    pub end_time: DateTime<Utc>,
    /// The generator's time to first token in milliseconds, if reported.
    pub ttft_ms: Option<u64>,
    /// Thinking tokens included in the planner's output, never an extra billable bucket.
    pub output_reasoning: Option<u64>,
    /// The response model identifier, distinct from the selected model and effort.
    pub response_model: Option<ModelId>,
}

impl AntigravityGenerationRow {
    /// The planner's duration in whole milliseconds if the nanosecond difference fits storage.
    pub fn duration_ms(start: DateTime<Utc>, end: DateTime<Utc>) -> Option<u64> {
        let nanos = (end - start).num_nanoseconds()?;
        Some(u64::try_from(nanos).ok()? / 1_000_000)
    }

    /// A measured first token must fall within the planner's interval.
    pub fn has_valid_timing(&self) -> bool {
        Self::duration_ms(self.start_time, self.end_time)
            .is_some_and(|elapsed| self.ttft_ms.is_none_or(|ms| ms <= elapsed))
    }
}

pub(super) const ANTIGRAVITY_GENERATION_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("llm_call_id"),
    Column::meta("start_time"),
    Column::meta("end_time"),
    Column::meta("ttft_ms"),
    Column::meta("output_reasoning"),
    Column::meta("response_model"),
];

/// Token buckets a facet carries so a join can check that it matches its call.
///
/// The call row owns the tokens, except for a facet with no call of its own, which counts as its
/// call through `scry_query::calls_sql`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TokenCheck {
    /// See [`TokenBuckets::input_uncached`].
    #[serde(rename = "check_input_uncached")]
    pub input_uncached: Option<u64>,
    /// See [`TokenBuckets::cache_read`].
    #[serde(rename = "check_cache_read")]
    pub cache_read: Option<u64>,
    /// See [`TokenBuckets::cache_write_5m`].
    #[serde(rename = "check_cache_write_5m")]
    pub cache_write_5m: Option<u64>,
    /// See [`TokenBuckets::cache_write_1h`].
    #[serde(rename = "check_cache_write_1h")]
    pub cache_write_1h: Option<u64>,
    /// See [`TokenBuckets::output`].
    #[serde(rename = "check_output")]
    pub output: Option<u64>,
}

/// What Claude Code attributes a call to on its OTel `api_request`, each name as written, a
/// redacted one included; each null when the call came from none, and all null for another
/// harness.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeCodeAttribution {
    /// The active skill (`skill.name`): `custom` or `third-party` when Claude Code redacted it.
    #[serde(rename = "claude_code_skill_name")]
    pub skill: Option<Box<str>>,
    /// The MCP server whose tool's turn was active (`mcp_server.name`): `custom` when Claude
    /// Code redacted it.
    #[serde(rename = "claude_code_mcp_server_name")]
    pub mcp_server: Option<Box<str>>,
    /// That MCP server's tool (`mcp_tool.name`).
    #[serde(rename = "claude_code_mcp_tool_name")]
    pub mcp_tool: Option<Box<str>>,
    /// The subagent that made the call (`agent.name`).
    #[serde(rename = "claude_code_agent_name")]
    pub agent: Option<AgentType>,
    /// The plugin of the active skill (`plugin.name`): `third-party` when Claude Code redacted
    /// it.
    #[serde(rename = "claude_code_plugin_name")]
    pub plugin: Option<Box<str>>,
}

/// The status of a Claude Code reply that ended early, on its call's OTel facet: `error` or
/// `cancelled`. A complete reply's facet has none.
pub const CLAUDE_CODE_REQUEST_STATUS_ATTRIBUTE: &str = "claude-code.request_status";

/// The mark of a Claude Code OTel facet whose call has a transcript line that can't share its key:
/// the response, a cloud provider's or a gateway's, had no request id for either to name.
pub const CLAUDE_CODE_UNKEYED_CALL_ATTRIBUTE: &str = "claude-code.unkeyed_call";

/// A `core_llm_call_otel` row: what OTel knows about a call that its owner doesn't.
///
/// Keyed on the call's `event_id` (Claude Code `api_request`), or on its own native ids where the
/// record can't name the call (Codex `response.completed`, attached by the linking stage; a Claude
/// Code `api_request` whose response had no request id, which only a compaction's call row
/// shares). A facet with no call of its own counts as its call (`scry-query`'s `calls_sql`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmCallOtelRow {
    /// The row header.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session, which places the row in a link unit.
    pub session_id: SessionId,
    /// The turn, when the record names it.
    pub turn_id: Option<TurnId>,
    /// The request's duration.
    pub duration_ms: Option<u64>,
    /// Time to the first token.
    pub ttft_ms: Option<u64>,
    /// The final HTTP status.
    pub http_status: Option<u16>,
    /// The model the request asked for (Claude Code `api_request` and Codex `response.completed`
    /// `model`).
    pub requested_model: Option<ModelId>,
    /// The reasoning effort the request sent (Claude Code `effort`, Codex
    /// `model_reasoning_effort`).
    pub reasoning_effort: Option<ReasoningEffort>,
    /// The reasoning tokens, a part of the check's output (Codex `reasoning_token_count`).
    pub output_reasoning: Option<u64>,
    /// The harness's reported cost in nano-dollars (Claude Code `cost_usd`).
    pub cost_reported_nano_usd: Option<u64>,
    /// The tier requested for the response (Codex `response.completed`).
    pub service_tier: Option<ServiceTier>,
    /// The speed that tier means.
    pub requested_speed: Option<Speed>,
    /// The account the call ran on, as its OTel record names it (Claude Code `user.account_uuid`,
    /// Codex `user.account_id`); null when the record names none, which means unknown.
    pub account: Option<Box<str>>,
    /// The email of that account, as the record names it (`user.email`); null when it names none.
    pub user_email: Option<Box<str>>,
    /// The organization of the claude.ai login the call ran under (Claude Code `organization.id`);
    /// null when the record names none, as under an API key or a cloud provider with no claude.ai
    /// login.
    pub claude_code_organization_id: Option<Box<str>>,
    /// The user id Claude Code sent with the record (`user.id`): a random id per install, or a
    /// gateway login's subject; null when the record names none.
    pub claude_code_user_id: Option<Box<str>>,
    /// The person the record's sender named, from its `scry.person` resource attribute; null
    /// when unset.
    pub person: Option<Box<str>>,
    /// What Claude Code attributes the call to.
    #[serde(flatten)]
    pub claude_code_attribution: ClaudeCodeAttribution,
    /// The request's buckets, for a join's check, which count as its call's when it has no call
    /// of its own.
    #[serde(flatten)]
    pub check: TokenCheck,
}

pub(super) const OTEL_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("turn_id"),
    Column::meta("duration_ms"),
    Column::meta("ttft_ms"),
    Column::meta("http_status"),
    Column::meta("requested_model"),
    Column::meta("reasoning_effort"),
    Column::meta("output_reasoning"),
    Column::meta("cost_reported_nano_usd"),
    Column::meta("service_tier"),
    Column::meta("requested_speed"),
    Column::identity("account"),
    Column::identity("user_email"),
    Column::identity("claude_code_organization_id"),
    Column::identity("claude_code_user_id"),
    Column::identity("person"),
    Column::meta("claude_code_skill_name"),
    Column::meta("claude_code_mcp_server_name"),
    Column::meta("claude_code_mcp_tool_name"),
    Column::meta("claude_code_agent_name"),
    Column::meta("claude_code_plugin_name"),
    Column::meta("check_input_uncached"),
    Column::meta("check_cache_read"),
    Column::meta("check_cache_write_5m"),
    Column::meta("check_cache_write_1h"),
    Column::meta("check_output"),
];

/// A `core_claude_code_llm_call_end` row: the stop line's end fact, under the call's `event_id`.
/// It may repeat the call row's output and its reasoning part; queries take the row's, else
/// these.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeCodeLlmCallEndRow {
    /// The row header; `event_id` is the call's.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session, which places the row in a link unit.
    pub session_id: SessionId,
    /// The turn, when the record names it.
    pub turn_id: Option<TurnId>,
    /// The line's `stop_reason`, as Claude Code spells it (`end_turn`, `tool_use`).
    pub stop_reason: Box<str>,
    /// The output tokens the stop line reports.
    pub output: Option<u64>,
    /// The part of `output` the model spent thinking, which a call's earlier lines don't hold yet;
    /// null when the reply was cut.
    pub output_reasoning: Option<u64>,
}

pub(super) const CLAUDE_CODE_END_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("turn_id"),
    Column::meta("stop_reason"),
    Column::meta("output"),
    Column::meta("output_reasoning"),
];

/// A `core_claude_code_llm_call_iteration` row: one entry of a call's `usage.iterations`.
///
/// A child row with its own `event_id` from (call, index). When a call has iterations, they, not
/// the call's buckets, are what tokens and cost count.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeCodeLlmCallIterationRow {
    /// The row header.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session, which places the row in a link unit.
    pub session_id: SessionId,
    /// The turn, when the record names it.
    pub turn_id: Option<TurnId>,
    /// The call the iteration belongs to.
    pub parent_event_id: LlmCallId,
    /// The iteration's position in `usage.iterations`, from 0.
    pub iteration: u32,
    /// The model that ran the iteration, which prices it.
    pub model: Option<ModelId>,
    /// The iteration's token buckets.
    #[serde(flatten)]
    pub tokens: TokenBuckets,
}

pub(super) const CLAUDE_CODE_ITERATION_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("turn_id"),
    Column::meta("parent_event_id"),
    Column::meta("iteration"),
    Column::meta("model"),
    Column::meta("input_uncached"),
    Column::meta("cache_read"),
    Column::meta("cache_write_5m"),
    Column::meta("cache_write_1h"),
    Column::meta("output"),
];

/// A `core_claude_code_api_request` row: one HTTP attempt, from its transcript `api-request` line.
///
/// Keyed on the line's `id`, which Claude Code writes before the attempt goes out.
/// The attempt a call's `requestRef` names is the call's own; the linking stage links every
/// other one to its call with an `attempt_of` edge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeCodeApiRequestRow {
    /// The row header.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session, which places the row in a link unit.
    pub session_id: SessionId,
    /// The line's `agentId`: null in a session's main transcript, set in a subagent's.
    pub agent_id: Option<NativeId>,
    /// The line's byte offset in its file (`scry.offset`), which orders a chain.
    pub source_offset: u64,
    /// The line's `requestDigest`, the same on every attempt of one request.
    pub request_digest: Option<NativeId>,
    /// The speed the attempt asked for, from `params.speed`; `standard` when the line lacks the
    /// key, and `None` only when the key holds a speed scry doesn't know.
    pub requested_speed: Option<Speed>,
    /// The line's `querySource` (`repl_main_thread`).
    pub query_source: Option<Box<str>>,
    /// The attempt whose leading messages lead this one's, and how many (`base` and `keep`);
    /// `None` when `keep` is 0. Stored as the `base` and `keep` columns.
    #[serde(flatten, with = "request_base_columns")]
    pub base: Option<RequestBase>,
    /// The hashes of the messages after the base's first `keep`, in order (`tail`): each names a
    /// blob or a run of transcript lines in the attempt's own file.
    pub tail: Box<[Sha256Hash]>,
    /// The hash of the request's system prompt and tools (`shapeHash`), which names a shape.
    pub shape_hash: Option<Sha256Hash>,
    /// The body fields Claude Code left out of `params` because `CLAUDE_CODE_EXTRA_BODY` sets
    /// them to the same value (`withheld`); empty when it left none out.
    pub withheld: Box<[Box<str>]>,
}

/// The attempt a request keeps its leading messages from (`base`): the last request Claude Code
/// recorded for the same session and agent, and how many of its messages it keeps (`keep`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestBase {
    /// The attempt.
    pub attempt: ClaudeCodeApiRequestId,
    /// How many of its messages lead the request's.
    pub keep: NonZeroU32,
}

/// A `base` with `keep` 0, or a `keep` above 0 with no `base`: a pair Claude Code never writes.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("a request base needs a keep above 0, and a keep above 0 needs a base (keep {keep})")]
pub struct InvalidRequestBaseError {
    keep: u32,
}

impl RequestBase {
    /// The base the `base` and `keep` columns name: `None` for no base and `keep` 0.
    pub fn from_columns(
        base: Option<ClaudeCodeApiRequestId>,
        keep: u32,
    ) -> Result<Option<Self>, InvalidRequestBaseError> {
        match (base, NonZeroU32::new(keep)) {
            (Some(attempt), Some(keep)) => Ok(Some(Self { attempt, keep })),
            (None, None) => Ok(None),
            _ => Err(InvalidRequestBaseError { keep }),
        }
    }

    /// The `base` and `keep` columns of `base`.
    pub fn columns(base: Option<Self>) -> (Option<ClaudeCodeApiRequestId>, u32) {
        base.map_or((None, 0), |base| (Some(base.attempt), base.keep.get()))
    }
}

/// [`ClaudeCodeApiRequestRow::base`] as its `base` and `keep` columns.
mod request_base_columns {
    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::RequestBase;
    use crate::ClaudeCodeApiRequestId;

    #[derive(Serialize, Deserialize)]
    struct Columns {
        base: Option<ClaudeCodeApiRequestId>,
        keep: u32,
    }

    #[expect(
        clippy::ref_option,
        reason = "serde's `with` passes the field by reference"
    )]
    pub(super) fn serialize<S: Serializer>(
        base: &Option<RequestBase>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let (base, keep) = RequestBase::columns(*base);
        Columns { base, keep }.serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<RequestBase>, D::Error> {
        let Columns { base, keep } = Columns::deserialize(deserializer)?;
        RequestBase::from_columns(base, keep).map_err(D::Error::custom)
    }
}

pub(super) const CLAUDE_CODE_API_REQUEST_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("agent_id"),
    Column::meta("source_offset"),
    Column::meta("request_digest"),
    Column::meta("requested_speed"),
    Column::meta("query_source"),
    Column::meta("base"),
    Column::meta("keep"),
    Column::meta("tail"),
    Column::meta("shape_hash"),
    Column::meta("withheld"),
];

/// A `core_content_claude_code_requests` row: the settings of one request attempt, from its
/// `api-request` line, written only when the line holds `params` or `cacheControl`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentClaudeCodeRequestRow {
    /// The row header; `event_id` is the attempt's.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session, so its requests read without a join.
    pub session_id: SessionId,
    /// The line's `params`, every body field but `system`, `tools` and `messages`, as JSON text
    /// as recorded; empty when the line has none.
    pub params: Box<str>,
    /// The line's `cacheControl`, each `cache_control` value with the JSON path of the object
    /// that held it, as JSON text as recorded; empty when the line has none.
    pub cache_control: Box<str>,
    /// The secret values masked out of the content columns, by the index their
    /// `[secret:<rule>:<index>]` placeholders name; empty when nothing was masked.
    pub secrets: Box<[Box<str>]>,
}

pub(super) const CONTENT_CLAUDE_CODE_REQUEST_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::content("params"),
    Column::content("cache_control"),
    Column::secret("secrets"),
];

string_enum! {
    /// What part of a Claude Code request a request replay record holds.
    pub enum ClaudeCodeRequestPartKind {
        /// An `api-request-blob` line's `message`: one message a request's tail names.
        Blob => "blob",
        /// An `api-request-shape` line's `shape`: a request's system prompt and tools.
        Shape => "shape",
    }
}

/// A `core_claude_code_request_part` row: a request part's session, kind and hash.
///
/// [`Self::rows`] writes it beside its content row, under the same `event_id`, so a reader without
/// the content permission can tell which parts a session holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeCodeRequestPartRow {
    /// The row header, which [`Self::rows`] gives its content row too.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session whose file holds the line: the subagent's for a subagent's line.
    pub session_id: SessionId,
    /// Whether the line is a blob or a shape.
    pub kind: ClaudeCodeRequestPartKind,
    /// The blob's `hash` or the shape's `shapeHash`.
    pub hash: Sha256Hash,
}

impl ClaudeCodeRequestPartRow {
    /// The `event_id` of the `kind` part of hash `hash` in the transcript file of the Claude Code
    /// session whose own id is `session`: the subagent's id for a subagent's file. It is stable
    /// per file, kind and hash, so the copies Claude Code writes after a compaction share it and
    /// collapse in a read that picks one row per id.
    pub fn derive_id(
        session: &NativeId,
        kind: ClaudeCodeRequestPartKind,
        hash: Sha256Hash,
    ) -> EventId {
        let kind: NativeId = kind.as_str().parse().expect("a part kind is a native id");
        let hash: NativeId = hash.to_string().parse().expect("hex is a native id");
        // Every stored part's id hashes the content table's tag, so another tag would change
        // them all.
        EventId::derive_in(
            CoreTable::ContentClaudeCodeRequestParts,
            Owner::Harness(&HarnessKind::ClaudeCode),
            &[session, &kind, &hash],
        )
    }

    /// This row, then the part's content row holding `body`, under its header and session: a
    /// part's writer writes both through this, so no part lacks its facts.
    pub fn rows(self, body: Box<str>) -> [CoreRow; 2] {
        let content = ContentClaudeCodeRequestPartRow {
            header: self.header.clone(),
            session_id: self.session_id,
            body,
            secrets: Box::default(),
        };
        [
            CoreRow::ClaudeCodeRequestPart(Box::new(self)),
            CoreRow::ContentClaudeCodeRequestParts(Box::new(content)),
        ]
    }
}

pub(super) const CLAUDE_CODE_REQUEST_PART_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("kind"),
    Column::meta("hash"),
];

/// A `core_content_claude_code_request_parts` row: one `api-request-blob` or `api-request-shape`
/// line's content, under its [`ClaudeCodeRequestPartRow`]'s `event_id`, which holds its kind and
/// hash.
///
/// Claude Code writes a part again after a compaction, which clears its index; each copy is the
/// same part, under the same `event_id`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentClaudeCodeRequestPartRow {
    /// The row header.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session whose file holds the line: the subagent's for a subagent's line.
    pub session_id: SessionId,
    /// The blob's `message` or the shape's `shape`, as JSON text as recorded.
    pub body: Box<str>,
    /// The secret values masked out of the content columns, by the index their
    /// `[secret:<rule>:<index>]` placeholders name; empty when nothing was masked.
    pub secrets: Box<[Box<str>]>,
}

pub(super) const CONTENT_CLAUDE_CODE_REQUEST_PART_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::content("body"),
    Column::secret("secrets"),
];

string_enum! {
    /// Which calls after a Claude Code model fallback line it covers.
    pub enum ModelFallbackScope {
        /// The rest of the line's turn in its chain: an availability fallback (`model_fallback`),
        /// or a refusal fallback for one response (`scope: "local"`).
        Turn => "turn",
        /// The rest of the line's session, later subagent chains included: a refusal fallback
        /// with `scope: "session"`, or with no `scope` or one scry doesn't know.
        Session => "session",
    }
}

/// A `core_claude_code_model_fallback` row: one transcript `model_fallback` or
/// `model_refusal_fallback` line, keyed on its `uuid`.
///
/// Claude Code rewrites the retried call's `requestedModel` to the fallback model, so the call
/// row alone can't show the fallback; the calls a row covers are those `scry-query`'s
/// `served_by_another_model_sql` counts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeCodeModelFallbackRow {
    /// The row header.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The line's chain: its session, or a subagent's own session.
    pub session_id: SessionId,
    /// The turn the line falls in.
    pub turn_id: Option<TurnId>,
    /// Which later calls it covers.
    pub scope: ModelFallbackScope,
    /// The model asked for, `originalModel`.
    pub original_model: Option<ModelId>,
    /// The model that served instead, `fallbackModel`.
    pub fallback_model: ModelId,
}

pub(super) const CLAUDE_CODE_MODEL_FALLBACK_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("turn_id"),
    Column::meta("scope"),
    Column::meta("original_model"),
    Column::meta("fallback_model"),
];

string_enum! {
    /// Which of the four spans of a Codex sampling try a span row is.
    pub enum CodexSpanKind {
        /// `try_run_sampling_request`: one per turn-level try, carrying `turn_id`.
        TryRunSamplingRequest => "try_run_sampling_request",
        /// `codex.sampling`: the call's duration.
        Sampling => "codex.sampling",
        /// `receiving_stream`.
        ReceivingStream => "receiving_stream",
        /// The `handle_responses` span that carries `gen_ai.usage.*`.
        HandleResponsesUsage => "handle_responses_usage",
    }
}

/// A `core_codex_llm_call_span` row: one stored span of a Codex sampling try, keyed on its
/// own `span_id`; the linking stage assembles a try and attaches it to its call.
///
/// Only `codex.sampling` names the session, so a turn's rows are read by its traces.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexLlmCallSpanRow {
    /// The row header; `event_id` is derived from the span id.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session, which only `codex.sampling` carries; it alone places its row in a link unit.
    pub session_id: Option<SessionId>,
    /// The turn, which `codex.sampling` and `try_run_sampling_request` carry.
    pub turn_id: Option<TurnId>,
    /// Which span of the try this is.
    pub kind: CodexSpanKind,
    /// The span's trace.
    pub trace_id: TraceId,
    /// The span.
    pub span_id: SpanId,
    /// Its parent span, which assembles the try.
    pub parent_span_id: Option<SpanId>,
    /// When the span started.
    pub start_time: DateTime<Utc>,
    /// When it ended.
    pub end_time: DateTime<Utc>,
    /// The usage span's buckets, for the token check; null on the other three.
    #[serde(flatten)]
    pub check: TokenCheck,
}

pub(super) const CODEX_SPAN_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("turn_id"),
    Column::meta("kind"),
    Column::meta("trace_id"),
    Column::meta("span_id"),
    Column::meta("parent_span_id"),
    Column::meta("start_time"),
    Column::meta("end_time"),
    Column::meta("check_input_uncached"),
    Column::meta("check_cache_read"),
    Column::meta("check_cache_write_5m"),
    Column::meta("check_cache_write_1h"),
    Column::meta("check_output"),
];

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::CoreTable;
    use crate::entity::fixtures::{assert_round_trip, header, id, step, time};
    use crate::test_util::sha256_hash as hash;

    pub(crate) fn generation_row() -> AntigravityGenerationRow {
        AntigravityGenerationRow {
            header: header(CoreTable::AntigravityGeneration, "measurement-1"),
            session_id: id("s-1"),
            llm_call_id: id("req-1"),
            start_time: time(1),
            end_time: time(2),
            ttft_ms: Some(100),
            output_reasoning: Some(3),
            response_model: Some("gemini-test".parse().expect("valid model")),
        }
    }

    pub(crate) fn llm_call_row() -> LlmCallRow {
        LlmCallRow {
            header: header(CoreTable::LlmCall, "req-1"),
            step: step(),
            request_id: "req-1".parse().expect("valid id"),
            claude_code_api_request_id: Some(id("apireq-1")),
            claude_code_agent_id: None,
            claude_code_agent_name: Some("Explore".parse().expect("a valid agent type")),
            source_offset: Some(4096),
            requested_model: Some("model-a".parse().expect("valid model")),
            served_model: Some("model-a".parse().expect("valid model")),
            reasoning_effort: Some("high".parse().expect("valid effort")),
            tokens: TokenBuckets {
                input_uncached: Some(12),
                cache_read: Some(3400),
                cache_write_5m: Some(0),
                cache_write_1h: None,
                output: Some(250),
            },
            output_reasoning: Some(64),
            service_tier: Some("standard".parse().expect("valid tier")),
            claude_code_inference_geo: None,
            speed: Some(Speed::Standard),
            requested_speed: Some(Speed::Fast),
        }
    }

    #[test]
    fn llm_call_round_trip() {
        assert_round_trip(CoreTable::LlmCall, &llm_call_row());
    }

    pub(crate) fn llm_call_otel_row() -> LlmCallOtelRow {
        LlmCallOtelRow {
            header: header(CoreTable::LlmCall, "req-1"),
            session_id: id("s-1"),
            turn_id: Some(id("t-1")),
            duration_ms: Some(1830),
            ttft_ms: Some(410),
            http_status: Some(200),
            requested_model: Some("model-a".parse().expect("valid model")),
            reasoning_effort: Some("low".parse().expect("valid effort")),
            output_reasoning: Some(32),
            cost_reported_nano_usd: Some(1_234_500),
            service_tier: None,
            requested_speed: None,
            account: Some("account-1".into()),
            user_email: Some("person@example.com".into()),
            claude_code_organization_id: Some("organization-1".into()),
            claude_code_user_id: Some("install-1".into()),
            person: Some("person-1".into()),
            claude_code_attribution: ClaudeCodeAttribution {
                skill: Some("review".into()),
                mcp_server: Some("linear".into()),
                mcp_tool: Some("get_issue".into()),
                agent: Some("Explore".parse().expect("a valid agent type")),
                plugin: Some("third-party".into()),
            },
            check: TokenCheck::default(),
        }
    }

    #[test]
    fn llm_call_otel_round_trip() {
        assert_round_trip(CoreTable::LlmCallOtel, &llm_call_otel_row());
    }

    pub(crate) fn claude_code_llm_call_end_row() -> ClaudeCodeLlmCallEndRow {
        ClaudeCodeLlmCallEndRow {
            header: header(CoreTable::LlmCall, "req-1"),
            session_id: id("s-1"),
            turn_id: Some(id("t-1")),
            stop_reason: "end_turn".into(),
            output: Some(250),
            output_reasoning: Some(120),
        }
    }

    #[test]
    fn claude_code_llm_call_end_round_trip() {
        assert_round_trip(
            CoreTable::ClaudeCodeLlmCallEnd,
            &claude_code_llm_call_end_row(),
        );
    }

    pub(crate) fn claude_code_llm_call_iteration_row() -> ClaudeCodeLlmCallIterationRow {
        ClaudeCodeLlmCallIterationRow {
            header: header(CoreTable::ClaudeCodeLlmCallIteration, "req-1.0"),
            session_id: id("s-1"),
            turn_id: None,
            parent_event_id: id("req-1"),
            iteration: 0,
            model: Some("model-a".parse().expect("valid model")),
            tokens: TokenBuckets {
                input_uncached: Some(5),
                output: Some(9),
                ..TokenBuckets::default()
            },
        }
    }

    #[test]
    fn claude_code_llm_call_iteration_round_trip() {
        assert_round_trip(
            CoreTable::ClaudeCodeLlmCallIteration,
            &claude_code_llm_call_iteration_row(),
        );
    }

    pub(crate) fn claude_code_model_fallback_row() -> ClaudeCodeModelFallbackRow {
        ClaudeCodeModelFallbackRow {
            header: header(CoreTable::ClaudeCodeModelFallback, "line-1"),
            session_id: id("s-1"),
            turn_id: Some(id("t-1")),
            scope: ModelFallbackScope::Session,
            original_model: Some("claude-opus-5-5".parse().expect("a model")),
            fallback_model: "claude-opus-5".parse().expect("a model"),
        }
    }

    #[test]
    fn claude_code_model_fallback_round_trip() {
        assert_round_trip(
            CoreTable::ClaudeCodeModelFallback,
            &claude_code_model_fallback_row(),
        );
    }

    pub(crate) fn claude_code_api_request_row() -> ClaudeCodeApiRequestRow {
        ClaudeCodeApiRequestRow {
            header: header(CoreTable::ClaudeCodeApiRequest, "apireq-1"),
            session_id: id("s-1"),
            agent_id: None,
            source_offset: 4096,
            request_digest: Some("digest-1".parse().expect("valid id")),
            requested_speed: Some(Speed::Fast),
            query_source: Some("repl_main_thread".into()),
            base: Some(RequestBase {
                attempt: id("apireq-0"),
                keep: NonZeroU32::new(2).expect("above 0"),
            }),
            tail: Box::new([hash(1), hash(2)]),
            shape_hash: Some(hash(3)),
            withheld: Box::new(["metadata".into()]),
        }
    }

    #[test]
    fn claude_code_api_request_round_trip() {
        assert_round_trip(
            CoreTable::ClaudeCodeApiRequest,
            &claude_code_api_request_row(),
        );
    }

    #[test]
    fn a_request_base_comes_with_a_keep_above_0_and_only_then() {
        let attempt = id("apireq-0");
        let base = RequestBase {
            attempt,
            keep: NonZeroU32::new(3).expect("above 0"),
        };
        assert_eq!(RequestBase::from_columns(None, 0), Ok(None));
        assert_eq!(RequestBase::from_columns(Some(attempt), 3), Ok(Some(base)));
        assert_eq!(RequestBase::columns(Some(base)), (Some(attempt), 3));
        assert_eq!(RequestBase::columns(None), (None, 0));
        assert!(RequestBase::from_columns(None, 3).is_err());
        assert!(RequestBase::from_columns(Some(attempt), 0).is_err());

        // The row's JSON refuses such a pair too.
        let mut json = serde_json::to_value(claude_code_api_request_row()).expect("serializes");
        json["keep"] = 0.into();
        assert!(serde_json::from_value::<ClaudeCodeApiRequestRow>(json).is_err());
    }

    pub(crate) fn content_claude_code_request_row() -> ContentClaudeCodeRequestRow {
        ContentClaudeCodeRequestRow {
            header: header(CoreTable::ClaudeCodeApiRequest, "apireq-1"),
            session_id: id("s-1"),
            params: r#"{"model":"claude-opus-5-5"}"#.into(),
            cache_control: r#"[{"path":["system",0],"value":{"type":"ephemeral"}}]"#.into(),
            secrets: Box::default(),
        }
    }

    #[test]
    fn content_claude_code_request_round_trip() {
        assert_round_trip(
            CoreTable::ContentClaudeCodeRequests,
            &content_claude_code_request_row(),
        );
    }

    pub(crate) fn claude_code_request_part_row() -> ClaudeCodeRequestPartRow {
        ClaudeCodeRequestPartRow {
            header: header(CoreTable::ContentClaudeCodeRequestParts, "blob-1"),
            session_id: id("s-1"),
            kind: ClaudeCodeRequestPartKind::Blob,
            hash: hash(1),
        }
    }

    #[test]
    fn claude_code_request_part_round_trip() {
        assert_round_trip(
            CoreTable::ClaudeCodeRequestPart,
            &claude_code_request_part_row(),
        );
    }

    #[test]
    fn a_parts_content_row_carries_its_facts_rows_header_and_session() {
        let content = content_claude_code_request_part_row();
        assert_eq!(
            claude_code_request_part_row().rows(content.body.clone()),
            [
                CoreRow::ClaudeCodeRequestPart(Box::new(claude_code_request_part_row())),
                CoreRow::ContentClaudeCodeRequestParts(Box::new(content)),
            ]
        );
    }

    pub(crate) fn content_claude_code_request_part_row() -> ContentClaudeCodeRequestPartRow {
        ContentClaudeCodeRequestPartRow {
            header: header(CoreTable::ContentClaudeCodeRequestParts, "blob-1"),
            session_id: id("s-1"),
            body: r#"{"role":"user","content":"Rename the helper."}"#.into(),
            secrets: Box::default(),
        }
    }

    #[test]
    fn content_claude_code_request_part_round_trip() {
        assert_round_trip(
            CoreTable::ContentClaudeCodeRequestParts,
            &content_claude_code_request_part_row(),
        );
    }

    pub(crate) fn codex_llm_call_span_row() -> CodexLlmCallSpanRow {
        CodexLlmCallSpanRow {
            header: header(CoreTable::CodexLlmCallSpan, "b7ad6b7169203331"),
            session_id: None,
            turn_id: Some(id("t-1")),
            kind: CodexSpanKind::HandleResponsesUsage,
            trace_id: "0af7651916cd43dd8448eb211c80319c"
                .parse()
                .expect("valid trace id"),
            span_id: "b7ad6b7169203331".parse().expect("valid span id"),
            parent_span_id: None,
            start_time: time(1),
            end_time: time(2),
            check: TokenCheck {
                output: Some(9),
                ..TokenCheck::default()
            },
        }
    }

    #[test]
    fn codex_llm_call_span_round_trip() {
        assert_round_trip(CoreTable::CodexLlmCallSpan, &codex_llm_call_span_row());
    }
}
