//! One `clickhouse::Row` struct per table, converted from and to the `scry-schema` row type with
//! `From`, so only this crate compiles the database client.
//!
//! Fields keep the schema's newtypes, which serde reads and writes as their text, so a
//! stored value that breaks a newtype's rules fails the read. Ids, tenants and times go
//! through the `with` modules below, because ClickHouse stores them as bytes and integers.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use clickhouse::Row;
use clickhouse::serde::chrono::datetime64::nanos;
use scry_schema::{
    AgentType, AntigravityGenerationRow, ApiErrorCode, ArgumentsDigest, ArtifactColumns,
    ArtifactKind, ArtifactRow, AuthMode, BashCommandClass, BatchEntry, CallCopyKind, CallCopyRow,
    CallOrigin, CaptureSetting, ClaudeCodeApiRequestId, ClaudeCodeApiRequestRow,
    ClaudeCodeAttribution, ClaudeCodeHookEventRunRow, ClaudeCodeLlmCallEndRow,
    ClaudeCodeLlmCallIterationRow, ClaudeCodeModelFallbackRow, ClaudeCodeRequestPartKind,
    ClaudeCodeRequestPartRow, ClaudeCodeSpanKind, ClaudeCodeSpanRow, ClaudeCodeToolHookEvent,
    ClaudeCodeToolHookRow, CodexCellId, CodexCellRole, CodexLlmCallSpanRow, CodexPlanType,
    CodexSpanKind, CodexToolCallCellRow, CodexToolCallItemRow, CodexToolHookRow, CodexTurnCostRow,
    CompactionRow, CompactionTrigger, ContentClaudeCodeRequestPartRow, ContentClaudeCodeRequestRow,
    ContentErrorRow, ContentExtraFieldRow, ContentMessageRow, ContentToolIoRow,
    ContentToolResultRow, DecisionSource, Entrypoint, ErrorClass, ErrorFingerprint, ErrorRow,
    EventId, ExtId, FastModeState, HarnessKind, HarnessVersion, HookEvent, HookRunRow, HostId,
    HostName, HostPath, HostRow, InferenceGeo, Link, LinkRow, LinkerId, LlmCallId, LlmCallOtelRow,
    LlmCallRow, MessageRole, MessageRow, MetricPointColumns, ModelFallbackScope, ModelId, NativeId,
    NormalizerId, OtelMetricName, PermissionDecision, PipelineRangeRow, PointValue, Provider,
    QuotaSampleRow, QuotaSource, QuotaWindow, RawRef, RawTable, ReasoningEffort, RecordKind,
    Relation, RequestBase, RowHeader, ScryMetricRow, ServiceTier, SessionBillingRow,
    SessionBlockRow, SessionEndRow, SessionEventKind, SessionEventRow, SessionHookRow, SessionId,
    SessionMetricRow, SessionOrchestratorRow, SessionRow, Sha256Hash, ShellParseStatus, ShellStage,
    SkillName, SpanId, Speed, StepHeader, StepStatus, StreamName, Temporality, TenantId,
    TokenBuckets, TokenCheck, ToolCallDecisionRow, ToolCallEndRow, ToolCallOtelRow, ToolCallRow,
    ToolCallShellRow, ToolCategory, ToolKind, ToolName, TraceId, TraceParentSource, TurnEndRow,
    TurnId, TurnRow, TurnStarter, UncountedReason, UncountedRecordRow, UnitDigest, UsageSource,
    WaitEndRow, WaitKind, WaitRow, Withheld,
};
use serde::{Deserialize, Serialize};

/// The `kind` of a batch's header row. `scry-schema` keeps its own copy private; the test
/// `link_rows_store_what_the_schema_serializes` holds the two equal.
const HEADER_KIND: &str = "batch";

