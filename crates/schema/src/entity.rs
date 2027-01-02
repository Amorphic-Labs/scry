//! Core rows: the columns every row carries, the step header, and the core tables.

mod artifact;
mod call_copy;
mod compaction;
mod error;
mod extra_field;
mod host;
mod link;
mod llm_call;
mod message;
mod metric_point;
mod monitor_run;
mod pipeline_range;
mod quota;
mod scry_metric;
mod session;
mod session_block;
mod session_metric;
mod span;
mod tool_call;
mod turn;
mod uncounted;

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use rustc_hash::FxHashSet;
use serde::{Deserialize, Serialize};

use crate::class::Column;
use crate::{
    EventId, HarnessVersion, HostId, RawRef, SessionId, SpanId, StreamName, TenantId, TraceId,
    TurnId,
};

pub use artifact::{
    ARTIFACT_ROLE_ATTRIBUTE, Artifact, ArtifactColumns, ArtifactKind, ArtifactRole, ArtifactRow,
    InvalidArtifactError,
};
pub use call_copy::{CallCopyKind, CallCopyRow, CallOrigin};
pub use compaction::{CompactionRow, CompactionTrigger};
pub use error::{
    ApiErrorCode, ContentErrorRow, ErrorClass, ErrorFingerprint, ErrorRow, FallibleRow,
};
pub use extra_field::ContentExtraFieldRow;
pub use host::HostRow;
pub use link::{
    BatchEntry, CLAUDE_CODE_RETRY_LINKER, CLAUDE_CODE_RUN_HASH_LINKER, CLAUDE_CODE_WAIT_LINKER,
    CODEX_SPAN_LINKER, CODEX_TIER_LINKER, CODEX_WAIT_LINKER, EdgeKind, HashKind,
    InvalidLinkRowError, Link, LinkBatch, LinkRow, MarkKind, Unit, UnitKind,
};
pub use llm_call::{
    AntigravityGenerationRow, CLAUDE_CODE_REQUEST_STATUS_ATTRIBUTE,
    CLAUDE_CODE_SESSION_TOKENS_METRIC, CLAUDE_CODE_SOURCE_OFFSET_ATTRIBUTE,
    CLAUDE_CODE_UNKEYED_CALL_ATTRIBUTE, ClaudeCodeApiRequestRow, ClaudeCodeAttribution,
    ClaudeCodeLlmCallEndRow, ClaudeCodeLlmCallIterationRow, ClaudeCodeModelFallbackRow,
    ClaudeCodeRequestPartKind, ClaudeCodeRequestPartRow, CodexLlmCallSpanRow, CodexSpanKind,
    ContentClaudeCodeRequestPartRow, ContentClaudeCodeRequestRow, InferenceGeo,
    InvalidRequestBaseError, LlmCallOtelRow, LlmCallRow, ModelFallbackScope, ReasoningEffort,
    RequestBase, ServiceTier, SessionTokenType, Speed, TokenBuckets, TokenCheck,
    USAGE_SOURCE_ATTRIBUTE, UsageSource,
};
pub use message::{
    CLAUDE_CODE_ATTACHMENT_TYPE, CaptureSetting, ContentMessageRow, MessageRole, MessageRow,
    OtelPrompt, PromptText, STORED_RESULT, StoredResult, Withheld,
};
pub use metric_point::{
    InvalidMetricPointError, MetricPoint, MetricPointColumns, OtelMetricName, PointValue,
    Temporality,
};
pub use monitor_run::{MonitorRunRow, ReadStats};
pub use pipeline_range::{CountedIn, PipelineRangeRow, RangeCountKey};
pub use quota::{CodexPlanType, QuotaSampleRow, QuotaSource, QuotaWindow};
pub use scry_metric::ScryMetricRow;
pub use session::{
    ANTIGRAVITY_OBSERVED_NS_ATTRIBUTE, ANTIGRAVITY_TITLE_EVENT_KIND,
    ANTIGRAVITY_WORKSPACE_EVENT_KIND, AgentType, AuthMode, CLAUDE_CODE_WORKFLOW_RUN_ID_ATTRIBUTE,
    Entrypoint, GIT_BRANCH_EVENT_KIND, GIT_REPOSITORY_URL_EVENT_KIND, HostPath, Provider, Relation,
    SessionBillingRow, SessionEndRow, SessionEventKind, SessionEventRow, SessionHookRow,
    SessionOrchestratorRow, SessionRow, TITLE_EVENT_KINDS,
};
pub use session_block::SessionBlockRow;
pub use session_metric::SessionMetricRow;
pub use span::{BashCommandClass, ClaudeCodeSpanKind, ClaudeCodeSpanRow, TraceParentSource};
pub use tool_call::{
    ArgumentsDigest, ClaudeCodeHookEventRunRow, ClaudeCodeToolHookEvent, ClaudeCodeToolHookRow,
    CodexCellId, CodexCellRole, CodexToolCallCellRow, CodexToolCallItemRow, CodexToolHookRow,
    ContentToolIoRow, ContentToolResultRow, DecisionSource, HookEvent, HookRunRow, PR_CREATE_STAGE,
    PermissionDecision, ShellParseStatus, ShellStage, SkillName, ToolCallDecisionRow,
    ToolCallEndRow, ToolCallOtelRow, ToolCallRow, ToolCallShellRow, ToolCategory, ToolKind,
    ToolName, WaitEndRow, WaitKind, WaitRow,
};
pub use turn::{CodexTurnCostRow, FastModeState, TurnEndRow, TurnRow, TurnStarter};
pub use uncounted::{UncountedReason, UncountedRecordRow};

string_enum! {
    /// A core table a normalizer writes, in database `scry`.
    ///
    /// Its text is the table name; the part after `core_` is the entity kind that leads an
    /// `event_id` key. Tables no normalizer writes name themselves: [`LinkRow::TABLE`],
    /// [`PipelineRangeRow::TABLE`], [`MonitorRunRow::TABLE`].
    pub enum CoreTable {
        /// Sessions.
        Session => "core_session",
        /// A session's end fact.
        SessionEnd => "core_session_end",
        /// Turns: a prompt to its final response.
        Turn => "core_turn",
        /// A turn's end fact.
        TurnEnd => "core_turn_end",
        /// Model calls, which hold token counts; a `core_llm_call_otel` facet with no call of
        /// its own counts its check buckets instead, through `scry_query::calls_sql`.
        LlmCall => "core_llm_call",
        /// A model call's OTel facet: latency, time to first token, status, reported cost.
        LlmCallOtel => "core_llm_call_otel",
        /// Antigravity planner timing and response metadata.
        AntigravityGeneration => "core_antigravity_generation",
        /// A Claude Code call's stop-line end fact.
        ClaudeCodeLlmCallEnd => "core_claude_code_llm_call_end",
        /// A Claude Code call's `usage.iterations`, one child row each.
        ClaudeCodeLlmCallIteration => "core_claude_code_llm_call_iteration",
        /// A Claude Code request attempt: one transcript `api-request` line.
        ClaudeCodeApiRequest => "core_claude_code_api_request",
        /// A Claude Code request attempt's settings: its `api-request` line's `params` and
        /// `cacheControl`.
        ContentClaudeCodeRequests => "core_content_claude_code_requests",
        /// The session, kind and hash of a Claude Code request replay part, under the `event_id` of
        /// its `core_content_claude_code_request_parts` row, for readers without the content
        /// permission.
        ClaudeCodeRequestPart => "core_claude_code_request_part",
        /// The messages, system prompts and tools Claude Code's request replay records hold: one
        /// `api-request-blob` or `api-request-shape` line.
        ContentClaudeCodeRequestParts => "core_content_claude_code_request_parts",
        /// A Claude Code model fallback: one transcript `model_fallback` or
        /// `model_refusal_fallback` line.
        ClaudeCodeModelFallback => "core_claude_code_model_fallback",
        /// Claude Code's OTel spans: model requests, tool calls, permission checks and turns.
        ClaudeCodeSpan => "core_claude_code_span",
        /// The spans of a Codex sampling try.
        CodexLlmCallSpan => "core_codex_llm_call_span",
        /// A Codex turn's reported cost.
        CodexTurnCost => "core_codex_turn_cost",
        /// The code-mode cell a Codex tool call started, ran in or waited on.
        CodexToolCallCell => "core_codex_tool_call_cell",
        /// A Codex model-level tool call's outcome and attribution, from its completed item.
        CodexToolCallItem => "core_codex_tool_call_item",
        /// How a session bills.
        SessionBilling => "core_session_billing",
        /// What a wrapper's store says about a session.
        SessionOrchestrator => "core_session_orchestrator",
        /// What a session's hooks state about it.
        SessionHook => "core_session_hook",
        /// Rare session lifecycle events.
        SessionEvent => "core_session_event",
        /// Prompts and responses.
        Message => "core_message",
        /// Their content.
        ContentMessages => "core_content_messages",
        /// Tool calls.
        ToolCall => "core_tool_call",
        /// A tool call's end fact.
        ToolCallEnd => "core_tool_call_end",
        /// A tool call's permission decision and who made it.
        ToolCallDecision => "core_tool_call_decision",
        /// A tool call's OTel facet: its duration, whether the tool reports it ran, and a failed
        /// Claude Code call's error class.
        ToolCallOtel => "core_tool_call_otel",
        /// The programs a shell call ran.
        ToolCallShell => "core_tool_call_shell",
        /// A tool call's arguments.
        ContentToolIo => "core_content_tool_io",
        /// A tool call's result.
        ContentToolResults => "core_content_tool_results",
        /// Waits on a person.
        Wait => "core_wait",
        /// A wait's end fact.
        WaitEnd => "core_wait_end",
        /// Hook runs.
        HookRun => "core_hook_run",
        /// A Claude Code hook event's firing: every hook command it ran, together.
        ClaudeCodeHookEventRun => "core_claude_code_hook_event_run",
        /// When Claude Code fired a tool hook event for a tool call.
        ClaudeCodeToolHook => "core_claude_code_tool_hook",
        /// The tool calls Codex's `PreToolUse` hook named.
        CodexToolHook => "core_codex_tool_hook",
        /// Compactions.
        Compaction => "core_compaction",
        /// Failed requests and tries.
        Error => "core_error",
        /// A failure's message template.
        ContentErrors => "core_content_errors",
        /// The fields of a record no column reads.
        ContentExtraFields => "core_content_extra_fields",
        /// The records no total counts, each with the reason.
        UncountedRecord => "core_uncounted_record",
        /// Per-session observations of calls, copies and ownership.
        CallCopy => "core_call_copy",
        /// Quota samples.
        QuotaSample => "core_quota_sample",
        /// Points of the metrics scry's own agent and collector report.
        ScryMetric => "core_scry_metric",
        /// The names each host's agent reports for it, a row per report that merges keep to each
        /// name's newest.
        Host => "core_host",
        /// Points of the harnesses' own metrics, each in the session it names.
        SessionMetric => "core_session_metric",
        /// What sessions published: pull requests and frames.
        Artifact => "core_artifact",
    }
}