/// A `header_struct!` whose columns after the entity header are the step header's, then the table's
/// own.
macro_rules! step_struct {
    (
        $(#[$meta:meta])*
        $name:ident { $( $(#[$fmeta:meta])* $field:ident: $ty:ty, )* }
    ) => {
        header_struct! {
            $(#[$meta])*
            $name {
                #[serde(with = "id")]
                session_id: SessionId,
                #[serde(with = "id::option")]
                root_session_id: Option<SessionId>,
                #[serde(with = "id::option")]
                turn_id: Option<TurnId>,
                #[serde(with = "id::option")]
                parent_event_id: Option<EventId>,
                #[serde(with = "nanos")]
                start_time: DateTime<Utc>,
                #[serde(with = "nanos::option")]
                end_time: Option<DateTime<Utc>>,
                status: StepStatus,
                trace_id: Option<TraceId>,
                span_id: Option<SpanId>,
                $( $(#[$fmeta])* $field: $ty, )*
            }
        }

        impl $name {
            fn take_step(&mut self) -> StepHeader {
                StepHeader {
                    session_id: self.session_id,
                    root_session_id: self.root_session_id,
                    turn_id: self.turn_id,
                    parent_event_id: self.parent_event_id,
                    start_time: self.start_time,
                    end_time: self.end_time,
                    status: self.status,
                    trace_id: self.trace_id.take(),
                    span_id: self.span_id.take(),
                }
            }
        }
    };
}

/// The columns every entity row carries, in table order, then the table's own.
macro_rules! header_struct {
    (
        $(#[$meta:meta])*
        $name:ident { $( $(#[$fmeta:meta])* $field:ident: $ty:ty, )* }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Row, Serialize, Deserialize)]
        pub(crate) struct $name {
            #[serde(with = "tenant")]
            tenant_id: TenantId,
            #[serde(with = "id")]
            event_id: EventId,
            #[serde(with = "nanos")]
            ts: DateTime<Utc>,
            #[serde(with = "empty_as_none")]
            host: Option<HostId>,
            stream: StreamName,
            #[serde(with = "empty_as_none")]
            harness_version: Option<HarnessVersion>,
            normalizer_version: u32,
            raw_ref: (RawTable, u64, u64),
            attributes: BTreeMap<String, String>,
            $( $(#[$fmeta])* $field: $ty, )*
        }

        impl $name {
            fn take_header(&mut self) -> RowHeader {
                let (table, block, offset) = self.raw_ref;
                RowHeader {
                    tenant_id: self.tenant_id,
                    event_id: self.event_id,
                    ts: self.ts,
                    host: self.host.take(),
                    stream: self.stream.clone(),
                    harness_version: self.harness_version.take(),
                    normalizer_version: self.normalizer_version,
                    raw_ref: RawRef { table, block, offset },
                    attributes: std::mem::take(&mut self.attributes),
                }
            }
        }
    };
}

header_struct! {
    /// A `core_session` row.
    Session {
        native_id: NativeId,
        harness: HarnessKind,
        entrypoint: Option<Entrypoint>,
        cwd: Option<HostPath>,
        git_branch: Option<Box<str>>,
        codex_git_commit: Option<Box<str>>,
        git_repository_url: Option<Box<str>>,
        #[serde(with = "id::option")]
        parent_session_id: Option<SessionId>,
        #[serde(with = "id::option")]
        root_session_id: Option<SessionId>,
        relation: Option<Relation>,
        #[serde(with = "id::option")]
        spawned_by: Option<EventId>,
        agent_type: Option<AgentType>,
    }
}

header_struct! {
    /// A `core_session_end` row.
    SessionEnd {
        #[serde(with = "id")]
        session_id: SessionId,
        #[serde(with = "nanos")]
        end_time: DateTime<Utc>,
        status: StepStatus,
        reason: Option<Box<str>>,
    }
}

step_struct! {
    /// A `core_turn` row.
    Turn {
        native_id: NativeId,
        started_by: Option<TurnStarter>,
        codex_model_context_window: Option<u64>,
    }
}

header_struct! {
    /// A `core_turn_end` row.
    TurnEnd {
        #[serde(with = "id")]
        session_id: SessionId,
        #[serde(with = "id::option")]
        turn_id: Option<TurnId>,
        #[serde(with = "nanos")]
        end_time: DateTime<Utc>,
        status: StepStatus,
        claude_code_fast_mode_state: Option<FastModeState>,
        codex_ttft_ms: Option<u64>,
    }
}

step_struct! {
    /// A `core_llm_call` row.
    LlmCall {
        request_id: NativeId,
        #[serde(with = "id::option")]
        claude_code_api_request_id: Option<ClaudeCodeApiRequestId>,
        claude_code_agent_id: Option<NativeId>,
        claude_code_agent_name: Option<AgentType>,
        source_offset: Option<u64>,
        requested_model: Option<ModelId>,
        served_model: Option<ModelId>,
        reasoning_effort: Option<ReasoningEffort>,
        input_uncached: Option<u64>,
        cache_read: Option<u64>,
        cache_write_5m: Option<u64>,
        cache_write_1h: Option<u64>,
        output: Option<u64>,
        output_reasoning: Option<u64>,
        service_tier: Option<ServiceTier>,
        claude_code_inference_geo: Option<InferenceGeo>,
        speed: Option<Speed>,
        requested_speed: Option<Speed>,
    }
}

header_struct! {
    /// A `core_llm_call_otel` row.
    LlmCallOtel {
        #[serde(with = "id")]
        session_id: SessionId,
        #[serde(with = "id::option")]
        turn_id: Option<TurnId>,
        duration_ms: Option<u64>,
        ttft_ms: Option<u64>,
        http_status: Option<u16>,
        requested_model: Option<ModelId>,
        reasoning_effort: Option<ReasoningEffort>,
        output_reasoning: Option<u64>,
        cost_reported_nano_usd: Option<u64>,
        service_tier: Option<ServiceTier>,
        requested_speed: Option<Speed>,
        account: Option<Box<str>>,
        user_email: Option<Box<str>>,
        claude_code_organization_id: Option<Box<str>>,
        claude_code_user_id: Option<Box<str>>,
        person: Option<Box<str>>,
        claude_code_skill_name: Option<Box<str>>,
        claude_code_mcp_server_name: Option<Box<str>>,
        claude_code_mcp_tool_name: Option<Box<str>>,
        claude_code_agent_name: Option<AgentType>,
        claude_code_plugin_name: Option<Box<str>>,
        check_input_uncached: Option<u64>,
        check_cache_read: Option<u64>,
        check_cache_write_5m: Option<u64>,
        check_cache_write_1h: Option<u64>,
        check_output: Option<u64>,
    }
}

header_struct! {
    /// A `core_claude_code_llm_call_end` row.
    ClaudeCodeLlmCallEnd {
        #[serde(with = "id")]
        session_id: SessionId,
        #[serde(with = "id::option")]
        turn_id: Option<TurnId>,
        stop_reason: Box<str>,
        output: Option<u64>,
        output_reasoning: Option<u64>,
    }
}

header_struct! {
    /// A `core_claude_code_llm_call_iteration` row.
    ClaudeCodeLlmCallIteration {
        #[serde(with = "id")]
        session_id: SessionId,
        #[serde(with = "id::option")]
        turn_id: Option<TurnId>,
        #[serde(with = "id")]
        parent_event_id: LlmCallId,
        iteration: u32,
        model: Option<ModelId>,
        input_uncached: Option<u64>,
        cache_read: Option<u64>,
        cache_write_5m: Option<u64>,
        cache_write_1h: Option<u64>,
        output: Option<u64>,
    }
}

header_struct! {
    /// A `core_claude_code_api_request` row.
    ClaudeCodeApiRequest {
        #[serde(with = "id")]
        session_id: SessionId,
        agent_id: Option<NativeId>,
        source_offset: u64,
        request_digest: Option<NativeId>,
        requested_speed: Option<Speed>,
        query_source: Option<Box<str>>,
        #[serde(with = "id::option")]
        base: Option<ClaudeCodeApiRequestId>,
        keep: u32,
        tail: Box<[[u8; 32]]>,
        shape_hash: Option<[u8; 32]>,
        withheld: Box<[Box<str>]>,
    }
}

header_struct! {
    /// A `core_content_claude_code_requests` row.
    ContentClaudeCodeRequest {
        #[serde(with = "id")]
        session_id: SessionId,
        params: Box<str>,
        cache_control: Box<str>,
        secrets: Box<[Box<str>]>,
    }
}

header_struct! {
    /// A `core_claude_code_request_part` row.
    ClaudeCodeRequestPart {
        #[serde(with = "id")]
        session_id: SessionId,
        kind: ClaudeCodeRequestPartKind,
        hash: [u8; 32],
    }
}

header_struct! {
    /// A `core_content_claude_code_request_parts` row.
    ContentClaudeCodeRequestPart {
        #[serde(with = "id")]
        session_id: SessionId,
        body: Box<str>,
        secrets: Box<[Box<str>]>,
    }
}

header_struct! {
    /// A `core_claude_code_model_fallback` row.
    ClaudeCodeModelFallback {
        #[serde(with = "id")]
        session_id: SessionId,
        #[serde(with = "id::option")]
        turn_id: Option<TurnId>,
        scope: ModelFallbackScope,
        original_model: Option<ModelId>,
        fallback_model: ModelId,
    }
}

header_struct! {
    /// A `core_claude_code_span` row.
    ClaudeCodeSpan {
        #[serde(with = "id")]
        session_id: SessionId,
        kind: ClaudeCodeSpanKind,
        trace_id: TraceId,
        span_id: SpanId,
        parent_span_id: Option<SpanId>,
        #[serde(with = "nanos")]
        start_time: DateTime<Utc>,
        #[serde(with = "nanos")]
        end_time: DateTime<Utc>,
        #[serde(with = "id::option")]
        step_event_id: Option<EventId>,
        provider: Option<Provider>,
        bash_command_class: Option<BashCommandClass>,
        permission_decision: Option<PermissionDecision>,
        decision_source: Option<DecisionSource>,
        interaction_sequence: Option<u64>,
        queued_send_count: Option<u64>,
        trace_parent_source: Option<TraceParentSource>,
    }
}

header_struct! {
    /// A `core_codex_llm_call_span` row.
    CodexLlmCallSpan {
        #[serde(with = "id::option")]
        session_id: Option<SessionId>,
        #[serde(with = "id::option")]
        turn_id: Option<TurnId>,
        kind: CodexSpanKind,
        trace_id: TraceId,
        span_id: SpanId,
        parent_span_id: Option<SpanId>,
        #[serde(with = "nanos")]
        start_time: DateTime<Utc>,
        #[serde(with = "nanos")]
        end_time: DateTime<Utc>,
        check_input_uncached: Option<u64>,
        check_cache_read: Option<u64>,
        check_cache_write_5m: Option<u64>,
        check_cache_write_1h: Option<u64>,
        check_output: Option<u64>,
    }
}

header_struct! {
    /// A `core_antigravity_generation` row.
    AntigravityGeneration {
        #[serde(with = "id")]
        session_id: SessionId,
        #[serde(with = "id")]
        llm_call_id: LlmCallId,
        #[serde(with = "nanos")]
        start_time: DateTime<Utc>,
        #[serde(with = "nanos")]
        end_time: DateTime<Utc>,
        ttft_ms: Option<u64>,
        output_reasoning: Option<u64>,
        response_model: Option<ModelId>,
    }
}

header_struct! {
    /// A `core_codex_turn_cost` row.
    CodexTurnCost {
        #[serde(with = "id")]
        session_id: SessionId,
        #[serde(with = "id")]
        turn_id: TurnId,
        cost_reported_nano_usd: u64,
        speed: Option<Speed>,
    }
}

header_struct! {
    /// A `core_session_billing` row.
    SessionBilling {
        provider: Option<Provider>,
        auth_mode: Option<AuthMode>,
        claude_code_fast_mode_state: Option<FastModeState>,
        claude_code_fast_mode_disabled_reason: Option<Box<str>>,
    }
}

header_struct! {
    /// A `core_session_orchestrator` row.
    SessionOrchestrator {
        #[serde(with = "id")]
        session_id: SessionId,
        orchestrator: ExtId,
        entrypoint: Entrypoint,
        thread_title: Option<Box<str>>,
        worktree: Option<HostPath>,
        git_branch: Option<Box<str>>,
        requested_model: Option<ModelId>,
        relation: Option<Relation>,
        #[serde(with = "id::option")]
        delegated_by: Option<SessionId>,
        #[serde(with = "nanos::option")]
        archived_at: Option<DateTime<Utc>>,
        #[serde(with = "nanos::option")]
        deleted_at: Option<DateTime<Utc>>,
        t3code_provider_instance: Option<Box<str>>,
        t3code_runtime_mode: Option<Box<str>>,
        t3code_interaction_mode: Option<Box<str>>,
        t3code_created_by: Option<Box<str>>,
        t3code_creation_source: Option<Box<str>>,
        t3code_is_side_chat: bool,
        #[serde(with = "nanos::option")]
        t3code_pinned_at: Option<DateTime<Utc>>,
        t3code_settled_override: Option<Box<str>>,
        #[serde(with = "nanos::option")]
        t3code_settled_at: Option<DateTime<Utc>>,
        #[serde(with = "nanos::option")]
        t3code_snoozed_until: Option<DateTime<Utc>>,
    }
}

header_struct! {
    /// A `core_session_hook` row.
    SessionHook {
        cwd: HostPath,
    }
}

header_struct! {
    /// A `core_session_event` row.
    SessionEvent {
        #[serde(with = "id")]
        session_id: SessionId,
        #[serde(with = "id::option")]
        turn_id: Option<TurnId>,
        kind: SessionEventKind,
        title: Option<Box<str>>,
    }
}

header_struct! {
    /// A `core_message` row.
    Message {
        #[serde(with = "id")]
        session_id: SessionId,
        #[serde(with = "id::option")]
        turn_id: Option<TurnId>,
        native_id: NativeId,
        #[serde(with = "id::option")]
        parent_event_id: Option<EventId>,
        role: MessageRole,
        is_injected: Option<bool>,
        claude_code_is_sidechain: Option<bool>,
        claude_code_is_api_error: Option<bool>,
        claude_code_agent_id: Option<NativeId>,
        source_offset: Option<u64>,
        #[serde(with = "id::option")]
        llm_call_id: Option<LlmCallId>,
        withheld_by: Option<CaptureSetting>,
        withheld_length: Option<u64>,
    }
}

header_struct! {
    /// A `core_content_messages` row.
    ContentMessage {
        #[serde(with = "id")]
        session_id: SessionId,
        blocks: Box<str>,
        text: Box<str>,
        secrets: Box<[Box<str>]>,
    }
}

step_struct! {
    /// A `core_tool_call` row.
    ToolCall {
        native_id: NativeId,
        name: ToolName,
        kind: ToolKind,
        category: Option<ToolCategory>,
        server: Option<Box<str>>,
        codex_namespace: Option<Box<str>>,
        skill_name: Option<SkillName>,
        requested_agent_type: Option<AgentType>,
        arguments_size_bytes: Option<u64>,
        arguments_digest: Option<ArgumentsDigest>,
    }
}

header_struct! {
    /// A `core_content_tool_io` row.
    ContentToolIo {
        #[serde(with = "id")]
        session_id: SessionId,
        arguments: Box<str>,
        secrets: Box<[Box<str>]>,
    }
}

header_struct! {
    /// A `core_tool_call_end` row.
    ToolCallEnd {
        #[serde(with = "id")]
        session_id: SessionId,
        #[serde(with = "id::option")]
        turn_id: Option<TurnId>,
        #[serde(with = "nanos")]
        end_time: DateTime<Utc>,
        status: StepStatus,
        result_size_bytes: Option<u64>,
        #[serde(with = "id::option")]
        spawned_session_id: Option<SessionId>,
        spawned_agent_type: Option<AgentType>,
        exit_code: Option<i32>,
        error_fingerprint: Option<ErrorFingerprint>,
    }
}

header_struct! {
    /// A `core_tool_call_decision` row.
    ToolCallDecision {
        #[serde(with = "id")]
        session_id: SessionId,
        #[serde(with = "id::option")]
        turn_id: Option<TurnId>,
        #[serde(with = "id")]
        tool_call_id: EventId,
        permission_decision: PermissionDecision,
        decision_source: DecisionSource,
    }
}

header_struct! {
    /// A `core_tool_call_otel` row.
    ToolCallOtel {
        #[serde(with = "id")]
        session_id: SessionId,
        #[serde(with = "id::option")]
        turn_id: Option<TurnId>,
        duration_ms: Option<u64>,
        codex_has_run: Option<bool>,
        claude_code_error_type: Option<ErrorClass>,
    }
}

header_struct! {
    /// A `core_tool_call_shell` row; each stage is a (program, subcommand) tuple, `(NULL, NULL)`
    /// when its program isn't known.
    ToolCallShell {
        #[serde(with = "id")]
        session_id: SessionId,
        parse_status: ShellParseStatus,
        stages: Box<[(Option<Box<str>>, Option<Box<str>>)]>,
    }
}

header_struct! {
    /// A `core_content_tool_results` row.
    ContentToolResult {
        #[serde(with = "id")]
        session_id: SessionId,
        result: Box<str>,
        secrets: Box<[Box<str>]>,
    }
}

header_struct! {
    /// A `core_codex_tool_call_cell` row.
    CodexToolCallCell {
        #[serde(with = "id")]
        session_id: SessionId,
        #[serde(with = "id")]
        turn_id: TurnId,
        cell_id: CodexCellId,
        role: CodexCellRole,
        status: Option<StepStatus>,
    }
}

header_struct! {
    /// A `core_codex_tool_call_item` row.
    CodexToolCallItem {
        #[serde(with = "id")]
        session_id: SessionId,
        #[serde(with = "id::option")]
        turn_id: Option<TurnId>,
        #[serde(with = "nanos")]
        end_time: DateTime<Utc>,
        status: Option<StepStatus>,
        exit_code: Option<i32>,
        duration_ms: Option<u64>,
        error_fingerprint: Option<ErrorFingerprint>,
        connector_id: Option<Box<str>>,
        plugin_id: Option<Box<str>>,
        app_name: Option<Box<str>>,
        action_name: Option<Box<str>>,
        link_id: Option<Box<str>>,
        read_only_hint: Option<bool>,
        #[serde(with = "id::option")]
        spawned_session_id: Option<SessionId>,
        result_size_bytes: Option<u64>,
    }
}

step_struct! {
    /// A `core_wait` row.
    Wait {
        kind: WaitKind,
    }
}

header_struct! {
    /// A `core_wait_end` row.
    WaitEnd {
        #[serde(with = "id")]
        session_id: SessionId,
        #[serde(with = "id::option")]
        turn_id: Option<TurnId>,
        #[serde(with = "nanos")]
        end_time: DateTime<Utc>,
        status: StepStatus,
        permission_decision: Option<PermissionDecision>,
        decision_source: Option<DecisionSource>,
    }
}

step_struct! {
    /// A `core_hook_run` row.
    HookRun {
        event: HookEvent,
        command: Option<Box<str>>,
        exit_code: Option<i32>,
        duration_ms: Option<u64>,
        error_fingerprint: Option<ErrorFingerprint>,
    }
}

header_struct! {
    /// A `core_claude_code_hook_event_run` row.
    ClaudeCodeHookEventRun {
        #[serde(with = "id")]
        session_id: SessionId,
        #[serde(with = "id::option")]
        turn_id: Option<TurnId>,
        event: HookEvent,
        match_query: Option<Box<str>>,
        #[serde(with = "nanos")]
        end_time: DateTime<Utc>,
        duration_ms: Option<u64>,
        hook_count: Option<u64>,
        success_count: Option<u64>,
        blocking_count: Option<u64>,
        non_blocking_error_count: Option<u64>,
        cancelled_count: Option<u64>,
        stdout_chars: Option<u64>,
        additional_context_chars: Option<u64>,
        system_message_chars: Option<u64>,
        initial_user_message_chars: Option<u64>,
        persisted_output_count: Option<u64>,
        is_managed_only: Option<bool>,
        is_safe_mode: Option<bool>,
    }
}

header_struct! {
    /// A `core_claude_code_tool_hook` row.
    ClaudeCodeToolHook {
        #[serde(with = "id")]
        session_id: SessionId,
        #[serde(with = "id::option")]
        turn_id: Option<TurnId>,
        #[serde(with = "id")]
        tool_call_id: EventId,
        event: ClaudeCodeToolHookEvent,
        #[serde(with = "nanos")]
        fired_at: DateTime<Utc>,
    }
}

header_struct! {
    /// A `core_codex_tool_hook` row.
    CodexToolHook {
        #[serde(with = "id")]
        session_id: SessionId,
        #[serde(with = "id::option")]
        turn_id: Option<TurnId>,
        #[serde(with = "id")]
        tool_call_id: EventId,
    }
}

step_struct! {
    /// A `core_compaction` row.
    Compaction {
        trigger: Option<CompactionTrigger>,
        #[serde(with = "id::option")]
        llm_call_id: Option<LlmCallId>,
        tokens_before: Option<u64>,
        tokens_after: Option<u64>,
        tokens_after_estimated: Option<u64>,
    }
}

header_struct! {
    /// A `core_error` row. Named for its table, since its `error_fingerprint` column would
    /// repeat `Error`.
    CoreError {
        #[serde(with = "id")]
        session_id: SessionId,
        #[serde(with = "id::option")]
        turn_id: Option<TurnId>,
        #[serde(with = "id::option")]
        llm_call_id: Option<LlmCallId>,
        class: Option<ErrorClass>,
        http_status: Option<u16>,
        api_error_code: Option<ApiErrorCode>,
        error_fingerprint: Option<ErrorFingerprint>,
        provider: Option<Provider>,
        is_retryable: Option<bool>,
        requested_speed: Option<Speed>,
        is_cost_unknown: bool,
        claude_code_agent_id: Option<NativeId>,
        source_offset: Option<u64>,
    }
}

header_struct! {
    /// A `core_content_errors` row.
    ContentError {
        #[serde(with = "id")]
        session_id: SessionId,
        message_template: Box<str>,
        secrets: Box<[Box<str>]>,
    }
}

header_struct! {
    /// A `core_content_extra_fields` row.
    ContentExtraField {
        #[serde(with = "id::option")]
        session_id: Option<SessionId>,
        record_kind: RecordKind,
        path: Box<str>,
        value: Box<str>,
        value_length: u64,
        secrets: Box<[Box<str>]>,
    }
}

header_struct! {
    /// A `core_call_copy` row.
    CallCopy {
        #[serde(with = "id")]
        session_id: SessionId,
        #[serde(with = "id")]
        source_id: EventId,
        kind: CallCopyKind,
        #[serde(with = "id::option")]
        call_id: Option<EventId>,
        message_key: u32,
        line_key: u32,
        source_offset: Option<u64>,
        part: u32,
        model: Option<ModelId>,
        input_uncached: Option<u64>,
        cache_read: Option<u64>,
        cache_write_5m: Option<u64>,
        cache_write_1h: Option<u64>,
        output: Option<u64>,
        cache_write_unspecified: Option<u64>,
        output_reasoning: u64,
        source: UsageSource,
        origin: CallOrigin,
        is_finished: bool,
        #[serde(with = "id::option")]
        copied_from: Option<SessionId>,
        speed: Option<Speed>,
        service_tier: Option<ServiceTier>,
        region: Option<InferenceGeo>,
    }
}

header_struct! {
    /// A `core_uncounted_record` row.
    UncountedRecord {
        #[serde(with = "id::option")]
        session_id: Option<SessionId>,
        record_kind: Option<RecordKind>,
        #[serde(with = "id::option")]
        llm_call_id: Option<LlmCallId>,
        reason: UncountedReason,
        file: Option<HostPath>,
        line: Option<u64>,
        source_offset: Option<u64>,
    }
}

header_struct! {
    /// A `core_quota_sample` row.
    QuotaSample {
        harness: HarnessKind,
        #[serde(with = "id::option")]
        session_id: Option<SessionId>,
        account: Option<Box<str>>,
        window: QuotaWindow,
        window_minutes: Option<u64>,
        used_basis_points: Option<u32>,
        #[serde(with = "nanos::option")]
        resets_at: Option<DateTime<Utc>>,
        #[serde(with = "nanos")]
        fetched_at: DateTime<Utc>,
        source: QuotaSource,
        claude_code_extra_usage_used_cents: Option<u64>,
        claude_code_extra_usage_is_enabled: Option<bool>,
        claude_code_extra_usage_disabled_reason: Option<Box<str>>,
        claude_code_extra_usage_is_spend_limit_reached: Option<bool>,
        claude_code_extra_usage_is_user_disabled: Option<bool>,
        claude_code_extra_usage_monthly_limit_cents: Option<u64>,
        claude_code_extra_usage_currency: Option<Box<str>>,
        codex_is_ordinary_usage_allowed: Option<bool>,
        codex_has_credits: Option<bool>,
        codex_plan_type: Option<CodexPlanType>,
    }
}

header_struct! {
    /// A `core_scry_metric` row.
    ScryMetric {
        #[serde(with = "id::option")]
        session_id: Option<SessionId>,
        metric: OtelMetricName,
        unit: Box<str>,
        temporality: Option<Temporality>,
        is_monotonic: bool,
        #[serde(with = "nanos::option")]
        series_start: Option<DateTime<Utc>>,
        count: Option<u64>,
        value: PointValue,
        metric_attributes: BTreeMap<String, String>,
    }
}

header_struct! {
    /// A `core_host` row.
    Host {
        #[serde(with = "id::option")]
        session_id: Option<SessionId>,
        name: HostName,
    }
}

header_struct! {
    /// A `core_session_metric` row.
    SessionMetric {
        #[serde(with = "id")]
        session_id: SessionId,
        metric: OtelMetricName,
        temporality: Option<Temporality>,
        is_monotonic: bool,
        #[serde(with = "nanos::option")]
        series_start: Option<DateTime<Utc>>,
        count: Option<u64>,
        value: PointValue,
        metric_attributes: BTreeMap<String, String>,
    }
}

header_struct! {
    /// A `core_artifact` row, its artifact's [`ArtifactColumns`] flat. Named for its table, since
    /// `Artifact` is the schema's.
    CoreArtifact {
        #[serde(with = "id")]
        session_id: SessionId,
        kind: ArtifactKind,
        url: Box<str>,
        repository: Option<Box<str>>,
        number: Option<u64>,
        title: Option<Box<str>>,
    }
}

/// Builds a `step_struct!` row from a `RowHeader`, its `StepHeader` and its own fields.
macro_rules! with_step_header {
    ($name:ident, $header:expr, $step:expr, { $($field:ident: $value:expr),* $(,)? }) => {{
        let StepHeader {
            session_id,
            root_session_id,
            turn_id,
            parent_event_id,
            start_time,
            end_time,
            status,
            trace_id,
            span_id,
        } = $step.clone();
        with_header!($name, $header, {
            session_id: session_id,
            root_session_id: root_session_id,
            turn_id: turn_id,
            parent_event_id: parent_event_id,
            start_time: start_time,
            end_time: end_time,
            status: status,
            trace_id: trace_id,
            span_id: span_id,
            $($field: $value,)*
        })
    }};
}

/// Builds a row struct from a `RowHeader` and its own fields.
macro_rules! with_header {
    ($name:ident, $header:expr, { $($field:ident: $value:expr),* $(,)? }) => {{
        let RowHeader {
            tenant_id,
            event_id,
            ts,
            host,
            stream,
            harness_version,
            normalizer_version,
            raw_ref: RawRef { table, block, offset },
            attributes,
        } = $header.clone();
        $name {
            tenant_id,
            event_id,
            ts,
            host,
            stream,
            harness_version,
            normalizer_version,
            raw_ref: (table, block, offset),
            attributes,
            $($field: $value,)*
        }
    }};
}

impl From<&SessionRow> for Session {
    fn from(row: &SessionRow) -> Self {
        with_header!(Session, &row.header, {
            native_id: row.native_id.clone(),
            harness: row.harness.clone(),
            entrypoint: row.entrypoint.clone(),
            cwd: row.cwd.clone(),
            git_branch: row.git_branch.clone(),
            codex_git_commit: row.codex_git_commit.clone(),
            git_repository_url: row.git_repository_url.clone(),
            parent_session_id: row.parent_session_id,
            root_session_id: row.root_session_id,
            relation: row.relation,
            spawned_by: row.spawned_by,
            agent_type: row.agent_type.clone(),
        })
    }
}

impl From<Session> for SessionRow {
    fn from(mut row: Session) -> Self {
        Self {
            header: row.take_header(),
            native_id: row.native_id,
            harness: row.harness,
            entrypoint: row.entrypoint,
            cwd: row.cwd,
            git_branch: row.git_branch,
            codex_git_commit: row.codex_git_commit,
            git_repository_url: row.git_repository_url,
            parent_session_id: row.parent_session_id,
            root_session_id: row.root_session_id,
            relation: row.relation,
            spawned_by: row.spawned_by,
            agent_type: row.agent_type,
        }
    }
}

impl From<&SessionEndRow> for SessionEnd {
    fn from(row: &SessionEndRow) -> Self {
        with_header!(SessionEnd, &row.header, {
            session_id: row.session_id,
            end_time: row.end_time,
            status: row.status,
            reason: row.reason.clone(),
        })
    }
}

impl From<SessionEnd> for SessionEndRow {
    fn from(mut row: SessionEnd) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            end_time: row.end_time,
            status: row.status,
            reason: row.reason,
        }
    }
}

impl From<&TurnRow> for Turn {
    fn from(row: &TurnRow) -> Self {
        with_step_header!(Turn, &row.header, &row.step, {
            native_id: row.native_id.clone(),
            started_by: row.started_by,
            codex_model_context_window: row.codex_model_context_window,
        })
    }
}

impl From<Turn> for TurnRow {
    fn from(mut row: Turn) -> Self {
        Self {
            header: row.take_header(),
            step: row.take_step(),
            native_id: row.native_id,
            started_by: row.started_by,
            codex_model_context_window: row.codex_model_context_window,
        }
    }
}

impl From<&TurnEndRow> for TurnEnd {
    fn from(row: &TurnEndRow) -> Self {
        with_header!(TurnEnd, &row.header, {
            session_id: row.session_id,
            turn_id: row.turn_id,
            end_time: row.end_time,
            status: row.status,
            claude_code_fast_mode_state: row.claude_code_fast_mode_state,
            codex_ttft_ms: row.codex_ttft_ms,
        })
    }
}

impl From<TurnEnd> for TurnEndRow {
    fn from(mut row: TurnEnd) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            turn_id: row.turn_id,
            end_time: row.end_time,
            status: row.status,
            claude_code_fast_mode_state: row.claude_code_fast_mode_state,
            codex_ttft_ms: row.codex_ttft_ms,
        }
    }
}

impl From<&LlmCallRow> for LlmCall {
    fn from(row: &LlmCallRow) -> Self {
        let tokens = row.tokens;
        with_step_header!(LlmCall, &row.header, &row.step, {
            request_id: row.request_id.clone(),
            claude_code_api_request_id: row.claude_code_api_request_id,
            claude_code_agent_id: row.claude_code_agent_id.clone(),
            claude_code_agent_name: row.claude_code_agent_name.clone(),
            source_offset: row.source_offset,
            requested_model: row.requested_model.clone(),
            served_model: row.served_model.clone(),
            reasoning_effort: row.reasoning_effort.clone(),
            input_uncached: tokens.input_uncached,
            cache_read: tokens.cache_read,
            cache_write_5m: tokens.cache_write_5m,
            cache_write_1h: tokens.cache_write_1h,
            output: tokens.output,
            output_reasoning: row.output_reasoning,
            service_tier: row.service_tier.clone(),
            claude_code_inference_geo: row.claude_code_inference_geo.clone(),
            speed: row.speed,
            requested_speed: row.requested_speed,
        })
    }
}

impl From<LlmCall> for LlmCallRow {
    fn from(mut row: LlmCall) -> Self {
        Self {
            header: row.take_header(),
            step: row.take_step(),
            request_id: row.request_id,
            claude_code_api_request_id: row.claude_code_api_request_id,
            claude_code_agent_id: row.claude_code_agent_id,
            claude_code_agent_name: row.claude_code_agent_name,
            source_offset: row.source_offset,
            requested_model: row.requested_model,
            served_model: row.served_model,
            reasoning_effort: row.reasoning_effort,
            tokens: TokenBuckets {
                input_uncached: row.input_uncached,
                cache_read: row.cache_read,
                cache_write_5m: row.cache_write_5m,
                cache_write_1h: row.cache_write_1h,
                output: row.output,
            },
            output_reasoning: row.output_reasoning,
            service_tier: row.service_tier,
            claude_code_inference_geo: row.claude_code_inference_geo,
            speed: row.speed,
            requested_speed: row.requested_speed,
        }
    }
}

impl From<&LlmCallOtelRow> for LlmCallOtel {
    fn from(row: &LlmCallOtelRow) -> Self {
        let check = row.check;
        let ClaudeCodeAttribution {
            skill,
            mcp_server,
            mcp_tool,
            agent,
            plugin,
        } = row.claude_code_attribution.clone();
        with_header!(LlmCallOtel, &row.header, {
            session_id: row.session_id,
            turn_id: row.turn_id,
            duration_ms: row.duration_ms,
            ttft_ms: row.ttft_ms,
            http_status: row.http_status,
            requested_model: row.requested_model.clone(),
            reasoning_effort: row.reasoning_effort.clone(),
            output_reasoning: row.output_reasoning,
            cost_reported_nano_usd: row.cost_reported_nano_usd,
            service_tier: row.service_tier.clone(),
            requested_speed: row.requested_speed,
            account: row.account.clone(),
            user_email: row.user_email.clone(),
            claude_code_organization_id: row.claude_code_organization_id.clone(),
            claude_code_user_id: row.claude_code_user_id.clone(),
            person: row.person.clone(),
            claude_code_skill_name: skill,
            claude_code_mcp_server_name: mcp_server,
            claude_code_mcp_tool_name: mcp_tool,
            claude_code_agent_name: agent,
            claude_code_plugin_name: plugin,
            check_input_uncached: check.input_uncached,
            check_cache_read: check.cache_read,
            check_cache_write_5m: check.cache_write_5m,
            check_cache_write_1h: check.cache_write_1h,
            check_output: check.output,
        })
    }
}

impl From<LlmCallOtel> for LlmCallOtelRow {
    fn from(mut row: LlmCallOtel) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            turn_id: row.turn_id,
            duration_ms: row.duration_ms,
            ttft_ms: row.ttft_ms,
            http_status: row.http_status,
            requested_model: row.requested_model,
            reasoning_effort: row.reasoning_effort,
            output_reasoning: row.output_reasoning,
            cost_reported_nano_usd: row.cost_reported_nano_usd,
            service_tier: row.service_tier,
            requested_speed: row.requested_speed,
            account: row.account,
            user_email: row.user_email,
            claude_code_organization_id: row.claude_code_organization_id,
            claude_code_user_id: row.claude_code_user_id,
            person: row.person,
            claude_code_attribution: ClaudeCodeAttribution {
                skill: row.claude_code_skill_name,
                mcp_server: row.claude_code_mcp_server_name,
                mcp_tool: row.claude_code_mcp_tool_name,
                agent: row.claude_code_agent_name,
                plugin: row.claude_code_plugin_name,
            },
            check: TokenCheck {
                input_uncached: row.check_input_uncached,
                cache_read: row.check_cache_read,
                cache_write_5m: row.check_cache_write_5m,
                cache_write_1h: row.check_cache_write_1h,
                output: row.check_output,
            },
        }
    }
}

impl From<&ClaudeCodeLlmCallEndRow> for ClaudeCodeLlmCallEnd {
    fn from(row: &ClaudeCodeLlmCallEndRow) -> Self {
        with_header!(ClaudeCodeLlmCallEnd, &row.header, {
            session_id: row.session_id,
            turn_id: row.turn_id,
            stop_reason: row.stop_reason.clone(),
            output: row.output,
            output_reasoning: row.output_reasoning,
        })
    }
}

impl From<ClaudeCodeLlmCallEnd> for ClaudeCodeLlmCallEndRow {
    fn from(mut row: ClaudeCodeLlmCallEnd) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            turn_id: row.turn_id,
            stop_reason: row.stop_reason,
            output: row.output,
            output_reasoning: row.output_reasoning,
        }
    }
}

impl From<&ClaudeCodeLlmCallIterationRow> for ClaudeCodeLlmCallIteration {
    fn from(row: &ClaudeCodeLlmCallIterationRow) -> Self {
        let tokens = row.tokens;
        with_header!(ClaudeCodeLlmCallIteration, &row.header, {
            session_id: row.session_id,
            turn_id: row.turn_id,
            parent_event_id: row.parent_event_id,
            iteration: row.iteration,
            model: row.model.clone(),
            input_uncached: tokens.input_uncached,
            cache_read: tokens.cache_read,
            cache_write_5m: tokens.cache_write_5m,
            cache_write_1h: tokens.cache_write_1h,
            output: tokens.output,
        })
    }
}

impl From<ClaudeCodeLlmCallIteration> for ClaudeCodeLlmCallIterationRow {
    fn from(mut row: ClaudeCodeLlmCallIteration) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            turn_id: row.turn_id,
            parent_event_id: row.parent_event_id,
            iteration: row.iteration,
            model: row.model,
            tokens: TokenBuckets {
                input_uncached: row.input_uncached,
                cache_read: row.cache_read,
                cache_write_5m: row.cache_write_5m,
                cache_write_1h: row.cache_write_1h,
                output: row.output,
            },
        }
    }
}

impl From<&ClaudeCodeApiRequestRow> for ClaudeCodeApiRequest {
    fn from(row: &ClaudeCodeApiRequestRow) -> Self {
        let (base, keep) = RequestBase::columns(row.base);
        with_header!(ClaudeCodeApiRequest, &row.header, {
            session_id: row.session_id,
            agent_id: row.agent_id.clone(),
            source_offset: row.source_offset,
            request_digest: row.request_digest.clone(),
            requested_speed: row.requested_speed,
            query_source: row.query_source.clone(),
            base: base,
            keep: keep,
            tail: row.tail.iter().map(Sha256Hash::as_bytes).copied().collect(),
            shape_hash: row.shape_hash.as_ref().map(Sha256Hash::as_bytes).copied(),
            withheld: row.withheld.clone(),
        })
    }
}

impl From<ClaudeCodeApiRequest> for ClaudeCodeApiRequestRow {
    fn from(mut row: ClaudeCodeApiRequest) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            agent_id: row.agent_id,
            source_offset: row.source_offset,
            request_digest: row.request_digest,
            requested_speed: row.requested_speed,
            query_source: row.query_source,
            // The normalizer writes only a valid pair; any other reads as no base.
            base: RequestBase::from_columns(row.base, row.keep).ok().flatten(),
            tail: row.tail.into_iter().map(Sha256Hash::from_bytes).collect(),
            shape_hash: row.shape_hash.map(Sha256Hash::from_bytes),
            withheld: row.withheld,
        }
    }
}

impl From<&ContentClaudeCodeRequestRow> for ContentClaudeCodeRequest {
    fn from(row: &ContentClaudeCodeRequestRow) -> Self {
        with_header!(ContentClaudeCodeRequest, &row.header, {
            session_id: row.session_id,
            params: row.params.clone(),
            cache_control: row.cache_control.clone(),
            secrets: row.secrets.clone(),
        })
    }
}

impl From<ContentClaudeCodeRequest> for ContentClaudeCodeRequestRow {
    fn from(mut row: ContentClaudeCodeRequest) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            params: row.params,
            cache_control: row.cache_control,
            secrets: row.secrets,
        }
    }
}

impl From<&ClaudeCodeRequestPartRow> for ClaudeCodeRequestPart {
    fn from(row: &ClaudeCodeRequestPartRow) -> Self {
        with_header!(ClaudeCodeRequestPart, &row.header, {
            session_id: row.session_id,
            kind: row.kind,
            hash: *row.hash.as_bytes(),
        })
    }
}

impl From<ClaudeCodeRequestPart> for ClaudeCodeRequestPartRow {
    fn from(mut row: ClaudeCodeRequestPart) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            kind: row.kind,
            hash: Sha256Hash::from_bytes(row.hash),
        }
    }
}

impl From<&ContentClaudeCodeRequestPartRow> for ContentClaudeCodeRequestPart {
    fn from(row: &ContentClaudeCodeRequestPartRow) -> Self {
        with_header!(ContentClaudeCodeRequestPart, &row.header, {
            session_id: row.session_id,
            body: row.body.clone(),
            secrets: row.secrets.clone(),
        })
    }
}

impl From<ContentClaudeCodeRequestPart> for ContentClaudeCodeRequestPartRow {
    fn from(mut row: ContentClaudeCodeRequestPart) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            body: row.body,
            secrets: row.secrets,
        }
    }
}

impl From<&ClaudeCodeModelFallbackRow> for ClaudeCodeModelFallback {
    fn from(row: &ClaudeCodeModelFallbackRow) -> Self {
        with_header!(ClaudeCodeModelFallback, &row.header, {
            session_id: row.session_id,
            turn_id: row.turn_id,
            scope: row.scope,
            original_model: row.original_model.clone(),
            fallback_model: row.fallback_model.clone(),
        })
    }
}