impl CoreTable {
    /// The entity kind: the table name without `core_` (`llm_call`).
    pub(crate) fn entity(self) -> &'static str {
        self.as_str()
            .strip_prefix("core_")
            .expect("every core table name starts with core_")
    }

    /// Where the table names a row's session, as [`CoreRow::session_id`] reads it.
    pub const fn session_column(self) -> SessionColumn {
        match self {
            Self::Session | Self::SessionBilling | Self::SessionHook => SessionColumn::EventId,
            Self::CodexLlmCallSpan
            | Self::QuotaSample
            | Self::ContentExtraFields
            | Self::UncountedRecord
            | Self::ScryMetric
            | Self::Host => SessionColumn::NullableSessionId,
            Self::SessionEnd
            | Self::Turn
            | Self::TurnEnd
            | Self::CallCopy
            | Self::LlmCall
            | Self::LlmCallOtel
            | Self::AntigravityGeneration
            | Self::ClaudeCodeLlmCallEnd
            | Self::ClaudeCodeLlmCallIteration
            | Self::ClaudeCodeApiRequest
            | Self::ContentClaudeCodeRequests
            | Self::ClaudeCodeRequestPart
            | Self::ContentClaudeCodeRequestParts
            | Self::ClaudeCodeModelFallback
            | Self::ClaudeCodeSpan
            | Self::CodexTurnCost
            | Self::CodexToolCallCell
            | Self::CodexToolCallItem
            | Self::SessionOrchestrator
            | Self::SessionEvent
            | Self::Message
            | Self::ContentMessages
            | Self::ToolCall
            | Self::ToolCallEnd
            | Self::ToolCallDecision
            | Self::ToolCallOtel
            | Self::ToolCallShell
            | Self::ContentToolIo
            | Self::ContentToolResults
            | Self::SessionMetric
            | Self::Wait
            | Self::WaitEnd
            | Self::HookRun
            | Self::ClaudeCodeHookEventRun
            | Self::ClaudeCodeToolHook
            | Self::CodexToolHook
            | Self::Compaction
            | Self::Error
            | Self::ContentErrors
            | Self::Artifact => SessionColumn::SessionId,
        }
    }

    /// The table's columns with their data classes, in the row type's serde field order.
    pub fn columns(self) -> impl Iterator<Item = Column> {
        let (header, step, own): (&[Column], &[Column], &[Column]) = match self {
            Self::Session => (HEADER_COLUMNS, &[], session::COLUMNS),
            Self::SessionEnd => (HEADER_COLUMNS, &[], session::END_COLUMNS),
            Self::Turn => (HEADER_COLUMNS, STEP_COLUMNS, turn::COLUMNS),
            Self::TurnEnd => (HEADER_COLUMNS, &[], turn::END_COLUMNS),
            Self::CallCopy => (HEADER_COLUMNS, &[], call_copy::COLUMNS),
            Self::LlmCall => (HEADER_COLUMNS, STEP_COLUMNS, llm_call::COLUMNS),
            Self::LlmCallOtel => (HEADER_COLUMNS, &[], llm_call::OTEL_COLUMNS),
            Self::AntigravityGeneration => (
                HEADER_COLUMNS,
                &[],
                llm_call::ANTIGRAVITY_GENERATION_COLUMNS,
            ),
            Self::ClaudeCodeLlmCallEnd => (HEADER_COLUMNS, &[], llm_call::CLAUDE_CODE_END_COLUMNS),
            Self::ClaudeCodeLlmCallIteration => {
                (HEADER_COLUMNS, &[], llm_call::CLAUDE_CODE_ITERATION_COLUMNS)
            }
            Self::ClaudeCodeApiRequest => (
                HEADER_COLUMNS,
                &[],
                llm_call::CLAUDE_CODE_API_REQUEST_COLUMNS,
            ),
            Self::ContentClaudeCodeRequests => (
                HEADER_COLUMNS,
                &[],
                llm_call::CONTENT_CLAUDE_CODE_REQUEST_COLUMNS,
            ),
            Self::ClaudeCodeRequestPart => (
                HEADER_COLUMNS,
                &[],
                llm_call::CLAUDE_CODE_REQUEST_PART_COLUMNS,
            ),
            Self::ContentClaudeCodeRequestParts => (
                HEADER_COLUMNS,
                &[],
                llm_call::CONTENT_CLAUDE_CODE_REQUEST_PART_COLUMNS,
            ),
            Self::ClaudeCodeModelFallback => (
                HEADER_COLUMNS,
                &[],
                llm_call::CLAUDE_CODE_MODEL_FALLBACK_COLUMNS,
            ),
            Self::ClaudeCodeSpan => (HEADER_COLUMNS, &[], span::COLUMNS),
            Self::CodexLlmCallSpan => (HEADER_COLUMNS, &[], llm_call::CODEX_SPAN_COLUMNS),
            Self::CodexTurnCost => (HEADER_COLUMNS, &[], turn::CODEX_COST_COLUMNS),
            Self::CodexToolCallCell => (HEADER_COLUMNS, &[], tool_call::CODEX_CELL_COLUMNS),
            Self::CodexToolCallItem => (HEADER_COLUMNS, &[], tool_call::CODEX_ITEM_COLUMNS),
            Self::SessionBilling => (HEADER_COLUMNS, &[], session::BILLING_COLUMNS),
            Self::SessionOrchestrator => (HEADER_COLUMNS, &[], session::ORCHESTRATOR_COLUMNS),
            Self::SessionHook => (HEADER_COLUMNS, &[], session::HOOK_COLUMNS),
            Self::SessionEvent => (HEADER_COLUMNS, &[], session::EVENT_COLUMNS),
            Self::Message => (HEADER_COLUMNS, &[], message::COLUMNS),
            Self::ContentMessages => (HEADER_COLUMNS, &[], message::CONTENT_COLUMNS),
            Self::ToolCall => (HEADER_COLUMNS, STEP_COLUMNS, tool_call::COLUMNS),
            Self::ToolCallEnd => (HEADER_COLUMNS, &[], tool_call::END_COLUMNS),
            Self::ToolCallDecision => (HEADER_COLUMNS, &[], tool_call::DECISION_COLUMNS),
            Self::ToolCallOtel => (HEADER_COLUMNS, &[], tool_call::OTEL_COLUMNS),
            Self::ToolCallShell => (HEADER_COLUMNS, &[], tool_call::SHELL_COLUMNS),
            Self::ContentToolIo => (HEADER_COLUMNS, &[], tool_call::CONTENT_COLUMNS),
            Self::ContentToolResults => (HEADER_COLUMNS, &[], tool_call::CONTENT_RESULT_COLUMNS),
            Self::Wait => (HEADER_COLUMNS, STEP_COLUMNS, tool_call::WAIT_COLUMNS),
            Self::WaitEnd => (HEADER_COLUMNS, &[], tool_call::WAIT_END_COLUMNS),
            Self::HookRun => (HEADER_COLUMNS, STEP_COLUMNS, tool_call::HOOK_RUN_COLUMNS),
            Self::ClaudeCodeHookEventRun => (
                HEADER_COLUMNS,
                &[],
                tool_call::CLAUDE_CODE_HOOK_EVENT_RUN_COLUMNS,
            ),
            Self::ClaudeCodeToolHook => (
                HEADER_COLUMNS,
                &[],
                tool_call::CLAUDE_CODE_TOOL_HOOK_COLUMNS,
            ),
            Self::CodexToolHook => (HEADER_COLUMNS, &[], tool_call::CODEX_TOOL_HOOK_COLUMNS),
            Self::Compaction => (HEADER_COLUMNS, STEP_COLUMNS, compaction::COLUMNS),
            Self::Error => (HEADER_COLUMNS, &[], error::COLUMNS),
            Self::ContentErrors => (HEADER_COLUMNS, &[], error::CONTENT_COLUMNS),
            Self::ContentExtraFields => (HEADER_COLUMNS, &[], extra_field::COLUMNS),
            Self::UncountedRecord => (HEADER_COLUMNS, &[], uncounted::COLUMNS),
            Self::QuotaSample => (HEADER_COLUMNS, &[], quota::COLUMNS),
            Self::ScryMetric => (HEADER_COLUMNS, &[], scry_metric::COLUMNS),
            Self::Host => (HEADER_COLUMNS, &[], host::COLUMNS),
            Self::SessionMetric => (HEADER_COLUMNS, &[], session_metric::COLUMNS),
            Self::Artifact => (HEADER_COLUMNS, &[], artifact::COLUMNS),
        };
        header.iter().chain(step).chain(own).copied()
    }
}