impl From<ClaudeCodeModelFallback> for ClaudeCodeModelFallbackRow {
    fn from(mut row: ClaudeCodeModelFallback) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            turn_id: row.turn_id,
            scope: row.scope,
            original_model: row.original_model,
            fallback_model: row.fallback_model,
        }
    }
}

impl From<&ClaudeCodeSpanRow> for ClaudeCodeSpan {
    fn from(row: &ClaudeCodeSpanRow) -> Self {
        with_header!(ClaudeCodeSpan, &row.header, {
            session_id: row.session_id,
            kind: row.kind,
            trace_id: row.trace_id.clone(),
            span_id: row.span_id.clone(),
            parent_span_id: row.parent_span_id.clone(),
            start_time: row.start_time,
            end_time: row.end_time,
            step_event_id: row.step_event_id,
            provider: row.provider.clone(),
            bash_command_class: row.bash_command_class.clone(),
            permission_decision: row.permission_decision.clone(),
            decision_source: row.decision_source.clone(),
            interaction_sequence: row.interaction_sequence,
            queued_send_count: row.queued_send_count,
            trace_parent_source: row.trace_parent_source.clone(),
        })
    }
}

impl From<ClaudeCodeSpan> for ClaudeCodeSpanRow {
    fn from(mut row: ClaudeCodeSpan) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            kind: row.kind,
            trace_id: row.trace_id,
            span_id: row.span_id,
            parent_span_id: row.parent_span_id,
            start_time: row.start_time,
            end_time: row.end_time,
            step_event_id: row.step_event_id,
            provider: row.provider,
            bash_command_class: row.bash_command_class,
            permission_decision: row.permission_decision,
            decision_source: row.decision_source,
            interaction_sequence: row.interaction_sequence,
            queued_send_count: row.queued_send_count,
            trace_parent_source: row.trace_parent_source,
        }
    }
}

impl From<&CodexLlmCallSpanRow> for CodexLlmCallSpan {
    fn from(row: &CodexLlmCallSpanRow) -> Self {
        let check = row.check;
        with_header!(CodexLlmCallSpan, &row.header, {
            session_id: row.session_id,
            turn_id: row.turn_id,
            kind: row.kind,
            trace_id: row.trace_id.clone(),
            span_id: row.span_id.clone(),
            parent_span_id: row.parent_span_id.clone(),
            start_time: row.start_time,
            end_time: row.end_time,
            check_input_uncached: check.input_uncached,
            check_cache_read: check.cache_read,
            check_cache_write_5m: check.cache_write_5m,
            check_cache_write_1h: check.cache_write_1h,
            check_output: check.output,
        })
    }
}

impl From<CodexLlmCallSpan> for CodexLlmCallSpanRow {
    fn from(mut row: CodexLlmCallSpan) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            turn_id: row.turn_id,
            kind: row.kind,
            trace_id: row.trace_id,
            span_id: row.span_id,
            parent_span_id: row.parent_span_id,
            start_time: row.start_time,
            end_time: row.end_time,
            check: TokenCheck {
                input_uncached: row.check_input_uncached,
                cache_read: row.check_cache_read,
                cache_write_5m: row.check_cache_write_5m,
                cache_write_1h: row.check_cache_write_1h,
                output: row.check_output,
            },
        }
    }
}

impl From<&AntigravityGenerationRow> for AntigravityGeneration {
    fn from(row: &AntigravityGenerationRow) -> Self {
        with_header!(AntigravityGeneration, &row.header, {
            session_id: row.session_id,
            llm_call_id: row.llm_call_id,
            start_time: row.start_time,
            end_time: row.end_time,
            ttft_ms: row.ttft_ms,
            output_reasoning: row.output_reasoning,
            response_model: row.response_model.clone(),
        })
    }
}

impl From<AntigravityGeneration> for AntigravityGenerationRow {
    fn from(mut row: AntigravityGeneration) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            llm_call_id: row.llm_call_id,
            start_time: row.start_time,
            end_time: row.end_time,
            ttft_ms: row.ttft_ms,
            output_reasoning: row.output_reasoning,
            response_model: row.response_model,
        }
    }
}

impl From<&CodexTurnCostRow> for CodexTurnCost {
    fn from(row: &CodexTurnCostRow) -> Self {
        with_header!(CodexTurnCost, &row.header, {
            session_id: row.session_id,
            turn_id: row.turn_id,
            cost_reported_nano_usd: row.cost_reported_nano_usd,
            speed: row.speed,
        })
    }
}

impl From<CodexTurnCost> for CodexTurnCostRow {
    fn from(mut row: CodexTurnCost) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            turn_id: row.turn_id,
            cost_reported_nano_usd: row.cost_reported_nano_usd,
            speed: row.speed,
        }
    }
}

impl From<&SessionBillingRow> for SessionBilling {
    fn from(row: &SessionBillingRow) -> Self {
        with_header!(SessionBilling, &row.header, {
            provider: row.provider.clone(),
            auth_mode: row.auth_mode.clone(),
            claude_code_fast_mode_state: row.claude_code_fast_mode_state,
            claude_code_fast_mode_disabled_reason: row.claude_code_fast_mode_disabled_reason.clone(),
        })
    }
}

impl From<SessionBilling> for SessionBillingRow {
    fn from(mut row: SessionBilling) -> Self {
        Self {
            header: row.take_header(),
            provider: row.provider,
            auth_mode: row.auth_mode,
            claude_code_fast_mode_state: row.claude_code_fast_mode_state,
            claude_code_fast_mode_disabled_reason: row.claude_code_fast_mode_disabled_reason,
        }
    }
}

impl From<&SessionOrchestratorRow> for SessionOrchestrator {
    fn from(row: &SessionOrchestratorRow) -> Self {
        with_header!(SessionOrchestrator, &row.header, {
            session_id: row.session_id,
            orchestrator: row.orchestrator.clone(),
            entrypoint: row.entrypoint.clone(),
            thread_title: row.thread_title.clone(),
            worktree: row.worktree.clone(),
            git_branch: row.git_branch.clone(),
            requested_model: row.requested_model.clone(),
            relation: row.relation,
            delegated_by: row.delegated_by,
            archived_at: row.archived_at,
            deleted_at: row.deleted_at,
            t3code_provider_instance: row.t3code_provider_instance.clone(),
            t3code_runtime_mode: row.t3code_runtime_mode.clone(),
            t3code_interaction_mode: row.t3code_interaction_mode.clone(),
            t3code_created_by: row.t3code_created_by.clone(),
            t3code_creation_source: row.t3code_creation_source.clone(),
            t3code_is_side_chat: row.t3code_is_side_chat,
            t3code_pinned_at: row.t3code_pinned_at,
            t3code_settled_override: row.t3code_settled_override.clone(),
            t3code_settled_at: row.t3code_settled_at,
            t3code_snoozed_until: row.t3code_snoozed_until,
        })
    }
}

impl From<SessionOrchestrator> for SessionOrchestratorRow {
    fn from(mut row: SessionOrchestrator) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            orchestrator: row.orchestrator,
            entrypoint: row.entrypoint,
            thread_title: row.thread_title,
            worktree: row.worktree,
            git_branch: row.git_branch,
            requested_model: row.requested_model,
            relation: row.relation,
            delegated_by: row.delegated_by,
            archived_at: row.archived_at,
            deleted_at: row.deleted_at,
            t3code_provider_instance: row.t3code_provider_instance,
            t3code_runtime_mode: row.t3code_runtime_mode,
            t3code_interaction_mode: row.t3code_interaction_mode,
            t3code_created_by: row.t3code_created_by,
            t3code_creation_source: row.t3code_creation_source,
            t3code_is_side_chat: row.t3code_is_side_chat,
            t3code_pinned_at: row.t3code_pinned_at,
            t3code_settled_override: row.t3code_settled_override,
            t3code_settled_at: row.t3code_settled_at,
            t3code_snoozed_until: row.t3code_snoozed_until,
        }
    }
}

impl From<&SessionHookRow> for SessionHook {
    fn from(row: &SessionHookRow) -> Self {
        with_header!(SessionHook, &row.header, {
            cwd: row.cwd.clone(),
        })
    }
}

impl From<SessionHook> for SessionHookRow {
    fn from(mut row: SessionHook) -> Self {
        Self {
            header: row.take_header(),
            cwd: row.cwd,
        }
    }
}

impl From<&SessionEventRow> for SessionEvent {
    fn from(row: &SessionEventRow) -> Self {
        with_header!(SessionEvent, &row.header, {
            session_id: row.session_id,
            turn_id: row.turn_id,
            kind: row.kind.clone(),
            title: row.title.clone(),
        })
    }
}

impl From<SessionEvent> for SessionEventRow {
    fn from(mut row: SessionEvent) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            turn_id: row.turn_id,
            kind: row.kind,
            title: row.title,
        }
    }
}

impl From<&MessageRow> for Message {
    fn from(row: &MessageRow) -> Self {
        with_header!(Message, &row.header, {
            session_id: row.session_id,
            turn_id: row.turn_id,
            native_id: row.native_id.clone(),
            parent_event_id: row.parent_event_id,
            role: row.role,
            is_injected: row.is_injected,
            claude_code_is_sidechain: row.claude_code_is_sidechain,
            claude_code_is_api_error: row.claude_code_is_api_error,
            claude_code_agent_id: row.claude_code_agent_id.clone(),
            source_offset: row.source_offset,
            llm_call_id: row.llm_call_id,
            withheld_by: row.withheld.as_ref().map(|withheld| withheld.by.clone()),
            withheld_length: row.withheld.as_ref().map(|withheld| withheld.length),
        })
    }
}

impl From<Message> for MessageRow {
    fn from(mut row: Message) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            turn_id: row.turn_id,
            native_id: row.native_id,
            parent_event_id: row.parent_event_id,
            role: row.role,
            is_injected: row.is_injected,
            claude_code_is_sidechain: row.claude_code_is_sidechain,
            claude_code_is_api_error: row.claude_code_is_api_error,
            claude_code_agent_id: row.claude_code_agent_id,
            source_offset: row.source_offset,
            llm_call_id: row.llm_call_id,
            // The two columns are written together, so a row has both or neither.
            withheld: row
                .withheld_by
                .zip(row.withheld_length)
                .map(|(by, length)| Withheld { by, length }),
        }
    }
}

impl From<&ContentMessageRow> for ContentMessage {
    fn from(row: &ContentMessageRow) -> Self {
        with_header!(ContentMessage, &row.header, {
            session_id: row.session_id,
            blocks: row.blocks.clone(),
            text: row.text.clone(),
            secrets: row.secrets.clone(),
        })
    }
}

impl From<ContentMessage> for ContentMessageRow {
    fn from(mut row: ContentMessage) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            blocks: row.blocks,
            text: row.text,
            secrets: row.secrets,
        }
    }
}