/// The column a core table names a row's session in, by which a session's replay and a purge find
/// its rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionColumn {
    /// `event_id`: the row is the session or one of its facets.
    EventId,
    /// `session_id`, on every row.
    SessionId,
    /// `session_id`, null on rows that belong to no session.
    NullableSessionId,
}

impl SessionColumn {
    /// The column's name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::EventId => "event_id",
            Self::SessionId | Self::NullableSessionId => "session_id",
        }
    }
}

/// The columns on every entity row; link rows have their own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowHeader {
    /// The data owner; leads every sort key.
    pub tenant_id: TenantId,
    /// The row's id, from its own native ids; a facet carries its entity's.
    pub event_id: EventId,
    /// When the thing happened, from the record.
    pub ts: DateTime<Utc>,
    /// The scry host that captured the record; stored empty when unknown.
    #[serde(with = "empty_as_none")]
    pub host: Option<HostId>,
    /// The raw stream, which also names the owning surface.
    pub stream: StreamName,
    /// The harness version the record was written by; stored empty when unknown.
    #[serde(with = "empty_as_none")]
    pub harness_version: Option<HarnessVersion>,
    /// The normalizer version that wrote the row.
    pub normalizer_version: u32,
    /// The raw row the core row came from.
    pub raw_ref: RawRef,
    /// Attributes with no column, keys prefixed by their owner (`cursor.max_mode`).
    pub attributes: BTreeMap<String, String>,
}

const HEADER_COLUMNS: &[Column] = &[
    Column::meta("tenant_id"),
    Column::meta("event_id"),
    Column::meta("ts"),
    Column::meta("host"),
    Column::meta("stream"),
    Column::meta("harness_version"),
    Column::meta("normalizer_version"),
    Column::meta("raw_ref"),
    // Unmapped attributes may name a person, path or account.
    Column::identity("attributes"),
];

string_enum! {
    /// How a step ended.
    pub enum StepStatus {
        /// It finished.
        Ok => "ok",
        /// It failed.
        Error => "error",
        /// It was interrupted or cancelled.
        Cancelled => "cancelled",
        /// A permission check refused it: a person, a rule, a hook or a classifier; it never ran.
        Denied => "denied",
        /// A turn with no end of its own that a later turn of its session followed; it ends when
        /// that turn starts. Only a turn takes it.
        Superseded => "superseded",
        /// No record says.
        Unknown => "unknown",
    }
}

/// The columns every step entity carries, so a session timeline is one `UNION ALL` with no
/// joins. Ids are the referenced rows' `event_id`s.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepHeader {
    /// The session the step belongs to.
    pub session_id: SessionId,
    /// The session tree's root, only when the record names it; else the linking stage
    /// resolves it.
    pub root_session_id: Option<SessionId>,
    /// The turn, for steps inside one.
    pub turn_id: Option<TurnId>,
    /// The step containing this one, when the record names it; else the linking stage may.
    pub parent_event_id: Option<EventId>,
    /// When the step started.
    pub start_time: DateTime<Utc>,
    /// When the step ended, only when the same record says; else its end fact holds it.
    pub end_time: Option<DateTime<Utc>>,
    /// How the step ended, `Unknown` until a record says.
    pub status: StepStatus,
    /// The OTel trace covering the step, if one does.
    pub trace_id: Option<TraceId>,
    /// The OTel span of the step, if one covers it.
    pub span_id: Option<SpanId>,
}

const STEP_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("root_session_id"),
    Column::meta("turn_id"),
    Column::meta("parent_event_id"),
    Column::meta("start_time"),
    Column::meta("end_time"),
    Column::meta("status"),
    Column::meta("trace_id"),
    Column::meta("span_id"),
];

/// One row of a [`CoreTable`]: what a normalizer emits and a linker reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoreRow {
    /// A `core_session` row.
    Session(Box<SessionRow>),
    /// A `core_session_end` row.
    SessionEnd(Box<SessionEndRow>),
    /// A `core_turn` row.
    Turn(Box<TurnRow>),
    /// A `core_turn_end` row.
    TurnEnd(Box<TurnEndRow>),
    /// A `core_llm_call` row.
    LlmCall(Box<LlmCallRow>),
    /// A `core_llm_call_otel` row.
    LlmCallOtel(Box<LlmCallOtelRow>),
    /// A `core_antigravity_generation` row.
    AntigravityGeneration(Box<AntigravityGenerationRow>),
    /// A `core_claude_code_llm_call_end` row.
    ClaudeCodeLlmCallEnd(Box<ClaudeCodeLlmCallEndRow>),
    /// A `core_claude_code_llm_call_iteration` row.
    ClaudeCodeLlmCallIteration(Box<ClaudeCodeLlmCallIterationRow>),
    /// A `core_claude_code_api_request` row.
    ClaudeCodeApiRequest(Box<ClaudeCodeApiRequestRow>),
    /// A `core_content_claude_code_requests` row.
    ContentClaudeCodeRequests(Box<ContentClaudeCodeRequestRow>),
    /// A `core_claude_code_request_part` row.
    ClaudeCodeRequestPart(Box<ClaudeCodeRequestPartRow>),
    /// A `core_content_claude_code_request_parts` row.
    ContentClaudeCodeRequestParts(Box<ContentClaudeCodeRequestPartRow>),
    /// A `core_claude_code_model_fallback` row.
    ClaudeCodeModelFallback(Box<ClaudeCodeModelFallbackRow>),
    /// A `core_claude_code_span` row.
    ClaudeCodeSpan(Box<ClaudeCodeSpanRow>),
    /// A `core_codex_llm_call_span` row.
    CodexLlmCallSpan(Box<CodexLlmCallSpanRow>),
    /// A `core_codex_turn_cost` row.
    CodexTurnCost(Box<CodexTurnCostRow>),
    /// A `core_codex_tool_call_cell` row.
    CodexToolCallCell(Box<CodexToolCallCellRow>),
    /// A `core_codex_tool_call_item` row.
    CodexToolCallItem(Box<CodexToolCallItemRow>),
    /// A `core_session_billing` row.
    SessionBilling(Box<SessionBillingRow>),
    /// A `core_session_orchestrator` row.
    SessionOrchestrator(Box<SessionOrchestratorRow>),
    /// A `core_session_hook` row.
    SessionHook(Box<SessionHookRow>),
    /// A `core_session_event` row.
    SessionEvent(Box<SessionEventRow>),
    /// A `core_message` row.
    Message(Box<MessageRow>),
    /// A `core_content_messages` row.
    ContentMessages(Box<ContentMessageRow>),
    /// A `core_tool_call` row.
    ToolCall(Box<ToolCallRow>),
    /// A `core_tool_call_end` row.
    ToolCallEnd(Box<ToolCallEndRow>),
    /// A `core_tool_call_decision` row.
    ToolCallDecision(Box<ToolCallDecisionRow>),
    /// A `core_tool_call_otel` row.
    ToolCallOtel(Box<ToolCallOtelRow>),
    /// A `core_tool_call_shell` row.
    ToolCallShell(Box<ToolCallShellRow>),
    /// A `core_content_tool_io` row.
    ContentToolIo(Box<ContentToolIoRow>),
    /// A `core_content_tool_results` row.
    ContentToolResults(Box<ContentToolResultRow>),
    /// A `core_wait` row.
    Wait(Box<WaitRow>),
    /// A `core_wait_end` row.
    WaitEnd(Box<WaitEndRow>),
    /// A `core_hook_run` row.
    HookRun(Box<HookRunRow>),
    /// A `core_claude_code_hook_event_run` row.
    ClaudeCodeHookEventRun(Box<ClaudeCodeHookEventRunRow>),
    /// A `core_claude_code_tool_hook` row.
    ClaudeCodeToolHook(Box<ClaudeCodeToolHookRow>),
    /// A `core_codex_tool_hook` row.
    CodexToolHook(Box<CodexToolHookRow>),
    /// A `core_compaction` row.
    Compaction(Box<CompactionRow>),
    /// A `core_error` row.
    Error(Box<ErrorRow>),
    /// A `core_content_errors` row.
    ContentErrors(Box<ContentErrorRow>),
    /// A `core_content_extra_fields` row.
    ContentExtraFields(Box<ContentExtraFieldRow>),
    /// A `core_uncounted_record` row.
    UncountedRecord(Box<UncountedRecordRow>),
    /// A `core_call_copy` row.
    CallCopy(Box<CallCopyRow>),
    /// A `core_quota_sample` row.
    QuotaSample(Box<QuotaSampleRow>),
    /// A `core_scry_metric` row.
    ScryMetric(Box<ScryMetricRow>),
    /// A `core_host` row.
    Host(Box<HostRow>),
    /// A `core_session_metric` row.
    SessionMetric(Box<SessionMetricRow>),
    /// A `core_artifact` row.
    Artifact(Box<ArtifactRow>),
}