impl From<&ToolCallRow> for ToolCall {
    fn from(row: &ToolCallRow) -> Self {
        with_step_header!(ToolCall, &row.header, &row.step, {
            native_id: row.native_id.clone(),
            name: row.name.clone(),
            kind: row.kind,
            category: row.category,
            server: row.server.clone(),
            codex_namespace: row.codex_namespace.clone(),
            skill_name: row.skill_name.clone(),
            requested_agent_type: row.requested_agent_type.clone(),
            arguments_size_bytes: row.arguments_size_bytes,
            arguments_digest: row.arguments_digest,
        })
    }
}

impl From<ToolCall> for ToolCallRow {
    fn from(mut row: ToolCall) -> Self {
        Self {
            header: row.take_header(),
            step: row.take_step(),
            native_id: row.native_id,
            name: row.name,
            kind: row.kind,
            category: row.category,
            server: row.server,
            codex_namespace: row.codex_namespace,
            skill_name: row.skill_name,
            requested_agent_type: row.requested_agent_type,
            arguments_size_bytes: row.arguments_size_bytes,
            arguments_digest: row.arguments_digest,
        }
    }
}

impl From<&ContentToolIoRow> for ContentToolIo {
    fn from(row: &ContentToolIoRow) -> Self {
        with_header!(ContentToolIo, &row.header, {
            session_id: row.session_id,
            arguments: row.arguments.clone(),
            secrets: row.secrets.clone(),
        })
    }
}

impl From<ContentToolIo> for ContentToolIoRow {
    fn from(mut row: ContentToolIo) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            arguments: row.arguments,
            secrets: row.secrets,
        }
    }
}

impl From<&ToolCallEndRow> for ToolCallEnd {
    fn from(row: &ToolCallEndRow) -> Self {
        with_header!(ToolCallEnd, &row.header, {
            session_id: row.session_id,
            turn_id: row.turn_id,
            end_time: row.end_time,
            status: row.status,
            result_size_bytes: row.result_size_bytes,
            spawned_session_id: row.spawned_session_id,
            spawned_agent_type: row.spawned_agent_type.clone(),
            exit_code: row.exit_code,
            error_fingerprint: row.error_fingerprint,
        })
    }
}

impl From<ToolCallEnd> for ToolCallEndRow {
    fn from(mut row: ToolCallEnd) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            turn_id: row.turn_id,
            end_time: row.end_time,
            status: row.status,
            result_size_bytes: row.result_size_bytes,
            spawned_session_id: row.spawned_session_id,
            spawned_agent_type: row.spawned_agent_type,
            exit_code: row.exit_code,
            error_fingerprint: row.error_fingerprint,
        }
    }
}

impl From<&CodexToolCallItemRow> for CodexToolCallItem {
    fn from(row: &CodexToolCallItemRow) -> Self {
        with_header!(CodexToolCallItem, &row.header, {
            session_id: row.session_id,
            turn_id: row.turn_id,
            end_time: row.end_time,
            status: row.status,
            exit_code: row.exit_code,
            duration_ms: row.duration_ms,
            error_fingerprint: row.error_fingerprint,
            connector_id: row.connector_id.clone(),
            plugin_id: row.plugin_id.clone(),
            app_name: row.app_name.clone(),
            action_name: row.action_name.clone(),
            link_id: row.link_id.clone(),
            read_only_hint: row.read_only_hint,
            spawned_session_id: row.spawned_session_id,
            result_size_bytes: row.result_size_bytes,
        })
    }
}

impl From<CodexToolCallItem> for CodexToolCallItemRow {
    fn from(mut row: CodexToolCallItem) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            turn_id: row.turn_id,
            end_time: row.end_time,
            status: row.status,
            exit_code: row.exit_code,
            duration_ms: row.duration_ms,
            error_fingerprint: row.error_fingerprint,
            connector_id: row.connector_id,
            plugin_id: row.plugin_id,
            app_name: row.app_name,
            action_name: row.action_name,
            link_id: row.link_id,
            read_only_hint: row.read_only_hint,
            spawned_session_id: row.spawned_session_id,
            result_size_bytes: row.result_size_bytes,
        }
    }
}

impl From<&ToolCallDecisionRow> for ToolCallDecision {
    fn from(row: &ToolCallDecisionRow) -> Self {
        with_header!(ToolCallDecision, &row.header, {
            session_id: row.session_id,
            turn_id: row.turn_id,
            tool_call_id: row.tool_call_id,
            permission_decision: row.permission_decision.clone(),
            decision_source: row.decision_source.clone(),
        })
    }
}

impl From<ToolCallDecision> for ToolCallDecisionRow {
    fn from(mut row: ToolCallDecision) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            turn_id: row.turn_id,
            tool_call_id: row.tool_call_id,
            permission_decision: row.permission_decision,
            decision_source: row.decision_source,
        }
    }
}

impl From<&ToolCallOtelRow> for ToolCallOtel {
    fn from(row: &ToolCallOtelRow) -> Self {
        with_header!(ToolCallOtel, &row.header, {
            session_id: row.session_id,
            turn_id: row.turn_id,
            duration_ms: row.duration_ms,
            codex_has_run: row.codex_has_run,
            claude_code_error_type: row.claude_code_error_type.clone(),
        })
    }
}

impl From<ToolCallOtel> for ToolCallOtelRow {
    fn from(mut row: ToolCallOtel) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            turn_id: row.turn_id,
            duration_ms: row.duration_ms,
            codex_has_run: row.codex_has_run,
            claude_code_error_type: row.claude_code_error_type,
        }
    }
}

impl From<&ToolCallShellRow> for ToolCallShell {
    fn from(row: &ToolCallShellRow) -> Self {
        with_header!(ToolCallShell, &row.header, {
            session_id: row.session_id,
            parse_status: row.parse_status,
            stages: row
                .stages
                .iter()
                .map(|stage| match stage {
                    Some(ShellStage {
                        program,
                        subcommand,
                    }) => (Some(program.clone()), subcommand.clone()),
                    None => (None, None),
                })
                .collect(),
        })
    }
}

impl From<ToolCallShell> for ToolCallShellRow {
    fn from(mut row: ToolCallShell) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            parse_status: row.parse_status,
            stages: row
                .stages
                .into_iter()
                .map(|(program, subcommand)| {
                    program.map(|program| ShellStage {
                        program,
                        subcommand,
                    })
                })
                .collect(),
        }
    }
}

impl From<&ContentToolResultRow> for ContentToolResult {
    fn from(row: &ContentToolResultRow) -> Self {
        with_header!(ContentToolResult, &row.header, {
            session_id: row.session_id,
            result: row.result.clone(),
            secrets: row.secrets.clone(),
        })
    }
}

impl From<ContentToolResult> for ContentToolResultRow {
    fn from(mut row: ContentToolResult) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            result: row.result,
            secrets: row.secrets,
        }
    }
}

impl From<&CodexToolCallCellRow> for CodexToolCallCell {
    fn from(row: &CodexToolCallCellRow) -> Self {
        with_header!(CodexToolCallCell, &row.header, {
            session_id: row.session_id,
            turn_id: row.turn_id,
            cell_id: row.cell_id.clone(),
            role: row.role,
            status: row.status,
        })
    }
}

impl From<CodexToolCallCell> for CodexToolCallCellRow {
    fn from(mut row: CodexToolCallCell) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            turn_id: row.turn_id,
            cell_id: row.cell_id,
            role: row.role,
            status: row.status,
        }
    }
}

impl From<&WaitRow> for Wait {
    fn from(row: &WaitRow) -> Self {
        with_step_header!(Wait, &row.header, &row.step, {
            kind: row.kind,
        })
    }
}

impl From<Wait> for WaitRow {
    fn from(mut row: Wait) -> Self {
        Self {
            header: row.take_header(),
            step: row.take_step(),
            kind: row.kind,
        }
    }
}

impl From<&WaitEndRow> for WaitEnd {
    fn from(row: &WaitEndRow) -> Self {
        with_header!(WaitEnd, &row.header, {
            session_id: row.session_id,
            turn_id: row.turn_id,
            end_time: row.end_time,
            status: row.status,
            permission_decision: row.permission_decision.clone(),
            decision_source: row.decision_source.clone(),
        })
    }
}

impl From<WaitEnd> for WaitEndRow {
    fn from(mut row: WaitEnd) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            turn_id: row.turn_id,
            end_time: row.end_time,
            status: row.status,
            permission_decision: row.permission_decision,
            decision_source: row.decision_source,
        }
    }
}

impl From<&HookRunRow> for HookRun {
    fn from(row: &HookRunRow) -> Self {
        with_step_header!(HookRun, &row.header, &row.step, {
            event: row.event.clone(),
            command: row.command.clone(),
            exit_code: row.exit_code,
            duration_ms: row.duration_ms,
            error_fingerprint: row.error_fingerprint,
        })
    }
}

impl From<HookRun> for HookRunRow {
    fn from(mut row: HookRun) -> Self {
        Self {
            header: row.take_header(),
            step: row.take_step(),
            event: row.event,
            command: row.command,
            exit_code: row.exit_code,
            duration_ms: row.duration_ms,
            error_fingerprint: row.error_fingerprint,
        }
    }
}

impl From<&ClaudeCodeHookEventRunRow> for ClaudeCodeHookEventRun {
    fn from(row: &ClaudeCodeHookEventRunRow) -> Self {
        with_header!(ClaudeCodeHookEventRun, &row.header, {
            session_id: row.session_id,
            turn_id: row.turn_id,
            event: row.event.clone(),
            match_query: row.match_query.clone(),
            end_time: row.end_time,
            duration_ms: row.duration_ms,
            hook_count: row.hook_count,
            success_count: row.success_count,
            blocking_count: row.blocking_count,
            non_blocking_error_count: row.non_blocking_error_count,
            cancelled_count: row.cancelled_count,
            stdout_chars: row.stdout_chars,
            additional_context_chars: row.additional_context_chars,
            system_message_chars: row.system_message_chars,
            initial_user_message_chars: row.initial_user_message_chars,
            persisted_output_count: row.persisted_output_count,
            is_managed_only: row.is_managed_only,
            is_safe_mode: row.is_safe_mode,
        })
    }
}

impl From<ClaudeCodeHookEventRun> for ClaudeCodeHookEventRunRow {
    fn from(mut row: ClaudeCodeHookEventRun) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            turn_id: row.turn_id,
            event: row.event,
            match_query: row.match_query,
            end_time: row.end_time,
            duration_ms: row.duration_ms,
            hook_count: row.hook_count,
            success_count: row.success_count,
            blocking_count: row.blocking_count,
            non_blocking_error_count: row.non_blocking_error_count,
            cancelled_count: row.cancelled_count,
            stdout_chars: row.stdout_chars,
            additional_context_chars: row.additional_context_chars,
            system_message_chars: row.system_message_chars,
            initial_user_message_chars: row.initial_user_message_chars,
            persisted_output_count: row.persisted_output_count,
            is_managed_only: row.is_managed_only,
            is_safe_mode: row.is_safe_mode,
        }
    }
}

impl From<&ClaudeCodeToolHookRow> for ClaudeCodeToolHook {
    fn from(row: &ClaudeCodeToolHookRow) -> Self {
        with_header!(ClaudeCodeToolHook, &row.header, {
            session_id: row.session_id,
            turn_id: row.turn_id,
            tool_call_id: row.tool_call_id,
            event: row.event,
            fired_at: row.fired_at,
        })
    }
}