impl CoreRow {
    /// The table the row belongs to.
    pub const fn table(&self) -> CoreTable {
        match self {
            Self::Session(_) => CoreTable::Session,
            Self::SessionEnd(_) => CoreTable::SessionEnd,
            Self::Turn(_) => CoreTable::Turn,
            Self::TurnEnd(_) => CoreTable::TurnEnd,
            Self::LlmCall(_) => CoreTable::LlmCall,
            Self::LlmCallOtel(_) => CoreTable::LlmCallOtel,
            Self::AntigravityGeneration(_) => CoreTable::AntigravityGeneration,
            Self::ClaudeCodeLlmCallEnd(_) => CoreTable::ClaudeCodeLlmCallEnd,
            Self::ClaudeCodeLlmCallIteration(_) => CoreTable::ClaudeCodeLlmCallIteration,
            Self::ClaudeCodeApiRequest(_) => CoreTable::ClaudeCodeApiRequest,
            Self::ContentClaudeCodeRequests(_) => CoreTable::ContentClaudeCodeRequests,
            Self::ClaudeCodeRequestPart(_) => CoreTable::ClaudeCodeRequestPart,
            Self::ContentClaudeCodeRequestParts(_) => CoreTable::ContentClaudeCodeRequestParts,
            Self::ClaudeCodeModelFallback(_) => CoreTable::ClaudeCodeModelFallback,
            Self::ClaudeCodeSpan(_) => CoreTable::ClaudeCodeSpan,
            Self::CodexLlmCallSpan(_) => CoreTable::CodexLlmCallSpan,
            Self::CodexTurnCost(_) => CoreTable::CodexTurnCost,
            Self::CodexToolCallCell(_) => CoreTable::CodexToolCallCell,
            Self::CodexToolCallItem(_) => CoreTable::CodexToolCallItem,
            Self::SessionBilling(_) => CoreTable::SessionBilling,
            Self::SessionOrchestrator(_) => CoreTable::SessionOrchestrator,
            Self::SessionHook(_) => CoreTable::SessionHook,
            Self::SessionEvent(_) => CoreTable::SessionEvent,
            Self::Message(_) => CoreTable::Message,
            Self::ContentMessages(_) => CoreTable::ContentMessages,
            Self::ToolCall(_) => CoreTable::ToolCall,
            Self::ToolCallEnd(_) => CoreTable::ToolCallEnd,
            Self::ToolCallDecision(_) => CoreTable::ToolCallDecision,
            Self::ToolCallOtel(_) => CoreTable::ToolCallOtel,
            Self::ToolCallShell(_) => CoreTable::ToolCallShell,
            Self::ContentToolIo(_) => CoreTable::ContentToolIo,
            Self::ContentToolResults(_) => CoreTable::ContentToolResults,
            Self::Wait(_) => CoreTable::Wait,
            Self::WaitEnd(_) => CoreTable::WaitEnd,
            Self::HookRun(_) => CoreTable::HookRun,
            Self::ClaudeCodeHookEventRun(_) => CoreTable::ClaudeCodeHookEventRun,
            Self::ClaudeCodeToolHook(_) => CoreTable::ClaudeCodeToolHook,
            Self::CodexToolHook(_) => CoreTable::CodexToolHook,
            Self::Compaction(_) => CoreTable::Compaction,
            Self::Error(_) => CoreTable::Error,
            Self::ContentErrors(_) => CoreTable::ContentErrors,
            Self::ContentExtraFields(_) => CoreTable::ContentExtraFields,
            Self::CallCopy(_) => CoreTable::CallCopy,
            Self::UncountedRecord(_) => CoreTable::UncountedRecord,
            Self::QuotaSample(_) => CoreTable::QuotaSample,
            Self::ScryMetric(_) => CoreTable::ScryMetric,
            Self::Host(_) => CoreTable::Host,
            Self::SessionMetric(_) => CoreTable::SessionMetric,
            Self::Artifact(_) => CoreTable::Artifact,
        }
    }