impl From<ClaudeCodeToolHook> for ClaudeCodeToolHookRow {
    fn from(mut row: ClaudeCodeToolHook) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            turn_id: row.turn_id,
            tool_call_id: row.tool_call_id,
            event: row.event,
            fired_at: row.fired_at,
        }
    }
}

impl From<&CodexToolHookRow> for CodexToolHook {
    fn from(row: &CodexToolHookRow) -> Self {
        with_header!(CodexToolHook, &row.header, {
            session_id: row.session_id,
            turn_id: row.turn_id,
            tool_call_id: row.tool_call_id,
        })
    }
}

impl From<CodexToolHook> for CodexToolHookRow {
    fn from(mut row: CodexToolHook) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            turn_id: row.turn_id,
            tool_call_id: row.tool_call_id,
        }
    }
}

impl From<&CompactionRow> for Compaction {
    fn from(row: &CompactionRow) -> Self {
        with_step_header!(Compaction, &row.header, &row.step, {
            trigger: row.trigger,
            llm_call_id: row.llm_call_id,
            tokens_before: row.tokens_before,
            tokens_after: row.tokens_after,
            tokens_after_estimated: row.tokens_after_estimated,
        })
    }
}

impl From<Compaction> for CompactionRow {
    fn from(mut row: Compaction) -> Self {
        Self {
            header: row.take_header(),
            step: row.take_step(),
            trigger: row.trigger,
            llm_call_id: row.llm_call_id,
            tokens_before: row.tokens_before,
            tokens_after: row.tokens_after,
            tokens_after_estimated: row.tokens_after_estimated,
        }
    }
}

impl From<&ErrorRow> for CoreError {
    fn from(row: &ErrorRow) -> Self {
        with_header!(CoreError, &row.header, {
            session_id: row.session_id,
            turn_id: row.turn_id,
            llm_call_id: row.llm_call_id,
            class: row.class.clone(),
            http_status: row.http_status,
            api_error_code: row.api_error_code.clone(),
            error_fingerprint: row.error_fingerprint,
            provider: row.provider.clone(),
            is_retryable: row.is_retryable,
            requested_speed: row.requested_speed,
            is_cost_unknown: row.is_cost_unknown,
            claude_code_agent_id: row.claude_code_agent_id.clone(),
            source_offset: row.source_offset,
        })
    }
}

impl From<CoreError> for ErrorRow {
    fn from(mut row: CoreError) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            turn_id: row.turn_id,
            llm_call_id: row.llm_call_id,
            class: row.class,
            http_status: row.http_status,
            api_error_code: row.api_error_code,
            error_fingerprint: row.error_fingerprint,
            provider: row.provider,
            is_retryable: row.is_retryable,
            requested_speed: row.requested_speed,
            is_cost_unknown: row.is_cost_unknown,
            claude_code_agent_id: row.claude_code_agent_id,
            source_offset: row.source_offset,
        }
    }
}

impl From<&ContentErrorRow> for ContentError {
    fn from(row: &ContentErrorRow) -> Self {
        with_header!(ContentError, &row.header, {
            session_id: row.session_id,
            message_template: row.message_template.clone(),
            secrets: row.secrets.clone(),
        })
    }
}

impl From<ContentError> for ContentErrorRow {
    fn from(mut row: ContentError) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            message_template: row.message_template,
            secrets: row.secrets,
        }
    }
}

impl From<&ContentExtraFieldRow> for ContentExtraField {
    fn from(row: &ContentExtraFieldRow) -> Self {
        with_header!(ContentExtraField, &row.header, {
            session_id: row.session_id,
            record_kind: row.record_kind.clone(),
            path: row.path.clone(),
            value: row.value.clone(),
            value_length: row.value_length,
            secrets: row.secrets.clone(),
        })
    }
}

impl From<ContentExtraField> for ContentExtraFieldRow {
    fn from(mut row: ContentExtraField) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            record_kind: row.record_kind,
            path: row.path,
            value: row.value,
            value_length: row.value_length,
            secrets: row.secrets,
        }
    }
}

impl From<&CallCopyRow> for CallCopy {
    fn from(row: &CallCopyRow) -> Self {
        with_header!(CallCopy, &row.header, {
            session_id: row.session_id,
            source_id: row.source_id,
            kind: row.kind,
            call_id: row.call_id,
            message_key: row.message_key,
            line_key: row.line_key,
            source_offset: row.source_offset,
            part: row.part,
            model: row.model.clone(),
            input_uncached: row.input_uncached,
            cache_read: row.cache_read,
            cache_write_5m: row.cache_write_5m,
            cache_write_1h: row.cache_write_1h,
            output: row.output,
            cache_write_unspecified: row.cache_write_unspecified,
            output_reasoning: row.output_reasoning,
            source: row.source,
            origin: row.origin,
            is_finished: row.is_finished,
            copied_from: row.copied_from,
            speed: row.speed,
            service_tier: row.service_tier.clone(),
            region: row.region.clone(),
        })
    }
}

impl From<CallCopy> for CallCopyRow {
    fn from(mut row: CallCopy) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            source_id: row.source_id,
            kind: row.kind,
            call_id: row.call_id,
            message_key: row.message_key,
            line_key: row.line_key,
            source_offset: row.source_offset,
            part: row.part,
            model: row.model,
            input_uncached: row.input_uncached,
            cache_read: row.cache_read,
            cache_write_5m: row.cache_write_5m,
            cache_write_1h: row.cache_write_1h,
            output: row.output,
            cache_write_unspecified: row.cache_write_unspecified,
            output_reasoning: row.output_reasoning,
            source: row.source,
            origin: row.origin,
            is_finished: row.is_finished,
            copied_from: row.copied_from,
            speed: row.speed,
            service_tier: row.service_tier,
            region: row.region,
        }
    }
}

impl From<&UncountedRecordRow> for UncountedRecord {
    fn from(row: &UncountedRecordRow) -> Self {
        with_header!(UncountedRecord, &row.header, {
            session_id: row.session_id,
            record_kind: row.record_kind.clone(),
            llm_call_id: row.llm_call_id,
            reason: row.reason,
            file: row.file.clone(),
            line: row.line,
            source_offset: row.source_offset,
        })
    }
}

impl From<UncountedRecord> for UncountedRecordRow {
    fn from(mut row: UncountedRecord) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            record_kind: row.record_kind,
            llm_call_id: row.llm_call_id,
            reason: row.reason,
            file: row.file,
            line: row.line,
            source_offset: row.source_offset,
        }
    }
}

impl From<&QuotaSampleRow> for QuotaSample {
    fn from(row: &QuotaSampleRow) -> Self {
        with_header!(QuotaSample, &row.header, {
            harness: row.harness.clone(),
            session_id: row.session_id,
            account: row.account.clone(),
            window: row.window.clone(),
            window_minutes: row.window_minutes,
            used_basis_points: row.used_basis_points,
            resets_at: row.resets_at,
            fetched_at: row.fetched_at,
            source: row.source,
            claude_code_extra_usage_used_cents: row.claude_code_extra_usage_used_cents,
            claude_code_extra_usage_is_enabled: row.claude_code_extra_usage_is_enabled,
            claude_code_extra_usage_disabled_reason: row.claude_code_extra_usage_disabled_reason.clone(),
            claude_code_extra_usage_is_spend_limit_reached: row.claude_code_extra_usage_is_spend_limit_reached,
            claude_code_extra_usage_is_user_disabled: row.claude_code_extra_usage_is_user_disabled,
            claude_code_extra_usage_monthly_limit_cents: row.claude_code_extra_usage_monthly_limit_cents,
            claude_code_extra_usage_currency: row.claude_code_extra_usage_currency.clone(),
            codex_is_ordinary_usage_allowed: row.codex_is_ordinary_usage_allowed,
            codex_has_credits: row.codex_has_credits,
            codex_plan_type: row.codex_plan_type.clone(),
        })
    }
}

impl From<QuotaSample> for QuotaSampleRow {
    fn from(mut row: QuotaSample) -> Self {
        Self {
            header: row.take_header(),
            harness: row.harness,
            session_id: row.session_id,
            account: row.account,
            window: row.window,
            window_minutes: row.window_minutes,
            used_basis_points: row.used_basis_points,
            resets_at: row.resets_at,
            fetched_at: row.fetched_at,
            source: row.source,
            claude_code_extra_usage_used_cents: row.claude_code_extra_usage_used_cents,
            claude_code_extra_usage_is_enabled: row.claude_code_extra_usage_is_enabled,
            claude_code_extra_usage_disabled_reason: row.claude_code_extra_usage_disabled_reason,
            claude_code_extra_usage_is_spend_limit_reached: row
                .claude_code_extra_usage_is_spend_limit_reached,
            claude_code_extra_usage_is_user_disabled: row.claude_code_extra_usage_is_user_disabled,
            claude_code_extra_usage_monthly_limit_cents: row
                .claude_code_extra_usage_monthly_limit_cents,
            claude_code_extra_usage_currency: row.claude_code_extra_usage_currency,
            codex_is_ordinary_usage_allowed: row.codex_is_ordinary_usage_allowed,
            codex_has_credits: row.codex_has_credits,
            codex_plan_type: row.codex_plan_type,
        }
    }
}

impl From<&ScryMetricRow> for ScryMetric {
    fn from(row: &ScryMetricRow) -> Self {
        let MetricPointColumns {
            temporality,
            is_monotonic,
            series_start,
            count,
        } = row.point.into();
        with_header!(ScryMetric, &row.header, {
            session_id: row.session_id,
            metric: row.metric.clone(),
            unit: row.unit.clone(),
            temporality: temporality,
            is_monotonic: is_monotonic,
            series_start: series_start,
            count: count,
            value: row.value,
            metric_attributes: row.metric_attributes.clone(),
        })
    }
}

impl From<ScryMetric> for ScryMetricRow {
    fn from(mut row: ScryMetric) -> Self {
        let header = row.take_header();
        let columns = MetricPointColumns {
            temporality: row.temporality,
            is_monotonic: row.is_monotonic,
            series_start: row.series_start,
            count: row.count,
        };
        Self {
            header,
            session_id: row.session_id,
            metric: row.metric,
            unit: row.unit,
            point: columns
                .try_into()
                .expect("the store writes a point's columns from its `MetricPoint`"),
            value: row.value,
            metric_attributes: row.metric_attributes,
        }
    }
}

impl From<&HostRow> for Host {
    fn from(row: &HostRow) -> Self {
        with_header!(Host, &row.header, {
            session_id: row.session_id,
            name: row.name.clone(),
        })
    }
}

impl From<Host> for HostRow {
    fn from(mut row: Host) -> Self {
        Self {
            header: row.take_header(),
            session_id: row.session_id,
            name: row.name,
        }
    }
}

impl From<&SessionMetricRow> for SessionMetric {
    fn from(row: &SessionMetricRow) -> Self {
        let MetricPointColumns {
            temporality,
            is_monotonic,
            series_start,
            count,
        } = row.point.into();
        with_header!(SessionMetric, &row.header, {
            session_id: row.session_id,
            metric: row.metric.clone(),
            temporality: temporality,
            is_monotonic: is_monotonic,
            series_start: series_start,
            count: count,
            value: row.value,
            metric_attributes: row.metric_attributes.clone(),
        })
    }
}