    /// The row's `content`-class columns and its `secrets` column, which masking at normalize
    /// time rewrites; `None` for a row of a table that holds no content.
    pub fn content_mut(&mut self) -> Option<ContentMut<'_>> {
        let (texts, secrets) = match self {
            Self::ContentMessages(row) => (vec![&mut row.blocks, &mut row.text], &mut row.secrets),
            Self::ContentToolIo(row) => (vec![&mut row.arguments], &mut row.secrets),
            Self::ContentToolResults(row) => (vec![&mut row.result], &mut row.secrets),
            Self::ContentClaudeCodeRequests(row) => (
                vec![&mut row.params, &mut row.cache_control],
                &mut row.secrets,
            ),
            Self::ContentClaudeCodeRequestParts(row) => (vec![&mut row.body], &mut row.secrets),
            Self::ContentErrors(row) => (vec![&mut row.message_template], &mut row.secrets),
            Self::ContentExtraFields(row) => (vec![&mut row.value], &mut row.secrets),
            Self::Session(_)
            | Self::SessionEnd(_)
            | Self::Turn(_)
            | Self::TurnEnd(_)
            | Self::LlmCall(_)
            | Self::LlmCallOtel(_)
            | Self::AntigravityGeneration(_)
            | Self::ClaudeCodeLlmCallEnd(_)
            | Self::ClaudeCodeLlmCallIteration(_)
            | Self::ClaudeCodeApiRequest(_)
            | Self::ClaudeCodeRequestPart(_)
            | Self::ClaudeCodeModelFallback(_)
            | Self::ClaudeCodeSpan(_)
            | Self::CodexLlmCallSpan(_)
            | Self::CodexTurnCost(_)
            | Self::CodexToolCallCell(_)
            | Self::CodexToolCallItem(_)
            | Self::SessionBilling(_)
            | Self::SessionOrchestrator(_)
            | Self::SessionEvent(_)
            | Self::Message(_)
            | Self::ToolCall(_)
            | Self::ToolCallEnd(_)
            | Self::ToolCallDecision(_)
            | Self::ToolCallOtel(_)
            | Self::ToolCallShell(_)
            | Self::Wait(_)
            | Self::WaitEnd(_)
            | Self::HookRun(_)
            | Self::ClaudeCodeHookEventRun(_)
            | Self::ClaudeCodeToolHook(_)
            | Self::CodexToolHook(_)
            | Self::Compaction(_)
            | Self::Error(_)
            | Self::CallCopy(_)
            | Self::UncountedRecord(_)
            | Self::QuotaSample(_)
            | Self::ScryMetric(_)
            | Self::Host(_)
            | Self::SessionMetric(_)
            | Self::SessionHook(_)
            | Self::Artifact(_) => return None,
        };
        Some(ContentMut { texts, secrets })
    }

    /// The row's labels: the titles, branches, hook commands and artifacts' addresses in it, which a
    /// person or an agent chose. Their columns hold no `content`, so the row has no `secrets` column
    /// for a value masked out of one.
    pub fn labels_mut(&mut self) -> impl Iterator<Item = &mut Box<str>> {
        let labels = match self {
            Self::Session(row) => [row.git_branch.as_mut(), None],
            Self::SessionOrchestrator(row) => [row.thread_title.as_mut(), row.git_branch.as_mut()],
            Self::SessionEvent(row) if row.names_title_or_branch() => [row.title.as_mut(), None],
            Self::HookRun(row) => [row.command.as_mut(), None],
            Self::Artifact(row) => [Some(&mut row.url), row.title.as_mut()],
            _ => [None, None],
        };
        labels.into_iter().flatten()
    }

    /// A session event's attributes, which hold labels too: the branches and the name of the
    /// worktree the session entered.
    pub fn label_attributes_mut(&mut self) -> impl Iterator<Item = &mut String> {
        let attributes = match self {
            Self::SessionEvent(row) => Some(row.header.attributes.values_mut()),
            _ => None,
        };
        attributes.into_iter().flatten()
    }

    /// The row's header: the columns every entity row carries.
    pub fn header(&self) -> &RowHeader {
        match self {
            Self::Session(row) => &row.header,
            Self::SessionEnd(row) => &row.header,
            Self::Turn(row) => &row.header,
            Self::TurnEnd(row) => &row.header,
            Self::LlmCall(row) => &row.header,
            Self::LlmCallOtel(row) => &row.header,
            Self::AntigravityGeneration(row) => &row.header,
            Self::ClaudeCodeLlmCallEnd(row) => &row.header,
            Self::ClaudeCodeLlmCallIteration(row) => &row.header,
            Self::ClaudeCodeApiRequest(row) => &row.header,
            Self::ContentClaudeCodeRequests(row) => &row.header,
            Self::ClaudeCodeRequestPart(row) => &row.header,
            Self::ContentClaudeCodeRequestParts(row) => &row.header,
            Self::ClaudeCodeModelFallback(row) => &row.header,
            Self::ClaudeCodeSpan(row) => &row.header,
            Self::CodexLlmCallSpan(row) => &row.header,
            Self::CodexTurnCost(row) => &row.header,
            Self::CodexToolCallCell(row) => &row.header,
            Self::CodexToolCallItem(row) => &row.header,
            Self::SessionBilling(row) => &row.header,
            Self::SessionOrchestrator(row) => &row.header,
            Self::SessionHook(row) => &row.header,
            Self::SessionEvent(row) => &row.header,
            Self::Message(row) => &row.header,
            Self::ContentMessages(row) => &row.header,
            Self::ToolCall(row) => &row.header,
            Self::ToolCallEnd(row) => &row.header,
            Self::ToolCallDecision(row) => &row.header,
            Self::ToolCallOtel(row) => &row.header,
            Self::ToolCallShell(row) => &row.header,
            Self::ContentToolIo(row) => &row.header,
            Self::ContentToolResults(row) => &row.header,
            Self::Wait(row) => &row.header,
            Self::WaitEnd(row) => &row.header,
            Self::HookRun(row) => &row.header,
            Self::ClaudeCodeHookEventRun(row) => &row.header,
            Self::ClaudeCodeToolHook(row) => &row.header,
            Self::CodexToolHook(row) => &row.header,
            Self::Compaction(row) => &row.header,
            Self::Error(row) => &row.header,
            Self::ContentErrors(row) => &row.header,
            Self::ContentExtraFields(row) => &row.header,
            Self::CallCopy(row) => &row.header,
            Self::UncountedRecord(row) => &row.header,
            Self::QuotaSample(row) => &row.header,
            Self::ScryMetric(row) => &row.header,
            Self::Host(row) => &row.header,
            Self::SessionMetric(row) => &row.header,
            Self::Artifact(row) => &row.header,
        }
    }

    /// The session the row belongs to, which places it in a link unit; `None` for a quota
    /// sample read outside any session, an extra field of a record that names none, and a
    /// Codex span other than `codex.sampling`, which a unit reads by its trace.
    pub fn session_id(&self) -> Option<SessionId> {
        match self {
            Self::Session(row) => Some(row.id()),
            Self::SessionEnd(row) => Some(row.session_id),
            Self::SessionBilling(row) => Some(row.header.event_id.retype()),
            Self::SessionOrchestrator(row) => Some(row.session_id),
            Self::SessionHook(row) => Some(row.header.event_id.retype()),
            Self::Turn(row) => Some(row.step.session_id),
            Self::LlmCall(row) => Some(row.step.session_id),
            Self::ToolCall(row) => Some(row.step.session_id),
            Self::Wait(row) => Some(row.step.session_id),
            Self::HookRun(row) => Some(row.step.session_id),
            Self::Compaction(row) => Some(row.step.session_id),
            Self::TurnEnd(row) => Some(row.session_id),
            Self::LlmCallOtel(row) => Some(row.session_id),
            Self::AntigravityGeneration(row) => Some(row.session_id),
            Self::ClaudeCodeLlmCallEnd(row) => Some(row.session_id),
            Self::ClaudeCodeLlmCallIteration(row) => Some(row.session_id),
            Self::ClaudeCodeApiRequest(row) => Some(row.session_id),
            Self::ContentClaudeCodeRequests(row) => Some(row.session_id),
            Self::ClaudeCodeRequestPart(row) => Some(row.session_id),
            Self::ContentClaudeCodeRequestParts(row) => Some(row.session_id),
            Self::ClaudeCodeModelFallback(row) => Some(row.session_id),
            Self::ClaudeCodeSpan(row) => Some(row.session_id),
            Self::ClaudeCodeHookEventRun(row) => Some(row.session_id),
            Self::ClaudeCodeToolHook(row) => Some(row.session_id),
            Self::CodexToolHook(row) => Some(row.session_id),
            Self::CodexTurnCost(row) => Some(row.session_id),
            Self::CodexToolCallCell(row) => Some(row.session_id),
            Self::CodexToolCallItem(row) => Some(row.session_id),
            Self::SessionEvent(row) => Some(row.session_id),
            Self::Message(row) => Some(row.session_id),
            Self::ContentMessages(row) => Some(row.session_id),
            Self::ToolCallEnd(row) => Some(row.session_id),
            Self::ToolCallDecision(row) => Some(row.session_id),
            Self::ToolCallOtel(row) => Some(row.session_id),
            Self::ToolCallShell(row) => Some(row.session_id),
            Self::ContentToolIo(row) => Some(row.session_id),
            Self::ContentToolResults(row) => Some(row.session_id),
            Self::WaitEnd(row) => Some(row.session_id),
            Self::Error(row) => Some(row.session_id),
            Self::ContentErrors(row) => Some(row.session_id),
            Self::Artifact(row) => Some(row.session_id),
            Self::CodexLlmCallSpan(row) => row.session_id,
            Self::QuotaSample(row) => row.session_id,
            Self::ContentExtraFields(row) => row.session_id,
            Self::CallCopy(row) => Some(row.session_id),
            Self::UncountedRecord(row) => row.session_id,
            Self::ScryMetric(row) => row.session_id,
            Self::Host(row) => row.session_id,
            Self::SessionMetric(row) => Some(row.session_id),
        }
    }

    /// The turn the row belongs to, when it belongs to one and the record names it.
    pub fn turn_id(&self) -> Option<TurnId> {
        match self {
            Self::Session(_)
            | Self::SessionEnd(_)
            | Self::SessionBilling(_)
            | Self::SessionOrchestrator(_)
            | Self::SessionHook(_)
            | Self::ContentMessages(_)
            | Self::AntigravityGeneration(_)
            | Self::ClaudeCodeApiRequest(_)
            | Self::ContentClaudeCodeRequests(_)
            | Self::ClaudeCodeRequestPart(_)
            | Self::ContentClaudeCodeRequestParts(_)
            | Self::ClaudeCodeSpan(_)
            | Self::ContentToolIo(_)
            | Self::ContentToolResults(_)
            | Self::ContentErrors(_)
            | Self::ContentExtraFields(_)
            | Self::CallCopy(_)
            | Self::UncountedRecord(_)
            | Self::ToolCallShell(_)
            | Self::QuotaSample(_)
            | Self::ScryMetric(_)
            | Self::Host(_)
            | Self::SessionMetric(_)
            | Self::Artifact(_) => None,
            Self::Turn(row) => Some(row.header.event_id.retype()),
            Self::CodexTurnCost(row) => Some(row.turn_id),
            Self::CodexToolCallCell(row) => Some(row.turn_id),
            Self::CodexToolCallItem(row) => row.turn_id,
            Self::LlmCall(row) => row.step.turn_id,
            Self::ToolCall(row) => row.step.turn_id,
            Self::Wait(row) => row.step.turn_id,
            Self::HookRun(row) => row.step.turn_id,
            Self::Compaction(row) => row.step.turn_id,
            Self::TurnEnd(row) => row.turn_id,
            Self::LlmCallOtel(row) => row.turn_id,
            Self::ClaudeCodeLlmCallEnd(row) => row.turn_id,
            Self::ClaudeCodeLlmCallIteration(row) => row.turn_id,
            Self::ClaudeCodeModelFallback(row) => row.turn_id,
            Self::ClaudeCodeHookEventRun(row) => row.turn_id,
            Self::ClaudeCodeToolHook(row) => row.turn_id,
            Self::CodexToolHook(row) => row.turn_id,
            Self::CodexLlmCallSpan(row) => row.turn_id,
            Self::SessionEvent(row) => row.turn_id,
            Self::Message(row) => row.turn_id,
            Self::ToolCallEnd(row) => row.turn_id,
            Self::ToolCallDecision(row) => row.turn_id,
            Self::ToolCallOtel(row) => row.turn_id,
            Self::WaitEnd(row) => row.turn_id,
            Self::Error(row) => row.turn_id,
        }
    }

    /// The tool call a fact row names: the call an end, a shell parse, an OTel facet, a decision,
    /// a content row, a Codex cell or item, a tool hook or a Claude Code `tool` span belongs to.
    /// `None` for the call's own row and every row that is no tool call's fact.
    pub fn tool_call_id(&self) -> Option<EventId> {
        match self {
            Self::Session(_)
            | Self::SessionEnd(_)
            | Self::SessionBilling(_)
            | Self::SessionHook(_)
            | Self::SessionOrchestrator(_)
            | Self::SessionEvent(_)
            | Self::Turn(_)
            | Self::TurnEnd(_)
            | Self::CodexTurnCost(_)
            | Self::LlmCall(_)
            | Self::LlmCallOtel(_)
            | Self::AntigravityGeneration(_)
            | Self::ClaudeCodeLlmCallEnd(_)
            | Self::ClaudeCodeLlmCallIteration(_)
            | Self::ClaudeCodeApiRequest(_)
            | Self::ContentClaudeCodeRequests(_)
            | Self::ClaudeCodeRequestPart(_)
            | Self::ContentClaudeCodeRequestParts(_)
            | Self::ClaudeCodeModelFallback(_)
            | Self::CodexLlmCallSpan(_)
            | Self::Message(_)
            | Self::ContentMessages(_)
            | Self::ToolCall(_)
            | Self::Wait(_)
            | Self::WaitEnd(_)
            | Self::HookRun(_)
            | Self::ClaudeCodeHookEventRun(_)
            | Self::Compaction(_)
            | Self::Error(_)
            | Self::ContentErrors(_)
            | Self::ContentExtraFields(_)
            | Self::CallCopy(_)
            | Self::UncountedRecord(_)
            | Self::QuotaSample(_)
            | Self::ScryMetric(_)
            | Self::Host(_)
            | Self::SessionMetric(_)
            | Self::Artifact(_) => None,
            Self::ToolCallEnd(row) => Some(row.header.event_id),
            Self::ToolCallOtel(row) => Some(row.header.event_id),
            Self::ToolCallShell(row) => Some(row.header.event_id),
            Self::ContentToolIo(row) => Some(row.header.event_id),
            Self::ContentToolResults(row) => Some(row.header.event_id),
            Self::CodexToolCallCell(row) => Some(row.header.event_id),
            Self::CodexToolCallItem(row) => Some(row.header.event_id),
            Self::ToolCallDecision(row) => Some(row.tool_call_id),
            Self::ClaudeCodeToolHook(row) => Some(row.tool_call_id),
            Self::CodexToolHook(row) => Some(row.tool_call_id),
            Self::ClaudeCodeSpan(row) => match row.kind {
                ClaudeCodeSpanKind::Tool => row.step_event_id,
                ClaudeCodeSpanKind::LlmRequest
                | ClaudeCodeSpanKind::PermissionCheck
                | ClaudeCodeSpanKind::Interaction => None,
            },
        }
    }

    /// Whether ClickHouse can store every time the row holds: a `DateTime64(9)` column counts
    /// nanoseconds since the epoch in an `Int64`, so it holds 1677-09-21 to 2262-04-11 only.
    /// An Antigravity generation also needs a nonnegative duration that fits signed nanoseconds
    /// and a first token, if recorded, within that interval.
    pub fn has_storable_times(&self) -> bool {
        if let Self::AntigravityGeneration(row) = self
            && !row.has_valid_timing()
        {
            return false;
        }
        std::iter::once(Some(self.header().ts))
            .chain(self.own_times())
            .flatten()
            .all(|at| at.timestamp_nanos_opt().is_some())
    }

    /// The times the row holds beside its header's `ts`.
    fn own_times(&self) -> [Option<DateTime<Utc>>; 5] {
        match self {
            Self::Session(_)
            | Self::LlmCallOtel(_)
            | Self::ClaudeCodeLlmCallEnd(_)
            | Self::ClaudeCodeLlmCallIteration(_)
            | Self::ClaudeCodeApiRequest(_)
            | Self::ContentClaudeCodeRequests(_)
            | Self::ClaudeCodeRequestPart(_)
            | Self::ContentClaudeCodeRequestParts(_)
            | Self::ClaudeCodeModelFallback(_)
            | Self::CodexTurnCost(_)
            | Self::CodexToolCallCell(_)
            | Self::SessionBilling(_)
            | Self::SessionHook(_)
            | Self::SessionEvent(_)
            | Self::Message(_)
            | Self::ContentMessages(_)
            | Self::ToolCallDecision(_)
            | Self::ToolCallOtel(_)
            | Self::ToolCallShell(_)
            | Self::ContentToolIo(_)
            | Self::ContentToolResults(_)
            | Self::CodexToolHook(_)
            | Self::Error(_)
            | Self::ContentErrors(_)
            | Self::ContentExtraFields(_)
            | Self::CallCopy(_)
            | Self::UncountedRecord(_)
            | Self::Artifact(_) => [None; 5],
            Self::Turn(row) => [
                Some(row.step.start_time),
                row.step.end_time,
                None,
                None,
                None,
            ],
            Self::LlmCall(row) => [
                Some(row.step.start_time),
                row.step.end_time,
                None,
                None,
                None,
            ],
            Self::ToolCall(row) => [
                Some(row.step.start_time),
                row.step.end_time,
                None,
                None,
                None,
            ],
            Self::Wait(row) => [
                Some(row.step.start_time),
                row.step.end_time,
                None,
                None,
                None,
            ],
            Self::HookRun(row) => [
                Some(row.step.start_time),
                row.step.end_time,
                None,
                None,
                None,
            ],
            Self::Compaction(row) => [
                Some(row.step.start_time),
                row.step.end_time,
                None,
                None,
                None,
            ],
            Self::AntigravityGeneration(row) => {
                [Some(row.start_time), Some(row.end_time), None, None, None]
            }
            Self::ClaudeCodeSpan(row) => {
                [Some(row.start_time), Some(row.end_time), None, None, None]
            }
            Self::CodexLlmCallSpan(row) => {
                [Some(row.start_time), Some(row.end_time), None, None, None]
            }
            Self::QuotaSample(row) => [Some(row.fetched_at), row.resets_at, None, None, None],
            Self::ScryMetric(row) => [row.point.series_start(), None, None, None, None],
            Self::Host(_) => [None, None, None, None, None],
            Self::SessionMetric(row) => [row.point.series_start(), None, None, None, None],
            Self::SessionEnd(row) => [Some(row.end_time), None, None, None, None],
            Self::TurnEnd(row) => [Some(row.end_time), None, None, None, None],
            Self::ToolCallEnd(row) => [Some(row.end_time), None, None, None, None],
            Self::CodexToolCallItem(row) => [Some(row.end_time), None, None, None, None],
            Self::WaitEnd(row) => [Some(row.end_time), None, None, None, None],
            Self::ClaudeCodeHookEventRun(row) => [Some(row.end_time), None, None, None, None],
            Self::ClaudeCodeToolHook(row) => [Some(row.fired_at), None, None, None, None],
            Self::SessionOrchestrator(row) => [
                row.archived_at,
                row.deleted_at,
                row.t3code_pinned_at,
                row.t3code_settled_at,
                row.t3code_snoozed_until,
            ],
        }
    }
}