impl From<SessionMetric> for SessionMetricRow {
    fn from(mut row: SessionMetric) -> Self {
        let header = row.take_header();
        let columns = MetricPointColumns {
            temporality: row.temporality,
            is_monotonic: row.is_monotonic,
            series_start: row.series_start,
            count: row.count,
        };
        Self {
            header,
            session_id: row.session_id,
            metric: row.metric,
            point: columns
                .try_into()
                .expect("the store writes a point's columns from its `MetricPoint`"),
            value: row.value,
            metric_attributes: row.metric_attributes,
        }
    }
}

impl From<&ArtifactRow> for CoreArtifact {
    fn from(row: &ArtifactRow) -> Self {
        let ArtifactColumns {
            kind,
            repository,
            number,
        } = row.artifact.clone().into();
        with_header!(CoreArtifact, &row.header, {
            session_id: row.session_id,
            kind: kind,
            url: row.url.clone(),
            repository: repository,
            number: number,
            title: row.title.clone(),
        })
    }
}

impl From<CoreArtifact> for ArtifactRow {
    fn from(mut row: CoreArtifact) -> Self {
        let header = row.take_header();
        let columns = ArtifactColumns {
            kind: row.kind,
            repository: row.repository,
            number: row.number,
        };
        Self {
            header,
            session_id: row.session_id,
            artifact: columns
                .try_into()
                .expect("the store writes an artifact's columns from its `Artifact`"),
            url: row.url,
            title: row.title,
        }
    }
}

/// A `core_link` row, stored flat: `kind` is `batch` on the header row, else the link kind,
/// `parent_event_id` is set only on edges and `hash` only on hashes. Named for its table, since
/// `Link` is the schema's.
#[derive(Debug, Row, Serialize)]
pub(crate) struct CoreLink {
    #[serde(with = "tenant")]
    tenant_id: TenantId,
    linker: LinkerId,
    linker_version: u32,
    #[serde(with = "id")]
    unit: EventId,
    generation: u64,
    unit_version: u64,
    #[serde(with = "digest")]
    unit_digest: UnitDigest,
    kind: &'static str,
    #[serde(with = "id")]
    child_event_id: EventId,
    #[serde(with = "id::option")]
    parent_event_id: Option<EventId>,
    hash: Option<[u8; 32]>,
}

impl From<LinkRow> for CoreLink {
    fn from(row: LinkRow) -> Self {
        let LinkRow { batch, entry } = row;
        let (kind, child_event_id, parent_event_id, hash) = match entry {
            BatchEntry::Header => (HEADER_KIND, batch.unit(), None, None),
            BatchEntry::Link(Link::Edge {
                kind,
                child,
                parent,
            }) => (kind.as_str(), child, Some(parent), None),
            BatchEntry::Link(Link::Mark { kind, child }) => (kind.as_str(), child, None, None),
            BatchEntry::Link(Link::Hash { kind, child, hash }) => {
                (kind.as_str(), child, None, Some(*hash.as_bytes()))
            }
        };
        Self {
            tenant_id: batch.tenant_id(),
            linker: batch.linker().clone(),
            linker_version: batch.linker_version(),
            unit: batch.unit(),
            generation: batch.generation(),
            unit_version: batch.unit_version(),
            unit_digest: batch.unit_digest(),
            kind,
            child_event_id,
            parent_event_id,
            hash,
        }
    }
}

/// A `core_pipeline_range` row.
#[derive(Debug, Row, Serialize, Deserialize)]
pub(crate) struct PipelineRange {
    #[serde(with = "tenant")]
    tenant_id: TenantId,
    #[serde(with = "id")]
    event_id: EventId,
    #[serde(with = "id::option")]
    session_id: Option<SessionId>,
    normalizer: NormalizerId,
    normalizer_version: u32,
    raw_table: RawTable,
    block_first: u64,
    block_last: u64,
    #[serde(with = "nanos")]
    ts: DateTime<Utc>,
    #[serde(with = "nanos::option")]
    first_ts: Option<DateTime<Utc>>,
    stream: StreamName,
    #[serde(with = "empty_as_none")]
    harness_version: Option<HarnessVersion>,
    #[serde(with = "empty_as_none")]
    record_kind: Option<RecordKind>,
    mapped_count: u64,
    duplicate_count: u64,
    skipped_count_by_rule: BTreeMap<String, u64>,
    unmapped_count: u64,
    malformed_count: u64,
    oversized_count: u64,
    flagged_count_by_flag: BTreeMap<String, u64>,
    untested_version_count: u64,
    extra_path_overflow_count: u64,
}

impl From<PipelineRangeRow> for PipelineRange {
    fn from(row: PipelineRangeRow) -> Self {
        let PipelineRangeRow {
            tenant_id,
            event_id,
            session_id,
            normalizer,
            normalizer_version,
            raw_table,
            block_first,
            block_last,
            ts,
            first_ts,
            stream,
            harness_version,
            record_kind,
            mapped_count,
            duplicate_count,
            skipped_count_by_rule,
            unmapped_count,
            malformed_count,
            oversized_count,
            flagged_count_by_flag,
            untested_version_count,
            extra_path_overflow_count,
        } = row;
        Self {
            tenant_id,
            event_id,
            session_id,
            normalizer,
            normalizer_version,
            raw_table,
            block_first,
            block_last,
            ts,
            first_ts,
            stream,
            harness_version,
            record_kind,
            mapped_count,
            duplicate_count,
            skipped_count_by_rule,
            unmapped_count,
            malformed_count,
            oversized_count,
            flagged_count_by_flag,
            untested_version_count,
            extra_path_overflow_count,
        }
    }
}

/// A stored core row's id and the record that first wrote it, as the existence check reads
/// them.
#[derive(Debug, Row, Deserialize)]
pub(crate) struct StoredWriter {
    #[serde(with = "id")]
    pub(crate) event_id: EventId,
    // The tuple's elements, since the client can't parse a named tuple's type.
    #[serde(rename = "raw_ref.table")]
    pub(crate) table: RawTable,
    #[serde(rename = "raw_ref.block")]
    pub(crate) block: u64,
    #[serde(rename = "raw_ref.offset")]
    pub(crate) offset: u64,
}

/// A stored row's id, as the existence check of a table without `raw_ref` reads it.
#[derive(Debug, Row, Deserialize)]
pub(crate) struct StoredId {
    #[serde(with = "id")]
    pub(crate) event_id: EventId,
}

/// A `core_session_block` row, written only: a replay reads its columns by query.
#[derive(Debug, Row, Serialize)]
pub(crate) struct SessionBlock {
    #[serde(with = "tenant")]
    tenant_id: TenantId,
    harness: HarnessKind,
    #[serde(with = "id::option")]
    session_id: Option<SessionId>,
    raw_table: RawTable,
    stream: StreamName,
    block: u64,
    record_count: u64,
    index_version: u32,
    #[serde(with = "nanos")]
    ts: DateTime<Utc>,
}

impl From<&SessionBlockRow> for SessionBlock {
    fn from(row: &SessionBlockRow) -> Self {
        let SessionBlockRow {
            tenant_id,
            harness,
            session_id,
            raw_table,
            stream,
            block,
            record_count,
            index_version,
            ts,
        } = row.clone();
        Self {
            tenant_id,
            harness,
            session_id,
            raw_table,
            stream,
            block,
            record_count,
            index_version,
            ts,
        }
    }
}

/// `TenantId` as ClickHouse's `UUID`.
pub(crate) mod tenant {
    use scry_schema::TenantId;
    use serde::{Deserializer, Serializer};

    pub(crate) fn serialize<S: Serializer>(
        tenant: &TenantId,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        clickhouse::serde::uuid::serialize(tenant.as_uuid(), serializer)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<TenantId, D::Error> {
        clickhouse::serde::uuid::deserialize(deserializer).map(TenantId::from_uuid)
    }
}

/// An `EventId` as `FixedString(16)`.
pub(crate) mod id {
    use scry_schema::EventId;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub(crate) fn serialize<E, S: Serializer>(
        id: &EventId<E>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        id.as_bytes().serialize(serializer)
    }

    pub(crate) fn deserialize<'de, E, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<EventId<E>, D::Error> {
        <[u8; 16]>::deserialize(deserializer).map(EventId::from_bytes)
    }

    /// An optional `EventId` as `Nullable(FixedString(16))`.
    pub(super) mod option {
        use scry_schema::EventId;
        use serde::{Deserialize, Deserializer, Serialize, Serializer};

        #[expect(
            clippy::ref_option,
            reason = "serde's `with` passes the field by reference"
        )]
        pub(in super::super) fn serialize<E, S: Serializer>(
            id: &Option<EventId<E>>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            id.map(|id| *id.as_bytes()).serialize(serializer)
        }

        pub(in super::super) fn deserialize<'de, E, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Option<EventId<E>>, D::Error> {
            Ok(<Option<[u8; 16]>>::deserialize(deserializer)?.map(EventId::from_bytes))
        }
    }
}

/// A `UnitDigest` as `FixedString(16)`.
mod digest {
    use scry_schema::UnitDigest;
    use serde::{Serialize, Serializer};

    pub(super) fn serialize<S: Serializer>(
        digest: &UnitDigest,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        digest.as_bytes().serialize(serializer)
    }
}

/// An optional value stored as an empty string when absent, as the `LowCardinality(String)`
/// columns `host` and `harness_version` hold unknowns.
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
        let text = String::deserialize(deserializer)?;
        if text.is_empty() {
            return Ok(None);
        }
        text.parse().map(Some).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use scry_schema::{EdgeKind, HashKind, LinkBatch, Unit};
    use uuid::Uuid;

    use super::*;

    fn session(byte: u8) -> SessionId {
        EventId::from_bytes([byte; 16])
    }

    // `HEADER_KIND` and the flattening repeat `scry-schema`'s private `FlatLinkRow`; this
    // holds them to what the schema serializes.
    #[test]
    fn link_rows_store_what_the_schema_serializes() {
        let batch = LinkBatch::new(
            TenantId::from_uuid(Uuid::from_u128(7)),
            "synthetic.root_session".parse().expect("valid id"),
            1,
            Unit::Session(session(3)),
            3,
            [],
        );
        let edge = Link::Edge {
            kind: EdgeKind::RootSession,
            child: session(2).into(),
            parent: session(1).into(),
        };
        let hash = Link::Hash {
            kind: HashKind::RunHash,
            child: session(2).into(),
            hash: Sha256Hash::from_bytes([4; 32]),
        };
        for row in batch.rows(&[edge, hash]) {
            let schema = serde_json::to_value(&row).expect("serializes");
            let stored = CoreLink::from(row);
            let hex = |id: EventId| serde_json::Value::String(id.to_string());
            assert_eq!(schema["kind"], stored.kind);
            assert_eq!(schema["child_event_id"], hex(stored.child_event_id));
            assert_eq!(
                schema["parent_event_id"],
                stored.parent_event_id.map_or(serde_json::Value::Null, hex)
            );
            assert_eq!(
                schema["hash"],
                stored.hash.map_or(serde_json::Value::Null, |bytes| {
                    serde_json::Value::String(Sha256Hash::from_bytes(bytes).to_string())
                })
            );
            assert_eq!(schema["unit"], hex(stored.unit));
            assert_eq!(schema["generation"], stored.generation);
        }
    }
}