/// A content row's `content`-class columns, in column order, and its `secrets` column, from
/// [`CoreRow::content_mut`].
#[derive(Debug)]
pub struct ContentMut<'r> {
    /// The text of each `content`-class column.
    pub texts: Vec<&'r mut Box<str>>,
    /// The secret values masked out of `texts`, by the index their placeholders name.
    pub secrets: &'r mut Box<[Box<str>]>,
}

/// Rows of one core table, ready for the existence check: the first row per
/// (`tenant_id`, `event_id`) in input order, so two copies of one record inside a range insert
/// once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableRows {
    table: CoreTable,
    rows: Box<[CoreRow]>,
}

impl TableRows {
    /// Splits `rows` by table, keeping the first row per (`tenant_id`, `event_id`) of each
    /// table in input order. One group per table that has rows, sorted by table.
    pub fn group(rows: impl IntoIterator<Item = CoreRow>) -> Vec<Self> {
        let mut seen = FxHashSet::default();
        let mut tables: BTreeMap<CoreTable, Vec<CoreRow>> = BTreeMap::new();
        for row in rows {
            let header = row.header();
            if seen.insert((row.table(), header.tenant_id, header.event_id)) {
                tables.entry(row.table()).or_default().push(row);
            }
        }
        tables
            .into_iter()
            .map(|(table, rows)| Self {
                table,
                rows: rows.into_boxed_slice(),
            })
            .collect()
    }

    /// The table every row belongs to.
    pub const fn table(&self) -> CoreTable {
        self.table
    }

    /// The rows, never empty, in input order.
    pub fn rows(&self) -> &[CoreRow] {
        &self.rows
    }

    /// The rows, never empty, in input order, moved out of the group.
    pub fn into_rows(self) -> Box<[CoreRow]> {
        self.rows
    }
}

/// Serde for an optional value stored as an empty string when absent, as ClickHouse
/// `LowCardinality(String)` columns hold unknown hosts and harness versions.
mod empty_as_none {
    use std::fmt::Display;
    use std::str::FromStr;

    use serde::{Deserialize, Deserializer, Serializer};

    #[expect(
        clippy::ref_option,
        reason = "serde's `with` passes the field by reference"
    )]
    pub(super) fn serialize<T: Display, S: Serializer>(
        value: &Option<T>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(value) => serializer.collect_str(value),
            None => serializer.serialize_str(""),
        }
    }

    pub(super) fn deserialize<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
    where
        T: FromStr<Err: Display>,
        D: Deserializer<'de>,
    {
        let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        if text.is_empty() {
            return Ok(None);
        }
        text.parse().map(Some).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use chrono::{DateTime, TimeZone, Utc};
    use serde::de::DeserializeOwned;
    use uuid::Uuid;

    use super::fixtures::{header, id, id_in, session_end, time};
    use super::{
        CoreRow, CoreTable, RowHeader, SessionEndRow, SessionRow, TableRows, TurnEndRow, artifact,
        compaction, error, extra_field, host, llm_call, message, quota, scry_metric, session,
        session_metric, span, tool_call, turn, uncounted,
    };
    use crate::test_util::row_json;
    use crate::{ContentMut, DataClass, StepStatus, TenantId};

    #[test]
    fn table_rows_keep_the_first_row_per_id_and_one_group_per_table() {
        let other_tenant = CoreRow::SessionEnd(Box::new(SessionEndRow {
            header: RowHeader {
                tenant_id: TenantId::from_uuid(Uuid::from_u128(8)),
                ..header(CoreTable::SessionEnd, "s-1")
            },
            session_id: id("s-1"),
            end_time: time(9),
            status: StepStatus::Ok,
            reason: None,
        }));
        let turn_end = CoreRow::TurnEnd(Box::new(TurnEndRow {
            header: header(CoreTable::Turn, "t-1"),
            session_id: id("s-1"),
            turn_id: Some(id("t-1")),
            end_time: time(8),
            status: StepStatus::Ok,
            claude_code_fast_mode_state: None,
            codex_ttft_ms: None,
        }));
        let rows = [
            turn_end.clone(),
            session_end("s-2", 1),
            session_end("s-1", 1),
            session_end("s-1", 2),
            other_tenant.clone(),
            turn_end.clone(),
            session_end("s-2", 3),
        ];

        let groups = TableRows::group(rows);
        let tables: Vec<CoreTable> = groups.iter().map(TableRows::table).collect();
        assert_eq!(tables, [CoreTable::SessionEnd, CoreTable::TurnEnd]);
        assert_eq!(
            groups[0].rows(),
            [session_end("s-2", 1), session_end("s-1", 1), other_tenant]
        );
        assert_eq!(groups[1].rows(), [turn_end]);
    }

    #[test]
    fn an_end_names_its_session_and_both_survive_grouping() {
        let session = CoreRow::Session(Box::new(SessionRow {
            header: header(CoreTable::Session, "s-1"),
            native_id: "s-1".parse().expect("valid id"),
            harness: "synthetic".parse().expect("valid kind"),
            entrypoint: None,
            cwd: None,
            git_branch: None,
            codex_git_commit: None,
            git_repository_url: None,
            parent_session_id: None,
            root_session_id: None,
            relation: None,
            spawned_by: None,
            agent_type: None,
        }));
        let end = session_end("s-1", 1);
        assert_eq!(end.session_id(), session.session_id());

        let groups = TableRows::group([session.clone(), end.clone()]);
        let grouped: Vec<(CoreTable, &[CoreRow])> = groups
            .iter()
            .map(|group| (group.table(), group.rows()))
            .collect();
        assert_eq!(
            grouped,
            [
                (CoreTable::Session, &[session][..]),
                (CoreTable::SessionEnd, &[end][..])
            ]
        );
    }

    #[test]
    fn a_tool_call_fact_names_its_call_and_no_other_row_names_one() {
        let rows = one_row_per_table();
        let named: Vec<CoreTable> = rows
            .iter()
            .filter(|row| row.tool_call_id().is_some())
            .map(CoreRow::table)
            .collect();
        assert_eq!(
            named,
            [
                CoreTable::CodexToolCallCell,
                CoreTable::CodexToolCallItem,
                CoreTable::ToolCallEnd,
                CoreTable::ToolCallDecision,
                CoreTable::ToolCallOtel,
                CoreTable::ToolCallShell,
                CoreTable::ContentToolIo,
                CoreTable::ContentToolResults,
                CoreTable::ClaudeCodeToolHook,
                CoreTable::CodexToolHook,
            ]
        );

        // A facet sits under its call's `event_id`; a decision and a tool hook name it in a
        // column of their own, and a span only when it is the call's `tool` span, which the
        // fixture's permission check isn't.
        let call = id_in(CoreTable::ToolCall, "toolu-9");
        let end = tool_call::tests::tool_call_end_row();
        assert_eq!(
            CoreRow::ToolCallEnd(Box::new(end.clone())).tool_call_id(),
            Some(end.header.event_id)
        );
        let decision = tool_call::ToolCallDecisionRow {
            tool_call_id: call,
            ..tool_call::tests::tool_call_decision_row()
        };
        assert_eq!(
            CoreRow::ToolCallDecision(Box::new(decision)).tool_call_id(),
            Some(call)
        );
        let hook = tool_call::ClaudeCodeToolHookRow {
            tool_call_id: call,
            ..tool_call::tests::claude_code_tool_hook_row()
        };
        assert_eq!(
            CoreRow::ClaudeCodeToolHook(Box::new(hook)).tool_call_id(),
            Some(call)
        );
        let hook = tool_call::CodexToolHookRow {
            tool_call_id: call,
            ..tool_call::tests::codex_tool_hook_row()
        };
        assert_eq!(
            CoreRow::CodexToolHook(Box::new(hook)).tool_call_id(),
            Some(call)
        );
        let span = |kind| {
            CoreRow::ClaudeCodeSpan(Box::new(span::ClaudeCodeSpanRow {
                kind,
                step_event_id: Some(call),
                ..span::tests::claude_code_span_row()
            }))
            .tool_call_id()
        };
        assert_eq!(span(span::ClaudeCodeSpanKind::Tool), Some(call));
        for kind in [
            span::ClaudeCodeSpanKind::LlmRequest,
            span::ClaudeCodeSpanKind::PermissionCheck,
            span::ClaudeCodeSpanKind::Interaction,
        ] {
            assert_eq!(span(kind), None, "{kind}");
        }
    }

    /// One row of each core table, from its round-trip test, with every optional time set and
    /// no text that reads as a time.
    fn one_row_per_table() -> Vec<CoreRow> {
        vec![
            CoreRow::Session(Box::new(session::tests::session_row())),
            CoreRow::SessionEnd(Box::new(session::tests::session_end_row())),
            CoreRow::Turn(Box::new(turn::tests::turn_row())),
            CoreRow::TurnEnd(Box::new(turn::tests::turn_end_row())),
            CoreRow::LlmCall(Box::new(llm_call::tests::llm_call_row())),
            CoreRow::LlmCallOtel(Box::new(llm_call::tests::llm_call_otel_row())),
            CoreRow::AntigravityGeneration(Box::new(llm_call::tests::generation_row())),
            CoreRow::ClaudeCodeLlmCallEnd(
                Box::new(llm_call::tests::claude_code_llm_call_end_row()),
            ),
            CoreRow::ClaudeCodeLlmCallIteration(Box::new(
                llm_call::tests::claude_code_llm_call_iteration_row(),
            )),
            CoreRow::ClaudeCodeApiRequest(Box::new(llm_call::tests::claude_code_api_request_row())),
            CoreRow::ContentClaudeCodeRequests(Box::new(
                llm_call::tests::content_claude_code_request_row(),
            )),
            CoreRow::ClaudeCodeRequestPart(Box::new(
                llm_call::tests::claude_code_request_part_row(),
            )),
            CoreRow::ContentClaudeCodeRequestParts(Box::new(
                llm_call::tests::content_claude_code_request_part_row(),
            )),
            CoreRow::ClaudeCodeModelFallback(Box::new(
                llm_call::tests::claude_code_model_fallback_row(),
            )),
            CoreRow::ClaudeCodeSpan(Box::new(span::tests::claude_code_span_row())),
            CoreRow::CodexLlmCallSpan(Box::new(llm_call::tests::codex_llm_call_span_row())),
            CoreRow::CodexTurnCost(Box::new(turn::tests::codex_turn_cost_row())),
            CoreRow::CodexToolCallCell(Box::new(tool_call::tests::codex_tool_call_cell_row())),
            CoreRow::CodexToolCallItem(Box::new(tool_call::tests::codex_tool_call_item_row())),
            CoreRow::SessionBilling(Box::new(session::tests::session_billing_row())),
            CoreRow::SessionOrchestrator(Box::new(session::tests::session_orchestrator_row())),
            CoreRow::SessionHook(Box::new(session::tests::session_hook_row())),
            CoreRow::SessionEvent(Box::new(session::tests::session_event_row())),
            CoreRow::Message(Box::new(message::tests::message_row())),
            CoreRow::ContentMessages(Box::new(message::tests::content_message_row())),
            CoreRow::ToolCall(Box::new(tool_call::tests::tool_call_row())),
            CoreRow::ToolCallEnd(Box::new(tool_call::tests::tool_call_end_row())),
            CoreRow::ToolCallDecision(Box::new(tool_call::tests::tool_call_decision_row())),
            CoreRow::ToolCallOtel(Box::new(tool_call::tests::tool_call_otel_row())),
            CoreRow::ToolCallShell(Box::new(tool_call::tests::tool_call_shell_row())),
            CoreRow::ContentToolIo(Box::new(tool_call::tests::content_tool_io_row())),
            CoreRow::ContentToolResults(Box::new(tool_call::tests::content_tool_result_row())),
            CoreRow::Wait(Box::new(tool_call::tests::wait_row())),
            CoreRow::WaitEnd(Box::new(tool_call::tests::wait_end_row())),
            CoreRow::HookRun(Box::new(tool_call::tests::hook_run_row())),
            CoreRow::ClaudeCodeHookEventRun(Box::new(
                tool_call::tests::claude_code_hook_event_run_row(),
            )),
            CoreRow::ClaudeCodeToolHook(Box::new(tool_call::tests::claude_code_tool_hook_row())),
            CoreRow::CodexToolHook(Box::new(tool_call::tests::codex_tool_hook_row())),
            CoreRow::Compaction(Box::new(compaction::tests::compaction_row())),
            CoreRow::Error(Box::new(error::tests::error_row())),
            CoreRow::ContentErrors(Box::new(error::tests::content_error_row())),
            CoreRow::ContentExtraFields(Box::new(extra_field::tests::content_extra_field_row())),
            CoreRow::UncountedRecord(Box::new(uncounted::tests::uncounted_record_row())),
            CoreRow::CallCopy(Box::new(super::call_copy::tests::call_copy_row())),
            CoreRow::QuotaSample(Box::new(quota::tests::quota_sample_row())),
            CoreRow::ScryMetric(Box::new(scry_metric::tests::scry_metric_row())),
            CoreRow::Host(Box::new(host::tests::host_row())),
            CoreRow::SessionMetric(Box::new(session_metric::tests::session_metric_row())),
            CoreRow::Artifact(Box::new(artifact::tests::artifact_row())),
        ]
    }

    #[test]
    fn a_row_with_any_time_clickhouse_cant_store_has_unstorable_times() {
        let rows = one_row_per_table();
        let tables: Vec<CoreTable> = rows.iter().map(CoreRow::table).collect();
        assert_eq!(tables, CoreTable::ALL);

        // Just past either end of what a `DateTime64(9)` holds.
        let unstorable = [
            Utc.with_ymd_and_hms(1677, 9, 21, 0, 0, 0),
            Utc.with_ymd_and_hms(2262, 4, 12, 0, 0, 0),
        ]
        .map(|at| {
            serde_json::to_value(at.single().expect("a valid UTC time")).expect("serializes")
        });

        // Every column whose value reads as a time is one `has_storable_times` checks, so a
        // time column added to a row fails here until `own_times` lists it.
        for row in rows {
            assert!(row.has_storable_times(), "{row:?}");
            let json = row_json(&row);
            let times: Vec<&String> = json
                .as_object()
                .expect("a JSON object")
                .iter()
                .filter(|(_, value)| {
                    value
                        .as_str()
                        .is_some_and(|text| text.parse::<DateTime<Utc>>().is_ok())
                })
                .map(|(column, _)| column)
                .collect();
            let own_times = row.own_times().into_iter().flatten().count();
            assert_eq!(times.len(), 1 + own_times, "{row:?}");
            for column in &times {
                for far in &unstorable {
                    let mut json = json.clone();
                    json[column.as_str()] = far.clone();
                    let far_row = row_from_json(row.table(), json);
                    assert!(!far_row.has_storable_times(), "{column}: {far_row:?}");
                }
            }
        }
    }

    /// The `table` row `json` holds.
    fn row_from_json(table: CoreTable, json: serde_json::Value) -> CoreRow {
        fn read<T: DeserializeOwned>(json: serde_json::Value) -> Box<T> {
            serde_json::from_value(json).expect("a core row deserializes")
        }
        match table {
            CoreTable::Session => CoreRow::Session(read(json)),
            CoreTable::SessionEnd => CoreRow::SessionEnd(read(json)),
            CoreTable::Turn => CoreRow::Turn(read(json)),
            CoreTable::TurnEnd => CoreRow::TurnEnd(read(json)),
            CoreTable::LlmCall => CoreRow::LlmCall(read(json)),
            CoreTable::LlmCallOtel => CoreRow::LlmCallOtel(read(json)),
            CoreTable::AntigravityGeneration => CoreRow::AntigravityGeneration(read(json)),
            CoreTable::ClaudeCodeLlmCallEnd => CoreRow::ClaudeCodeLlmCallEnd(read(json)),
            CoreTable::ClaudeCodeLlmCallIteration => {
                CoreRow::ClaudeCodeLlmCallIteration(read(json))
            }
            CoreTable::ClaudeCodeApiRequest => CoreRow::ClaudeCodeApiRequest(read(json)),
            CoreTable::ContentClaudeCodeRequests => CoreRow::ContentClaudeCodeRequests(read(json)),
            CoreTable::ClaudeCodeRequestPart => CoreRow::ClaudeCodeRequestPart(read(json)),
            CoreTable::ContentClaudeCodeRequestParts => {
                CoreRow::ContentClaudeCodeRequestParts(read(json))
            }
            CoreTable::ClaudeCodeModelFallback => CoreRow::ClaudeCodeModelFallback(read(json)),
            CoreTable::ClaudeCodeSpan => CoreRow::ClaudeCodeSpan(read(json)),
            CoreTable::CodexLlmCallSpan => CoreRow::CodexLlmCallSpan(read(json)),
            CoreTable::CodexTurnCost => CoreRow::CodexTurnCost(read(json)),
            CoreTable::CodexToolCallCell => CoreRow::CodexToolCallCell(read(json)),
            CoreTable::CodexToolCallItem => CoreRow::CodexToolCallItem(read(json)),
            CoreTable::SessionBilling => CoreRow::SessionBilling(read(json)),
            CoreTable::SessionOrchestrator => CoreRow::SessionOrchestrator(read(json)),
            CoreTable::SessionHook => CoreRow::SessionHook(read(json)),
            CoreTable::SessionEvent => CoreRow::SessionEvent(read(json)),
            CoreTable::Message => CoreRow::Message(read(json)),
            CoreTable::ContentMessages => CoreRow::ContentMessages(read(json)),
            CoreTable::ToolCall => CoreRow::ToolCall(read(json)),
            CoreTable::ToolCallEnd => CoreRow::ToolCallEnd(read(json)),
            CoreTable::ToolCallDecision => CoreRow::ToolCallDecision(read(json)),
            CoreTable::ToolCallOtel => CoreRow::ToolCallOtel(read(json)),
            CoreTable::ToolCallShell => CoreRow::ToolCallShell(read(json)),
            CoreTable::ContentToolIo => CoreRow::ContentToolIo(read(json)),
            CoreTable::ContentToolResults => CoreRow::ContentToolResults(read(json)),
            CoreTable::Wait => CoreRow::Wait(read(json)),
            CoreTable::WaitEnd => CoreRow::WaitEnd(read(json)),
            CoreTable::HookRun => CoreRow::HookRun(read(json)),
            CoreTable::ClaudeCodeHookEventRun => CoreRow::ClaudeCodeHookEventRun(read(json)),
            CoreTable::ClaudeCodeToolHook => CoreRow::ClaudeCodeToolHook(read(json)),
            CoreTable::CodexToolHook => CoreRow::CodexToolHook(read(json)),
            CoreTable::Compaction => CoreRow::Compaction(read(json)),
            CoreTable::Error => CoreRow::Error(read(json)),
            CoreTable::ContentErrors => CoreRow::ContentErrors(read(json)),
            CoreTable::ContentExtraFields => CoreRow::ContentExtraFields(read(json)),
            CoreTable::CallCopy => CoreRow::CallCopy(read(json)),
            CoreTable::UncountedRecord => CoreRow::UncountedRecord(read(json)),
            CoreTable::QuotaSample => CoreRow::QuotaSample(read(json)),
            CoreTable::ScryMetric => CoreRow::ScryMetric(read(json)),
            CoreTable::Host => CoreRow::Host(read(json)),
            CoreTable::SessionMetric => CoreRow::SessionMetric(read(json)),
            CoreTable::Artifact => CoreRow::Artifact(read(json)),
        }
    }

    #[test]
    fn a_rows_content_is_its_tables_content_columns_and_its_secrets_column() {
        for mut row in one_row_per_table() {
            let table = row.table();
            let json = row_json(&row);
            let column_text = |class| -> Vec<String> {
                table
                    .columns()
                    .filter(|column| column.class == class)
                    .map(|column| json[column.name].to_string())
                    .collect()
            };
            let (content, secret) = (
                column_text(DataClass::Content),
                column_text(DataClass::Secret),
            );
            match row.content_mut() {
                Some(ContentMut { texts, secrets }) => {
                    let texts: Vec<String> = texts
                        .iter()
                        .map(|text| serde_json::json!(**text).to_string())
                        .collect();
                    assert_eq!(texts, content, "{table}");
                    assert_eq!(secret, [serde_json::json!(*secrets).to_string()], "{table}");
                }
                None => assert_eq!((content.len(), secret.len()), (0, 0), "{table}"),
            }
        }
    }

    #[test]
    fn a_rows_labels_are_its_titles_branches_hook_commands_and_artifact_addresses() {
        let labels = |mut row: CoreRow| -> Vec<String> {
            row.labels_mut().map(|label| label.to_string()).collect()
        };
        let orchestrated = session::tests::session_orchestrator_row();
        let named = [&orchestrated.thread_title, &orchestrated.git_branch];
        let expected: Vec<String> = named
            .into_iter()
            .flatten()
            .map(ToString::to_string)
            .collect();
        assert_eq!(expected.len(), 2);
        assert_eq!(
            labels(CoreRow::SessionOrchestrator(Box::new(orchestrated))),
            expected
        );

        let run = tool_call::tests::hook_run_row();
        let command = run.command.as_deref().expect("a command").to_owned();
        assert_eq!(labels(CoreRow::HookRun(Box::new(run))), [command]);

        let mut published = artifact::tests::artifact_row();
        published.title = Some("Add auth".into());
        let url = published.url.to_string();
        assert_eq!(
            labels(CoreRow::Artifact(Box::new(published))),
            [url, "Add auth".to_owned()]
        );
    }

    // The review copy of every core table's columns and data classes, the tables no
    // normalizer writes last.
    #[test]
    fn columns_by_table() {
        let mut text = String::new();
        for (table, columns) in crate::test_util::tables() {
            writeln!(text, "{table}").expect("writing to a String");
            for column in columns {
                writeln!(text, "  {} {}", column.name, column.class).expect("writing to a String");
            }
        }
        insta::assert_snapshot!(text);
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    //! Synthetic rows for the round-trip tests.

    use std::collections::BTreeMap;

    use chrono::{DateTime, TimeZone, Utc};
    use uuid::Uuid;

    use super::{CoreRow, RowHeader, SessionEndRow, StepHeader, StepStatus};
    use crate::{
        Column, CoreTable, Entity, EventId, HarnessKind, HostId, Owner, RawRef, RawTable,
        SessionRow, TenantId, TurnRow,
    };

    pub(crate) fn time(second: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, second)
            .single()
            .expect("a valid UTC time")
            .checked_add_signed(chrono::TimeDelta::nanoseconds(123_456_789))
            .expect("in range")
    }

    /// The id of the synthetic harness's `E` with native id `native`.
    pub(crate) fn id<E: Entity>(native: &str) -> EventId<E> {
        id_in(E::TABLE, native).retype()
    }

    /// The id of the synthetic harness's `table` row with native id `native`.
    pub(crate) fn id_in(table: CoreTable, native: &str) -> EventId {
        let synthetic: HarnessKind = "synthetic".parse().expect("valid kind");
        let native = native.parse().expect("valid native id");
        EventId::derive_in(table, Owner::Harness(&synthetic), &[&native])
    }

    pub(crate) fn header(table: CoreTable, native: &str) -> RowHeader {
        RowHeader {
            tenant_id: TenantId::from_uuid(Uuid::from_u128(7)),
            event_id: id_in(table, native),
            ts: time(5),
            host: Some(HostId::from_uuid(Uuid::from_u128(9))),
            stream: "synthetic.transcript".parse().expect("valid stream"),
            harness_version: None,
            normalizer_version: 1,
            raw_ref: RawRef {
                table: RawTable::Logs,
                block: 1201,
                offset: 3,
            },
            attributes: BTreeMap::from([("synthetic.flag".to_owned(), "on".to_owned())]),
        }
    }

    /// A `core_session_end` row of session `native`, written by `normalizer_version`.
    pub(crate) fn session_end(native: &str, normalizer_version: u32) -> CoreRow {
        CoreRow::SessionEnd(Box::new(SessionEndRow {
            header: RowHeader {
                normalizer_version,
                ..header(CoreTable::SessionEnd, native)
            },
            session_id: id(native),
            end_time: time(9),
            status: StepStatus::Ok,
            reason: None,
        }))
    }

    pub(crate) fn step() -> StepHeader {
        StepHeader {
            session_id: id::<SessionRow>("s-1"),
            root_session_id: None,
            turn_id: Some(id::<TurnRow>("t-1")),
            parent_event_id: None,
            start_time: time(1),
            end_time: Some(time(4)),
            status: StepStatus::Ok,
            trace_id: Some(
                "0af7651916cd43dd8448eb211c80319c"
                    .parse()
                    .expect("valid trace id"),
            ),
            span_id: None,
        }
    }

    /// Round-trips `row` through JSON and checks that its fields are the table's columns.
    pub(crate) fn assert_round_trip<T>(table: CoreTable, row: &T)
    where
        T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
    {
        assert_round_trip_in(table.as_str(), table.columns(), row);
    }

    /// Round-trips `row` through JSON and checks that its fields are `columns` of `table`.
    pub(crate) fn assert_round_trip_in<T>(
        table: &str,
        columns: impl Iterator<Item = Column>,
        row: &T,
    ) where
        T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
    {
        let json = serde_json::to_value(row).expect("serializes");
        let back: T = serde_json::from_value(json.clone()).expect("deserializes");
        assert_eq!(&back, row);

        let fields: Vec<&str> = json
            .as_object()
            .expect("a JSON object")
            .keys()
            .map(String::as_str)
            .collect();
        let mut columns: Vec<&str> = columns.map(|column| column.name).collect();
        columns.sort_unstable();
        assert_eq!(
            fields, columns,
            "{table}: serde fields and declared columns differ"
        );
    }
}
