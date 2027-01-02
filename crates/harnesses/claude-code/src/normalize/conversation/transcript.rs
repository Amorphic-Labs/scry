//! Transcript lines to `core_session`, `core_turn`, `core_message` and its content,
//! `core_llm_call` with its end fact and iterations, `core_claude_code_api_request` (one row
//! per request attempt) with its settings in `core_content_claude_code_requests`, the request
//! replay records' blobs and shapes in `core_content_claude_code_request_parts` with their meta
//! facts in `core_claude_code_request_part`,
//! `core_claude_code_model_fallback`, `core_compaction`, and `core_error` with its message
//! template.
//!
//! Parser rules, each pinned by a fixture in `tests.rs`. Several follow what agentsview
//! (<https://github.com/kenn-io/agentsview>) and ccusage (<https://github.com/ccusage/ccusage>)
//! learned from the same files; an `agentsview #` number is an issue or pull request there:
//! - a response streamed over several lines shares one `message.id` and `requestId`, so every
//!   line maps to one call row and the first row wins; output and the end fact come only from
//!   a line with a `stop_reason`, so a run split across ranges stays one call;
//! - `compact_boundary` lines are compactions and `isCompactSummary` lines are messages, never
//!   prompts;
//! - a `queued_command` attachment is a prompt queued while a turn ran, by a person or by Claude
//!   Code (`QueuedCommand::is_person_turn` says which), which the model gets mid-turn as a user
//!   message no `user` line records: a user message in the running turn;
//! - `parentUuid` names the message's parent; a line naming `agentId` belongs to that subagent
//!   unless its `isSidechain` is `false`;
//! - every attachment line that holds the text Claude Code sent the model for it (`rendered`) is
//!   a message the harness wrote, in the role it was sent as;
//! - every agent loop is a turn, whoever started it, and who started it is Claude Code's own
//!   `turnOrigin` on the line that opened the loop's query;
//! - each assistant line with a final `stop_reason`, and each interrupt marker, reports its
//!   loop's end, and the latest report is the turn's end;
//! - cache writes split into their 5-minute and 1-hour buckets from `usage.cache_creation`
//!   (agentsview #1520), an iteration without its own from its call's ([`Usage::iterations`]).

pub(crate) mod live;

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::str::FromStr;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use scry_count::call_tokens_max;
use scry_pipeline::{
    KindDeclaration, MapOutcome, MappedRows, Normalizer, RawInput, RawLog, RawRecord, RawSignal,
    RowContext, RuleName, SkipRule, SkippedRecord, message_template, token_count,
};
use scry_schema::{
    ApiErrorCode, ClaudeCodeApiRequestRow, ClaudeCodeLlmCallEndRow, ClaudeCodeLlmCallIterationRow,
    ClaudeCodeModelFallbackRow, ClaudeCodeRequestPartKind, ClaudeCodeRequestPartRow, CompactionRow,
    CompactionTrigger, ContentClaudeCodeRequestRow, ContentMessageRow, CoreRow, CoreTable,
    Entrypoint, ErrorClass, ErrorRow, EventId, FallibleRow, GIT_BRANCH_EVENT_KIND, HookEvent,
    HostPath, InferenceGeo, LlmCallId, LlmCallRow, MessageRole, MessageRow, ModelFallbackScope,
    ModelId, NativeId, NormalizerId, ReasoningEffort, RecordKind, Relation, RequestBase,
    STORED_RESULT, ServiceTier, SessionEventRow, SessionId, SessionRow, Sha256Hash, Speed,
    StepHeader, StepStatus, StoredResult, TokenBuckets, TurnEndRow, TurnId, TurnRow, TurnStarter,
    UncountedReason,
};
use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;

use super::{
    CacheWrites, KIND, attempt_id, call_id, ended_step, message_id, open_step, owner, session_id,
    session_tokens, turn_id,
};
use crate::capture::{
    copied_request, is_fork_copy, lenient, line_agent, line_prompt, workflow_run_id,
};
use crate::normalize::inventory::{CONVERSATION_TRANSCRIPT, TRANSCRIPT_KINDS, transcript_kind};
use crate::normalize::tools::{is_subagent_tool, stored_results};
use crate::normalize::{ForkedFrom, Identity, workflow_run_attributes};

/// The model Claude Code names on the lines it writes itself, which no API call made.
const SYNTHETIC_MODEL: &str = "<synthetic>";

/// The attribute on a call's end fact when its stop line's `usage.iterations` is empty, the
/// mark of a cut response kept as the call.
pub(crate) const EMPTY_ITERATIONS: &str = "claude-code.usage_iterations_empty";
/// The attribute on a synthetic message row that reports a cut stream, with its cause.
pub(crate) const STREAM_CUT_CAUSE: &str = "claude-code.stream_cut_cause";
/// The attribute on a failed try's error row with the retry's number.
const RETRY_ATTEMPT: &str = "claude-code.retry_attempt";
/// The attribute on a failed try's error row with how many retries the request may take.
const MAX_RETRIES: &str = "claude-code.max_retries";
/// The attribute on a failed try's error row with how long Claude Code waits before the next
/// try, in milliseconds.
const RETRY_IN_MS: &str = "claude-code.retry_in_ms";
/// The attribute on a failed try's error row with what Claude Code retries: `request_retry`, or
/// `connection_retry` for a dropped connection.
const RETRY_SOURCE: &str = "claude-code.retry_source";

scry_pipeline::read_kinds! {
    /// An attachment kind whose lines can hold the text Claude Code sent the model for them: each
    /// type 2.1.312 renders for the model, but `queued_command`, a `ReadKind`.
    pub(crate) enum RenderedAttachment {
        AccountMemoryRecall => "attachment/account_memory_recall",
        AdvisorTool => "attachment/advisor_tool",
        AgentListingDelta => "attachment/agent_listing_delta",
        AgentMention => "attachment/agent_mention",
        ArtifactOpeningPrefetch => "attachment/artifact_opening_prefetch",
        AsyncHookResponse => "attachment/async_hook_response",
        AtMentionReference => "attachment/at_mention_reference",
        AutoMode => "attachment/auto_mode",
        AutoModeExit => "attachment/auto_mode_exit",
        BashOutputAudienceNote => "attachment/bash_output_audience_note",
        BatchingReminder => "attachment/batching_reminder",
        BudgetUsd => "attachment/budget_usd",
        CompactFileReference => "attachment/compact_file_reference",
        ContextSections => "attachment/context_sections",
        CoordinatorContext => "attachment/coordinator_context",
        CoworkMemoryContext => "attachment/cowork_memory_context",
        CriticalSystemReminder => "attachment/critical_system_reminder",
        Date => "attachment/date",
        DateChange => "attachment/date_change",
        DeferredToolsDelta => "attachment/deferred_tools_delta",
        Diagnostics => "attachment/diagnostics",
        DirSyncNotice => "attachment/dir_sync_notice",
        Directory => "attachment/directory",
        DynamicSkill => "attachment/dynamic_skill",
        EditedTextFile => "attachment/edited_text_file",
        ElapsedTimeReminder => "attachment/elapsed_time_reminder",
        Environment => "attachment/environment",
        File => "attachment/file",
        ForkBriefing => "attachment/fork_briefing",
        HookAdditionalContext => "attachment/hook_additional_context",
        HookBlockingError => "attachment/hook_blocking_error",
        HookStoppedContinuation => "attachment/hook_stopped_continuation",
        HookSuccess => "attachment/hook_success",
        InlinedImagePaths => "attachment/inlined_image_paths",
        Instructions => "attachment/instructions",
        InvokedSkills => "attachment/invoked_skills",
        Language => "attachment/language",
        McpDroppedToolsDelta => "attachment/mcp_dropped_tools_delta",
        McpInstructionsDelta => "attachment/mcp_instructions_delta",
        McpResource => "attachment/mcp_resource",
        MemoryUpdate => "attachment/memory_update",
        Model => "attachment/model",
        NestedMemory => "attachment/nested_memory",
        OpenedFileInIde => "attachment/opened_file_in_ide",
        OutputLimitNote => "attachment/output_limit_note",
        OutputStyle => "attachment/output_style",
        OutputStyleInstructions => "attachment/output_style_instructions",
        OutputTokenUsage => "attachment/output_token_usage",
        PdfReference => "attachment/pdf_reference",
        PeerMention => "attachment/peer_mention",
        PlanFileReference => "attachment/plan_file_reference",
        PlanMode => "attachment/plan_mode",
        PlanModeExit => "attachment/plan_mode_exit",
        PlanModeReentry => "attachment/plan_mode_reentry",
        PrefixDelta => "attachment/prefix_delta",
        Proactivity => "attachment/proactivity",
        ReadTruncationNotice => "attachment/read_truncation_notice",
        RelevantMemories => "attachment/relevant_memories",
        RemoteSessionChange => "attachment/remote_session_change",
        SandboxInstructions => "attachment/sandbox_instructions",
        SecondaryReminder => "attachment/secondary_reminder",
        SelectedLinesInDiff => "attachment/selected_lines_in_diff",
        SelectedLinesInIde => "attachment/selected_lines_in_ide",
        SessionContext => "attachment/session_context",
        SilentTurnReminder => "attachment/silent_turn_reminder",
        SkillListing => "attachment/skill_listing",
        SkillMention => "attachment/skill_mention",
        TaskReminder => "attachment/task_reminder",
        TaskStatus => "attachment/task_status",
        TeamContext => "attachment/team_context",
        TeammateMailbox => "attachment/teammate_mailbox",
        ThreadState => "attachment/thread_state",
        TodoReminder => "attachment/todo_reminder",
        TokenUsage => "attachment/token_usage",
        ToolHostsCorrection => "attachment/tool_hosts_correction",
        ToolHostsNotice => "attachment/tool_hosts_notice",
        ToolSearchUsageReminder => "attachment/tool_search_usage_reminder",
        TotalTokensReminder => "attachment/total_tokens_reminder",
        UltraEffortEnter => "attachment/ultra_effort_enter",
        UltraEffortExit => "attachment/ultra_effort_exit",
        UltrathinkEffort => "attachment/ultrathink_effort",
        UnknownCommandFallback => "attachment/unknown_command_fallback",
        WorkflowKeywordRequest => "attachment/workflow_keyword_request",
        WorkflowSizeGuidelineChange => "attachment/workflow_size_guideline_change",
    }
}

/// Maps the transcript kinds the stream's inventory routes here; a line that breaks Claude Code's
/// schema is malformed.
pub(crate) struct TranscriptNormalizer(Identity);

impl TranscriptNormalizer {
    pub(crate) fn new() -> Self {
        Self(Identity::new(
            CONVERSATION_TRANSCRIPT,
            [Arc::clone(&TRANSCRIPT_KINDS)],
        ))
    }
}

impl Normalizer for TranscriptNormalizer {
    fn id(&self) -> &NormalizerId {
        &self.0.id
    }

    fn version(&self) -> u32 {
        20
    }

    fn inputs(&self) -> &[RawInput] {
        &self.0.inputs
    }

    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        let RawSignal::Log(log) = &record.raw().signal else {
            return MapOutcome::Malformed;
        };
        let Some(kind) = transcript_kind(record.raw()) else {
            return MapOutcome::Malformed;
        };
        let source_offset = record.raw().file_offset();
        let line = Line {
            record,
            source_offset,
            stored_results: BTreeMap::new(),
        };
        if RenderedAttachment::parse(kind.as_str()).is_some() {
            return line.rendered_attachment(&kind, &log.body);
        }
        let Some(kind) = ReadKind::parse(kind.as_str()) else {
            return MapOutcome::Unmapped;
        };
        // Every kind but a request replay record and a running total is a conversation entry.
        let mut entry = match kind {
            ReadKind::ApiRequest => return ApiRequestLine::map(record, log),
            ReadKind::ApiRequestBlob => return BlobLine::map(record, log),
            ReadKind::ApiRequestShape => return ShapeLine::map(record, log),
            ReadKind::CostState => return session_tokens::map(record, log),
            ReadKind::User
            | ReadKind::Assistant
            | ReadKind::CompactBoundary
            | ReadKind::ModelFallback
            | ReadKind::ModelRefusalFallback
            | ReadKind::Informational
            | ReadKind::ApiError
            | ReadKind::QueuedCommand
            | ReadKind::MaxTurnsReached => match serde_json::from_str::<Entry>(&log.body) {
                Ok(entry) if is_fork_copy(record.raw(), entry.forked_from.as_ref()) => {
                    return line.fork_copy(&entry);
                }
                Ok(entry) => entry,
                Err(_) => return MapOutcome::Malformed,
            },
        };
        let system = || serde_json::from_str::<SystemLine>(&log.body).ok();
        let rows = match kind {
            ReadKind::User => line
                .with_stored_results(&entry)
                .user(&entry, Writer::of_turn(entry.is_person_turn())),
            ReadKind::Assistant if entry.is_fork_launch() => {
                let mut rows = vec![line.session(&entry)];
                rows.extend(line.branch_event(&entry));
                rows.extend(line.message(&entry, MessageRole::Assistant, Writer::ForkLaunch));
                rows
            }
            ReadKind::Assistant if entry.is_zero_usage_copy() => {
                return MapOutcome::Skipped(ZERO_USAGE_COPY);
            }
            ReadKind::Assistant => return line.assistant(&mut entry),
            ReadKind::CompactBoundary => match system() {
                Some(system) => vec![system.compaction(&entry, record)],
                None => return MapOutcome::Malformed,
            },
            ReadKind::ModelFallback => match system()
                .and_then(|system| system.fallback(&entry, record, ModelFallbackScope::Turn))
            {
                Some(row) => vec![row],
                None => return MapOutcome::Malformed,
            },
            ReadKind::ModelRefusalFallback => match system()
                .and_then(|system| system.fallback(&entry, record, system.refusal_scope()))
            {
                Some(row) => vec![row],
                None => return MapOutcome::Malformed,
            },
            ReadKind::Informational => match system() {
                Some(system) => system.notice(&entry, record, source_offset),
                None => return MapOutcome::Malformed,
            },
            ReadKind::ApiError => match system().and_then(|system| line.failed_try(&entry, system))
            {
                Some(rows) => rows,
                None => return MapOutcome::Malformed,
            },
            ReadKind::QueuedCommand => return line.queued_command(entry, &log.body),
            // The model asked for more tools, so no reply ends the turn.
            ReadKind::MaxTurnsReached => {
                let mut rows = vec![line.session(&entry)];
                rows.extend(line.turn_end(&entry, StepStatus::Error));
                rows
            }
            ReadKind::ApiRequest
            | ReadKind::ApiRequestBlob
            | ReadKind::ApiRequestShape
            | ReadKind::CostState => {
                unreachable!("mapped before the line is read as an entry")
            }
        };
        MapOutcome::Mapped(MappedRows::new(rows).expect("every arm writes a row"))
    }
}

/// A fork's copy can supply the fork's session or a call under the original request's id.
/// For copies marked by `forkedFrom` or a queued prompt the parent's file still supplies
/// the call. Pipeline health counts forks missing that parent.
pub(crate) const FORK_COPY: SkipRule = SkipRule {
    name: RuleName::new("fork_copy"),
    source: "Claude Code 2.1.312: a fork copies its parent's lines with `forkedFrom`; \
             2.1.332 and 2.1.358 transcripts: interactive and headless forks can instead name \
             the session that asked for an answer in its copy's `requestSessionId`; \
             a line marked by `forkedFrom` or the queued prompt writes only the fork's session \
             when it names the parent. An otherwise unmarked answer naming its requester writes \
             the call in that session. The tools reader skips copies",
    record: SkippedRecord::Copy,
};
/// An assistant line Claude Code appends again with zero usage, which no answer has.
/// The original line, earlier in the same file, writes its rows.
pub(crate) const ZERO_USAGE_COPY: SkipRule = SkipRule {
    name: RuleName::new("zero_usage_copy"),
    source: "Claude Code 2.1.312 re-appends assistant lines with zero usage",
    record: SkippedRecord::Copy,
};
/// An attachment whose line holds no text for the model: it carries no `rendered`.
pub(crate) const NOT_RENDERED: SkipRule = SkipRule {
    name: RuleName::new("not_rendered"),
    source: "Claude Code 2.1.312 stores what an attachment sends the model as `rendered`, only \
             when it is non-empty and all text; `poll_events`, `project_doc_reads` and `todo` \
             send nothing, nor do `message_pdf_reads` and `tool_results_cut`, which 2.1.325 adds",
    record: SkippedRecord::NothingToWrite,
};
/// A peer's handback report a compaction carried over from a `user` line as a new
/// `queued_command` line, whose text that line holds.
const CARRIED_HANDBACK: SkipRule = SkipRule {
    name: RuleName::new("carried_handback"),
    source: "Claude Code 2.1.325 turns a `user` line holding an undelivered peer handback into a \
             `queued_command` attachment with a new `source_uuid` and `carriedByCompaction` true \
             after a compaction",
    record: SkippedRecord::Copy,
};

scry_pipeline::read_kinds! {
    /// A transcript kind this normalizer maps (2.1.312); the stream's inventory routes only
    /// these and `RenderedAttachment`'s kinds. Its name is the line's `type`, then `/subtype`
    /// for a `system` line and `/attachment.type` for an attachment.
    pub(crate) enum ReadKind {
        User => "user",
        Assistant => "assistant",
        ApiRequest => "api-request",
        ApiRequestBlob => "api-request-blob",
        ApiRequestShape => "api-request-shape",
        CostState => "cost-state",
        CompactBoundary => "system/compact_boundary",
        ModelFallback => "system/model_fallback",
        ModelRefusalFallback => "system/model_refusal_fallback",
        Informational => "system/informational",
        ApiError => "system/api_error",
        QueuedCommand => "attachment/queued_command",
        MaxTurnsReached => "attachment/max_turns_reached",
    }
}

/// An `attachment/queued_command` line's attachment.
#[derive(Deserialize)]
struct QueuedCommandLine {
    attachment: QueuedCommand,
}

/// A prompt queued while a turn ran: its text, or content blocks with its images, and the marks
/// that say whether a person queued it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueuedCommand {
    prompt: Value,
    #[serde(default, deserialize_with = "lenient")]
    command_mode: Option<CommandMode>,
    #[serde(default)]
    is_meta: Option<bool>,
    #[serde(default)]
    origin: Option<Origin>,
    /// Whether it is a copy of a `user` line's handback report, carried over a compaction.
    #[serde(default)]
    carried_by_compaction: bool,
}

impl QueuedCommand {
    /// Whether a person queued it, as Claude Code 2.1.312 decides: in no `task-notification` mode,
    /// not `isMeta`, and with no origin but a person's.
    fn is_person_turn(&self) -> bool {
        !matches!(self.command_mode, Some(CommandMode::TaskNotification))
            && self.is_meta != Some(true)
            && self.origin.as_ref().is_none_or(Origin::is_human)
    }
}

/// How a prompt was queued: as a background task's notification, or any other mode.
#[derive(Clone, Copy)]
enum CommandMode {
    TaskNotification,
    Other,
}

impl FromStr for CommandMode {
    type Err = Infallible;

    fn from_str(mode: &str) -> Result<Self, Self::Err> {
        Ok(match mode {
            "task-notification" => Self::TaskNotification,
            _ => Self::Other,
        })
    }
}

/// Only an explicit null `parentUuid` identifies the root of a sidechain.
#[derive(Debug, Default, Deserialize)]
#[serde(from = "Value")]
enum Parent {
    Root,
    Message(NativeId),
    #[default]
    Unknown,
}

impl From<Value> for Parent {
    fn from(value: Value) -> Self {
        match value {
            Value::Null => Self::Root,
            Value::String(id) => id.parse().map_or(Self::Unknown, Self::Message),
            _ => Self::Unknown,
        }
    }
}

impl Parent {
    fn event_id(&self) -> Option<EventId> {
        match self {
            Self::Message(id) => Some(message_id(id)),
            Self::Root | Self::Unknown => None,
        }
    }
}

/// A conversation line: a `user` or `assistant` line, and the fields of a `system` or attachment
/// line it shares with them.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry<R = serde::de::IgnoredAny> {
    #[serde(default, rename = "type", deserialize_with = "lenient")]
    kind: Option<String>,
    uuid: NativeId,
    session_id: NativeId,
    #[serde(default, deserialize_with = "lenient")]
    agent_id: Option<NativeId>,
    #[serde(default)]
    is_sidechain: Option<bool>,
    #[serde(default)]
    forked_from: Option<ForkedFrom>,
    #[serde(default, deserialize_with = "lenient")]
    request_session_id: Option<NativeId>,
    #[serde(default)]
    parent_uuid: Parent,
    tool_use_result: Option<R>,
    #[serde(default, deserialize_with = "lenient")]
    api_error: Option<String>,
    quota_limits: Option<R>,
    timestamp: DateTime<Utc>,
    #[serde(default, deserialize_with = "lenient")]
    cwd: Option<HostPath>,
    #[serde(default, deserialize_with = "lenient")]
    git_branch: Option<NativeId>,
    #[serde(default, deserialize_with = "lenient")]
    entrypoint: Option<Entrypoint>,
    #[serde(default, deserialize_with = "lenient")]
    prompt_id: Option<NativeId>,
    #[serde(default, deserialize_with = "lenient")]
    request_id: Option<NativeId>,
    /// Which of its response's content blocks the line holds, from 0 (Claude Code 2.1.296).
    #[serde(default)]
    api_block_index: Option<u32>,
    /// The `id` of the `api-request` line of the attempt that answered, unless a fetch hook
    /// changed the request.
    #[serde(default, deserialize_with = "lenient")]
    request_ref: Option<NativeId>,
    /// What a fetch hook changed in the request, written in place of `requestRef` (Claude Code
    /// 2.1.325).
    #[serde(default)]
    request_hook_changed: Option<RequestHookChanged>,
    #[serde(default, deserialize_with = "lenient")]
    requested_model: Option<ModelId>,
    #[serde(default, deserialize_with = "lenient")]
    effort: Option<ReasoningEffort>,
    #[serde(default)]
    is_meta: Option<bool>,
    #[serde(default)]
    is_compact_summary: Option<bool>,
    #[serde(default)]
    is_visible_in_transcript_only: Option<bool>,
    #[serde(default)]
    origin: Option<Origin>,
    #[serde(default)]
    stacked_expansion: Option<bool>,
    #[serde(default, deserialize_with = "lenient")]
    turn_origin: Option<TurnOrigin>,
    /// Whether a `UserPromptSubmit` hook ended the turn this `user` line reports on (2.1.358).
    #[serde(default)]
    prompt_stop_ends_turn: Option<bool>,
    #[serde(default)]
    is_api_error_message: Option<bool>,
    #[serde(default)]
    api_error_status: Option<u16>,
    #[serde(default, deserialize_with = "lenient")]
    error: Option<ErrorClass>,
    #[serde(default, deserialize_with = "lenient")]
    api_error_code: Option<ApiErrorCode>,
    #[serde(default)]
    api_error_is_transient: Option<bool>,
    /// The failed request's own message (Claude Code 2.1.312).
    #[serde(default, deserialize_with = "lenient")]
    error_details: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    stream_cut_cause: Option<String>,
    /// The subagent type that made an assistant line's request (`agent:builtin:X` and
    /// `agent:custom:X` query sources give `X`).
    #[serde(default, deserialize_with = "lenient")]
    attribution_agent: Option<String>,
    #[serde(default)]
    message: Option<Message>,
    /// An attachment line's attachment.
    #[serde(default)]
    attachment: Option<Attachment<R>>,
}

/// An `assistant` line's `requestHookChanged`, read for `record`: the `id` of the `api-request`
/// line of the attempt that answered, which `requestRef` holds when no fetch hook changed the
/// request.
#[derive(Deserialize)]
struct RequestHookChanged {
    #[serde(default, deserialize_with = "lenient")]
    record: Option<NativeId>,
}

/// Who wrote a line or queued a prompt (Claude Code 2.1.312); absent for a person.
#[derive(Deserialize)]
struct Origin {
    #[serde(default, deserialize_with = "lenient")]
    kind: Option<OriginKind>,
}

impl Origin {
    /// Whether it names a person.
    const fn is_human(&self) -> bool {
        matches!(self.kind, Some(OriginKind::Human))
    }
}

/// An origin's kind: a person, or any other Claude Code names (a task notification, a peer, a
/// coordinator, a plugin and more).
#[derive(Clone, Copy)]
enum OriginKind {
    Human,
    TaskNotification,
    Other,
}

impl FromStr for OriginKind {
    type Err = Infallible;

    fn from_str(kind: &str) -> Result<Self, Self::Err> {
        Ok(match kind {
            "human" => Self::Human,
            "task-notification" => Self::TaskNotification,
            _ => Self::Other,
        })
    }
}

/// An attachment line's attachment, read for its type.
#[derive(Deserialize)]
struct Attachment<R> {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default, rename = "hookEvent", deserialize_with = "lenient")]
    hook_event: Option<HookEvent>,
    prompt: Option<R>,
}

/// An attachment line's rendering: the text Claude Code sent the model for it, and the role it
/// sent the text as (Claude Code 2.1.312).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenderedLine {
    #[serde(default)]
    rendered: Option<Vec<Rendered>>,
    #[serde(default)]
    rendered_role: Option<MessageRole>,
    attachment: RenderedFrom,
}

/// The data an attachment's text is rendered from, by the one field a row takes.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenderedFrom {
    #[serde(default, deserialize_with = "lenient")]
    hook_event: Option<HookEvent>,
}

/// One message of a rendering.
#[derive(Deserialize)]
struct Rendered {
    content: RenderedContent,
}

/// A rendered message's content, which Claude Code keeps only when it is all text: a string, or
/// text blocks.
#[derive(Deserialize)]
#[serde(untagged)]
enum RenderedContent {
    Text(String),
    Blocks(Vec<TextBlock>),
}

/// A content block of type `text`.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum TextBlock {
    Text { text: String },
}

/// The ids that place a conversation line in its session: its session's and, on a subagent's
/// line, the agent's. Each line type declares them as its own fields, since a flattened struct
/// makes serde buffer every other key.
#[derive(Clone, Copy, Debug)]
struct LineIds<'l> {
    session_id: &'l NativeId,
    agent_id: Option<&'l NativeId>,
    is_sidechain: Option<bool>,
}

#[derive(Deserialize)]
struct Message {
    #[serde(default, deserialize_with = "lenient")]
    id: Option<NativeId>,
    #[serde(default, deserialize_with = "lenient")]
    model: Option<ModelId>,
    #[serde(default)]
    content: Option<Value>,
    #[serde(default, deserialize_with = "lenient")]
    stop_reason: Option<String>,
    #[serde(default)]
    usage: Option<Usage>,
}

impl Message {
    /// Whether Claude Code wrote it in the model's name, with no API call (`<synthetic>`).
    fn is_synthetic(&self) -> bool {
        self.model
            .as_ref()
            .is_some_and(|model| model.as_str() == SYNTHETIC_MODEL)
    }
}

/// Who wrote a message into the conversation: a person, the model, or Claude Code itself, whose
/// messages are injected.
#[derive(Clone, Copy)]
enum Writer {
    Person,
    /// The model, through `call` when the line names the call that wrote it.
    Model {
        call: Option<LlmCallId>,
    },
    /// The harness copied the parent's request into the child transcript.
    ForkLaunch,
    Harness,
}

impl Writer {
    /// The writer of a `user` or queued line: a person when it is a person's turn, else Claude
    /// Code.
    const fn of_turn(is_person_turn: bool) -> Self {
        if is_person_turn {
            Self::Person
        } else {
            Self::Harness
        }
    }
}

/// Why the API stopped writing a response; `Other` for a reason this version doesn't name.
enum StopReason {
    EndTurn,
    StopSequence,
    MaxTokens,
    Refusal,
    ModelContextWindowExceeded,
    ToolUse,
    PauseTurn,
    Compaction,
    Other,
}

impl FromStr for StopReason {
    type Err = Infallible;

    fn from_str(reason: &str) -> Result<Self, Self::Err> {
        Ok(match reason {
            "end_turn" => Self::EndTurn,
            "stop_sequence" => Self::StopSequence,
            "max_tokens" => Self::MaxTokens,
            "refusal" => Self::Refusal,
            "model_context_window_exceeded" => Self::ModelContextWindowExceeded,
            "tool_use" => Self::ToolUse,
            "pause_turn" => Self::PauseTurn,
            "compaction" => Self::Compaction,
            _ => Self::Other,
        })
    }
}

/// Who Claude Code says started the query a line opens (`turnOrigin`, its own classification of
/// the line's `origin`, `isMeta` and `promptSource`); `Other` for a value this version doesn't
/// name.
#[derive(Clone, Copy)]
enum TurnOrigin {
    Human,
    Sdk,
    Scheduled,
    TaskNotification,
    AutoContinuation,
    Peer,
    HostSynthetic,
    System,
    Unknown,
    Other,
}

impl FromStr for TurnOrigin {
    type Err = Infallible;

    fn from_str(origin: &str) -> Result<Self, Self::Err> {
        Ok(match origin {
            "human" => Self::Human,
            "sdk" => Self::Sdk,
            "scheduled" => Self::Scheduled,
            "task_notification" => Self::TaskNotification,
            "auto_continuation" => Self::AutoContinuation,
            "peer" => Self::Peer,
            "host_synthetic" => Self::HostSynthetic,
            "system" => Self::System,
            "unknown" => Self::Unknown,
            _ => Self::Other,
        })
    }
}

impl TurnOrigin {
    /// The starter it names: a person at Claude Code's prompt or at an SDK host's, or Claude
    /// Code itself, a schedule, another session or a host's own injection; none when Claude Code
    /// doesn't know or scry doesn't name the value.
    const fn starter(self) -> Option<TurnStarter> {
        match self {
            Self::Human | Self::Sdk => Some(TurnStarter::Person),
            Self::Scheduled
            | Self::TaskNotification
            | Self::AutoContinuation
            | Self::Peer
            | Self::HostSynthetic
            | Self::System => Some(TurnStarter::Harness),
            Self::Unknown | Self::Other => None,
        }
    }
}

impl StopReason {
    /// Whether the response is its loop's last. The loop goes on after a tool call, a pause or
    /// a server-side compaction, and an unnamed reason ends nothing until scry names it.
    fn is_final(&self) -> bool {
        match self {
            Self::EndTurn
            | Self::StopSequence
            | Self::MaxTokens
            | Self::Refusal
            | Self::ModelContextWindowExceeded => true,
            Self::ToolUse | Self::PauseTurn | Self::Compaction | Self::Other => false,
        }
    }
}

/// The token counts of a call or of one of its iterations, as the API reports them.
#[derive(Deserialize)]
pub(crate) struct Counts {
    #[serde(default, deserialize_with = "token_count")]
    input_tokens: Option<u64>,
    #[serde(default, deserialize_with = "token_count")]
    cache_read_input_tokens: Option<u64>,
    #[serde(default, deserialize_with = "token_count")]
    cache_creation_input_tokens: Option<u64>,
    #[serde(default, deserialize_with = "token_count")]
    output_tokens: Option<u64>,
    #[serde(default)]
    cache_creation: Option<CacheCreation>,
}

#[derive(Deserialize)]
struct CacheCreation {
    #[serde(default, deserialize_with = "token_count")]
    ephemeral_5m_input_tokens: Option<u64>,
    #[serde(default, deserialize_with = "token_count")]
    ephemeral_1h_input_tokens: Option<u64>,
}

#[derive(Deserialize)]
pub(crate) struct Usage {
    #[serde(flatten)]
    pub(crate) counts: Counts,
    #[serde(default)]
    pub(crate) output_tokens_details: Option<OutputTokensDetails>,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) service_tier: Option<ServiceTier>,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) inference_geo: Option<InferenceGeo>,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) speed: Option<Speed>,
    #[serde(default)]
    pub(crate) iterations: Option<Vec<Iteration>>,
}

/// What `output_tokens` is made of.
#[derive(Deserialize)]
pub(crate) struct OutputTokensDetails {
    #[serde(default, deserialize_with = "token_count")]
    pub(crate) thinking_tokens: Option<u64>,
}

#[derive(Deserialize)]
pub(crate) struct Iteration {
    #[serde(flatten)]
    pub(crate) counts: Counts,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) model: Option<ModelId>,
}

impl Iteration {
    fn effective_model<'a>(&'a self, message: &'a Message) -> Option<&'a ModelId> {
        self.model.as_ref().or(message.model.as_ref())
    }
}

impl Usage {
    /// Whether the usage names a count the model can't have taken or written
    /// ([`call_tokens_max`]).
    pub(crate) fn is_implausible(&self, model: Option<&ModelId>) -> bool {
        let max = |model: Option<&ModelId>| call_tokens_max(model.map(ModelId::as_str));
        let thinking = self
            .output_tokens_details
            .as_ref()
            .and_then(|details| details.thinking_tokens);
        // The call's own counts add up its iterations'.
        let iteration_count = self.iterations.as_ref().map_or(1, |all| all.len().max(1));
        let call_max = max(model).saturating_mul(iteration_count as u64);
        self.counts
            .all()
            .chain(thinking)
            .any(|count| count > call_max)
            || self.iterations.iter().flatten().any(|iteration| {
                let max = max(iteration.model.as_ref().or(model));
                iteration.counts.all().any(|count| count > max)
            })
    }

    /// Each iteration with its buckets, output included. Claude Code writes the call's cache write
    /// split on each iteration; one that has only the total takes its split from the call's, where
    /// the iterations' totals add up to the call's and leave it only one.
    pub(crate) fn iterations(&self) -> impl Iterator<Item = (&Iteration, TokenBuckets)> {
        let iterations = self.iterations.as_deref().unwrap_or_default();
        let total = iterations.iter().try_fold(0_u64, |total, iteration| {
            total.checked_add(iteration.counts.cache_creation_input_tokens?)
        });
        let call = (total.is_some() && total == self.counts.cache_creation_input_tokens)
            .then(|| self.counts.cache_writes());
        iterations.iter().map(move |iteration| {
            let mut tokens = iteration.counts.buckets(true);
            if let (Some(written), None) = (tokens.cache_write_5m, tokens.cache_write_1h)
                && let Some(split) = call.and_then(|call| call.part(written))
            {
                tokens.cache_write_5m = split.five_minutes;
                tokens.cache_write_1h = split.one_hour;
            }
            (iteration, tokens)
        })
    }
}

impl Counts {
    /// Every count it names.
    fn all(&self) -> impl Iterator<Item = u64> {
        let Self {
            input_tokens,
            cache_read_input_tokens,
            cache_creation_input_tokens,
            output_tokens,
            cache_creation,
        } = self;
        let lifetimes = cache_creation.iter().flat_map(
            |&CacheCreation {
                 ephemeral_5m_input_tokens,
                 ephemeral_1h_input_tokens,
             }| [ephemeral_5m_input_tokens, ephemeral_1h_input_tokens],
        );
        [
            *input_tokens,
            *cache_read_input_tokens,
            *cache_creation_input_tokens,
            *output_tokens,
        ]
        .into_iter()
        .chain(lifetimes)
        .flatten()
    }

    fn cache_writes(&self) -> CacheWrites {
        let nested = self.cache_creation.as_ref();
        CacheWrites::split(
            self.cache_creation_input_tokens,
            nested.and_then(|nested| nested.ephemeral_5m_input_tokens),
            nested.and_then(|nested| nested.ephemeral_1h_input_tokens),
        )
    }

    /// The buckets, output only when `with_output`.
    pub(crate) fn buckets(&self, with_output: bool) -> TokenBuckets {
        let cache_writes = self.cache_writes();
        TokenBuckets {
            input_uncached: self.input_tokens,
            cache_read: self.cache_read_input_tokens,
            cache_write_5m: cache_writes.five_minutes,
            cache_write_1h: cache_writes.one_hour,
            output: self.output_tokens.filter(|_| with_output),
        }
    }

    /// Whether it counts nothing: a re-appended copy, whose counts are all zero. A reply without
    /// input that wrote output is a gateway's, which doesn't say what it sent.
    fn is_zero_copy(&self) -> bool {
        self.all().all(|count| count == 0)
    }
}

/// The model call an assistant line writes: its message, the id that keys it and its usage.
#[derive(Clone, Copy)]
struct WrittenCall<'e> {
    message: &'e Message,
    /// Its `requestId`, else the API's id of the message, which each line of the response repeats,
    /// else the id of the response's first line: a cloud provider's or a gateway's response can come
    /// without the `request-id` header Claude Code takes the first from.
    request_id: &'e NativeId,
    usage: &'e Usage,
}

impl WrittenCall<'_> {
    /// The call row's `event_id`, which the line's message names.
    fn id(self) -> LlmCallId {
        call_id(self.request_id)
    }

    /// A fork can arrive before its parent or survive alone. Keep its usage on the
    /// injected message, keyed by the original call, without billing the child. Only
    /// the stop line has final output and iterations, as in [`Line::call`].
    fn fork_usage(self) -> Option<String> {
        if self.usage.counts.is_zero_copy() {
            return None;
        }
        let has_stopped = self.message.stop_reason.is_some();
        let iterations = (has_stopped && self.usage.iterations.is_some()).then(|| {
            self.usage
                .iterations()
                .map(|(iteration, tokens)| {
                    serde_json::json!({
                        "model": iteration.effective_model(self.message),
                        "tokens": tokens,
                    })
                })
                .collect::<Vec<_>>()
        });
        Some(
            serde_json::json!({
                "call_id": self.id().to_string(),
                "model": self.message.model,
                "tokens": self.usage.counts.buckets(has_stopped),
                "iterations": iterations,
                "service_tier": self.usage.service_tier,
                "inference_geo": self.usage.inference_geo,
                "speed": self.usage.speed,
            })
            .to_string(),
        )
    }
}

/// The session a line's file belongs to: a subagent's lines name it as `agentId`, with the
/// session that started it as `sessionId`.
#[derive(Debug)]
struct Chain<'e> {
    session: &'e NativeId,
    agent: Option<&'e NativeId>,
}

impl<'l> LineIds<'l> {
    fn chain(self) -> Chain<'l> {
        let agent = line_agent(self.agent_id, self.is_sidechain);
        Chain {
            session: agent.unwrap_or(self.session_id),
            agent,
        }
    }

    /// The session tree's root, which a subagent's line names as its `sessionId`.
    fn root(self) -> Option<SessionId> {
        self.chain().agent.map(|_| session_id(self.session_id))
    }
}

/// How the conversation module reads an `assistant` or `user` line. Every reader of these lines
/// follows it, so they agree on which lines are malformed and which are copies.
pub(crate) enum EntryShape {
    /// The line breaks Claude Code's schema, and writes nothing in any reader.
    Malformed,
    /// A forked session's copy ([`is_fork_copy`]).
    ForkCopy,
    /// An assistant line appended again with zero usage, which writes nothing
    /// (`ZERO_USAGE_COPY`).
    ZeroUsageCopy,
    /// A fork opens with the parent's launch and a placeholder for its result. The child
    /// keeps both messages, but owns neither the tool call nor its result.
    ForkLaunch,
    /// An original line, which every reader maps.
    Original,
}

/// The launching tool named by a fork directive, among placeholders for parallel calls.
pub(crate) fn fork_launcher(blocks: &[Value]) -> Option<NativeId> {
    let (directive, results) = blocks.split_last()?;
    // One placeholder per tool, including siblings the parent called in parallel.
    let mut launcher = None;
    for result in results {
        let Some([content]) = result["content"].as_array().map(Vec::as_slice) else {
            return None;
        };
        if result["type"] != "tool_result"
            || result["tool_use_id"]
                .as_str()
                .is_none_or(|id| id.parse::<NativeId>().is_err())
            || result.get("is_error").is_some()
            || content["type"] != "text"
        {
            return None;
        }
        match content["text"].as_str() {
            Some("Fork started — that fork is you.") => {
                launcher = result["tool_use_id"].as_str()?.parse().ok();
            }
            Some(
                "This is the parent's call, not yours. It may not have run yet, and its result goes to the parent.",
            ) => {}
            _ => return None,
        }
    }
    launcher.filter(|_| directive["type"] == "text" && directive["text"].is_string())
}

impl EntryShape {
    /// The shape of transcript line `body` of `raw`.
    pub(crate) fn of(raw: &RawRecord, body: &str, role: MessageRole) -> Self {
        match serde_json::from_str::<Entry>(body) {
            Err(_) => Self::Malformed,
            Ok(entry)
                if is_fork_copy(raw, entry.forked_from.as_ref())
                    || entry.copied_request().is_some() =>
            {
                Self::ForkCopy
            }
            Ok(entry) if role == MessageRole::Assistant && entry.is_fork_launch() => {
                Self::ForkLaunch
            }
            Ok(entry) if role == MessageRole::User && entry.is_fork_directive() => Self::ForkLaunch,
            Ok(entry) if entry.is_zero_usage_copy() => Self::ZeroUsageCopy,
            Ok(_) => Self::Original,
        }
    }
}

impl<R> Entry<R> {
    fn copied_request(&self) -> Option<&NativeId> {
        copied_request(
            self.kind.as_deref(),
            Some(&self.session_id),
            self.request_session_id.as_ref(),
            self.forked_from.is_some() || self.ids().chain().agent.is_some(),
        )
    }

    /// The original session named by `forkedFrom` or by the request for a copied answer.
    fn fork_parent(&self) -> Option<&NativeId> {
        self.forked_from
            .as_ref()
            .and_then(|from| from.session_id.as_ref())
            .or_else(|| self.copied_request())
    }

    /// Claude Code 2.1.312 gives the parent's subagent block a fresh message UUID at the root of
    /// the child transcript, retaining the parent's request and tool ids.
    fn is_fork_launch(&self) -> bool {
        self.is_sidechain == Some(true)
            && self.agent_id.is_some()
            && matches!(self.parent_uuid, Parent::Root)
            && self.request_id.is_some()
            && self.blocks().iter().any(|block| {
                block["type"] == "tool_use"
                    && block["name"].as_str().is_some_and(is_subagent_tool)
                    && block["id"]
                        .as_str()
                        .is_some_and(|id| id.parse::<NativeId>().is_ok())
                    && block.get("input").is_some()
            })
    }

    /// The placeholder precedes the fork's directive. Keep it inline so that reading the
    /// child never substitutes the parent's final result for the text Claude Code sent.
    fn is_fork_directive(&self) -> bool {
        if self.is_sidechain != Some(true)
            || self.agent_id.is_none()
            || self.tool_use_result.is_some()
        {
            return false;
        }
        fork_launcher(self.blocks()).is_some()
    }

    fn blocks(&self) -> &[Value] {
        self.message
            .as_ref()
            .and_then(|message| message.content.as_ref()?.as_array())
            .map_or(&[], Vec::as_slice)
    }

    /// The call this line writes, when it names a model Claude Code didn't write the line as
    /// itself and isn't an API error line, which made none. The line's message names this call
    /// and no other. None when its counts can't be the model's, so no total takes them
    /// ([`Self::uncounted_reason`]).
    fn written_call(&self) -> Option<WrittenCall<'_>> {
        let message = self.answer()?;
        let usage = message.usage.as_ref()?;
        if usage.counts.all().next().is_none() || usage.is_implausible(message.model.as_ref()) {
            return None;
        }
        Some(WrittenCall {
            message,
            request_id: self.reply_key()?,
            usage,
        })
    }

    /// Why no total counts the answer this line holds: a count its model can't have, or no usage.
    fn uncounted_reason(&self) -> Option<UncountedReason> {
        let answer = self.answer()?;
        match &answer.usage {
            None => Some(UncountedReason::Damaged),
            Some(usage) if usage.counts.all().next().is_none() => Some(UncountedReason::Damaged),
            Some(usage) => usage
                .is_implausible(answer.model.as_ref())
                .then_some(UncountedReason::ImplausibleTokens),
        }
    }

    /// The message of a model's answer: one that names a model, and that Claude Code didn't write
    /// itself, as it does an API error.
    fn answer(&self) -> Option<&Message> {
        self.message.as_ref().filter(|message| {
            self.is_api_error_message != Some(true)
                && message.model.is_some()
                && !message.is_synthetic()
        })
    }

    /// The call this line names, even when it has no usable counts.
    fn reply_key(&self) -> Option<&NativeId> {
        let message = self.answer()?;
        // Each line of a response repeats its usage, so without an id of the response only its first
        // line reports the call.
        let is_first_line = self.api_block_index.is_none_or(|index| index == 0);
        self.request_id
            .as_ref()
            .or(message.id.as_ref())
            .or_else(|| is_first_line.then_some(&self.uuid))
    }

    /// Whether the line is an assistant line appended again with zero usage, which no answer has;
    /// an API error line writes no call. A fork's copy is its own case, which
    /// every reader checks first.
    fn is_zero_usage_copy(&self) -> bool {
        self.written_call()
            .is_some_and(|call| call.usage.counts.is_zero_copy())
    }

    fn ids(&self) -> LineIds<'_> {
        LineIds {
            session_id: &self.session_id,
            agent_id: self.agent_id.as_ref(),
            is_sidechain: self.is_sidechain,
        }
    }

    /// The text of the message's text blocks, or its content when that is a string.
    fn text(&self) -> String {
        match self
            .message
            .as_ref()
            .and_then(|message| message.content.as_ref())
        {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Array(blocks)) => blocks
                .iter()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|block| block.get("text")?.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        }
    }

    fn has_tool_result(&self) -> bool {
        self.blocks()
            .iter()
            .any(|block| block["type"] == "tool_result")
    }

    /// The turn whose row this line writes and who started its loop; `None` when the line writes
    /// no turn row. Claude Code stamps `turnOrigin` on the main-chain `user` line that opens a
    /// query, so that line writes it. A loop that runs no query has no stamped line, so its first
    /// line that isn't a tool result, a compact summary or an `isMeta` line writes it with no
    /// starter unless its origin names a task notification. A stamped line can follow a local
    /// command in the same loop, and the first row stored wins.
    fn turn_start(&self) -> Option<(&NativeId, Option<TurnStarter>)> {
        let prompt = self.prompt_id.as_ref()?;
        let is_unstamped_bookkeeping = self.turn_origin.is_none()
            && (self.is_meta == Some(true) || self.is_compact_summary == Some(true));
        if self.ids().chain().agent.is_some() || self.has_tool_result() || is_unstamped_bookkeeping
        {
            return None;
        }
        let starter = match self.turn_origin {
            Some(origin) => origin.starter(),
            None => matches!(
                self.origin.as_ref().and_then(|origin| origin.kind),
                Some(OriginKind::TaskNotification)
            )
            .then_some(TurnStarter::Harness),
        };
        Some((prompt, starter))
    }

    /// Whether this `user` line is the marker Claude Code writes when a person interrupts the
    /// loop.
    fn is_interrupt(&self) -> bool {
        bare_text(&self.text()).starts_with(INTERRUPT_MARKER)
    }

    /// Whether this `user` line is a person's turn, as Claude Code 2.1.312 decides.
    fn is_person_turn(&self) -> bool {
        // A tool result, or a marker Claude Code writes for an interrupt or a declined call, opens
        // the content.
        let first_block = self.blocks().first();
        let first_type = first_block.and_then(|block| block.get("type")?.as_str());
        let first_text = first_block.and_then(|block| block.get("text")?.as_str());
        let opens_with_marker = match first_type {
            Some("tool_result") => true,
            Some("text") => first_text.is_some_and(|text| SYNTHETIC_FIRST_TEXTS.contains(&text)),
            _ => false,
        };
        if opens_with_marker {
            return false;
        }

        // A line the harness marks as its own, or whose text it tagged.
        let is_marked = [
            self.is_meta,
            self.is_compact_summary,
            self.is_visible_in_transcript_only,
        ]
        .contains(&Some(true));
        let text = self.text();
        let text = bare_text(&text);
        if is_marked
            || OUTPUT_TAGS.iter().any(|tag| text.contains(tag))
            || is_teammate_message(text)
        {
            return false;
        }

        // A line from anyone but a person, or a stacked command's expansion.
        self.origin.as_ref().is_none_or(Origin::is_human) && self.stacked_expansion != Some(true)
    }

    /// How this assistant line's loop ended, when its `stop_reason` is final: with an error when
    /// it reports an API error.
    fn answer_end_status(&self) -> Option<StepStatus> {
        let Ok(stop_reason) = self
            .message
            .as_ref()?
            .stop_reason
            .as_deref()?
            .parse::<StopReason>();
        stop_reason.is_final().then(|| {
            if self.is_api_error_message == Some(true) {
                StepStatus::Error
            } else {
                StepStatus::Ok
            }
        })
    }
}

/// The catch-all class of an API error line (Claude Code 2.1.312).
const UNKNOWN_CLASS: &str = "unknown";

/// The marker Claude Code writes as a `user` line when a person interrupts a loop.
const INTERRUPT_MARKER: &str = "[Request interrupted";

/// The texts Claude Code 2.1.312 writes as a `user` line's first block for an interrupt, a declined
/// call or a skipped answer.
const SYNTHETIC_FIRST_TEXTS: [&str; 5] = [
    "[Request interrupted by user]",
    "[Request interrupted by user for tool use]",
    "The user doesn't want to take this action right now. STOP what you are doing and wait for \
     the user to tell you how to proceed.",
    "The user doesn't want to proceed with this tool use. The tool use was rejected (eg. if it \
     was a file edit, the new_string was NOT written to the file). STOP what you are doing and \
     wait for the user to tell you how to proceed.",
    "No response requested.",
];

/// The tags that mark output Claude Code 2.1.312 wrote into a `user` line's text.
const OUTPUT_TAGS: [&str; 6] = [
    "<local-command-stdout>",
    "<local-command-stderr>",
    "<bash-stdout>",
    "<bash-stderr>",
    "<task-notification>",
    "<tick>",
];

/// The tag a teammate's message opens with (Claude Code 2.1.312).
const TEAMMATE_MESSAGE: &str = "<teammate-message ";
/// The line another session's message opens with, before its teammate tag (Claude Code 2.1.312).
const PEER_MESSAGE: &str = "Another Claude session sent a message";

/// Whether `text` is a message from a teammate or another session, which Claude Code 2.1.312 and
/// 2.1.325 write into the conversation.
fn is_teammate_message(text: &str) -> bool {
    text.starts_with(TEAMMATE_MESSAGE)
        || text
            .strip_prefix(PEER_MESSAGE)
            .and_then(|rest| rest.split_once('\n'))
            .is_some_and(|(_, next_lines)| next_lines.starts_with(TEAMMATE_MESSAGE))
}

/// `text` without a byte-order mark or surrounding whitespace: the form a marker opens.
fn bare_text(text: &str) -> &str {
    text.trim_start_matches('\u{feff}').trim()
}

/// The turn of a line whose own `promptId` is `own`, else of its file's latest prompt.
fn line_turn(own: Option<&NativeId>, record: RowContext<'_>) -> Option<TurnId> {
    line_prompt(own, &record.raw().resource)
        .as_deref()
        .map(turn_id)
}

/// The blocks stored of a message's content blocks `blocks`: a `thinking` block without its
/// signature, an opaque token only Claude's API reads, and a `tool_result` block of a call in
/// `stored_results` that call's [`StoredResult`], which names the result row holding its content,
/// in place of the content, so tool output is stored once.
fn stored_blocks(mut blocks: Value, stored_results: &BTreeMap<NativeId, StoredResult>) -> Value {
    for block in blocks.as_array_mut().into_iter().flatten() {
        let Some(block) = block.as_object_mut() else {
            continue;
        };
        match block.get("type").and_then(Value::as_str) {
            Some("thinking") => {
                block.remove("signature");
            }
            Some("tool_result") => {
                let Some(result) = block
                    .get("tool_use_id")
                    .and_then(Value::as_str)
                    .and_then(|id| id.parse::<NativeId>().ok())
                    .and_then(|call| stored_results.get(&call))
                else {
                    continue;
                };
                block.remove("content");
                block.insert(
                    STORED_RESULT.to_owned(),
                    serde_json::to_value(result).expect("a stored result is a JSON object"),
                );
            }
            _ => {}
        }
    }
    blocks
}

/// One `user` or `assistant` line being mapped.
struct Line<'r> {
    record: RowContext<'r>,
    source_offset: Option<u64>,
    /// Per tool call whose result the tools reader writes from the line, the [`StoredResult`]
    /// naming that row, which the line's stored blocks hold in place of the result.
    stored_results: BTreeMap<NativeId, StoredResult>,
}

impl Line<'_> {
    /// The line, user line `entry`, with the results the tools reader writes from it, which it
    /// writes from an original only (`EntryShape::Original`): a fork's copy returned before the
    /// line is read as a user line, and a zero-usage copy or fork directive writes none.
    fn with_stored_results(self, entry: &Entry) -> Self {
        let stored_results = if entry.is_zero_usage_copy() || entry.is_fork_directive() {
            BTreeMap::new()
        } else {
            stored_results(self.record.raw())
        };
        Self {
            stored_results,
            ..self
        }
    }

    /// The line's turn; Claude Code writes `promptId` on `user` lines only.
    fn turn(&self, entry: &Entry) -> Option<TurnId> {
        line_turn(entry.prompt_id.as_ref(), self.record)
    }

    /// The session row every conversation line repeats, the first one stored winning.
    fn session(&self, entry: &Entry) -> CoreRow {
        let Chain { session, agent } = entry.ids().chain();
        let forked_from = entry.fork_parent().filter(|parent| *parent != session);
        let (parent, root, relation) = match (agent, forked_from) {
            (Some(_), _) => (
                Some(session_id(&entry.session_id)),
                Some(session_id(&entry.session_id)),
                Some(Relation::Subagent),
            ),
            (None, Some(parent)) => (Some(session_id(parent)), None, Some(Relation::Fork)),
            (None, None) => (None, None, None),
        };
        let run_id = workflow_run_id(self.record.raw());
        CoreRow::Session(Box::new(SessionRow {
            header: self.record.header(
                session_id(session).into(),
                entry.timestamp,
                workflow_run_attributes(run_id.as_ref()),
            ),
            native_id: session.clone(),
            harness: super::KIND.clone(),
            entrypoint: entry.entrypoint.clone(),
            cwd: entry.cwd.clone(),
            git_branch: entry
                .git_branch
                .as_ref()
                .map(|branch| branch.as_str().into()),
            codex_git_commit: None,
            git_repository_url: None,
            parent_session_id: parent,
            root_session_id: root,
            relation,
            spawned_by: None,
            agent_type: None,
        }))
    }

    /// A forked session's copy of a line, which writes the fork's session alone (`FORK_COPY`), and
    /// nothing when it doesn't name the original: the first session row stored wins, and one
    /// without a parent would hide the parent a later copy names.
    fn fork_copy(&self, entry: &Entry) -> MapOutcome {
        if entry.fork_parent().is_none() {
            return MapOutcome::Skipped(FORK_COPY);
        }
        MapOutcome::Mapped(MappedRows::from(self.session(entry)).copy_of(FORK_COPY))
    }

    /// The event of the line's branch ([`GIT_BRANCH_EVENT_KIND`]), one per (session, branch);
    /// `None` when the line names no branch.
    fn branch_event(&self, entry: &Entry) -> Option<CoreRow> {
        let branch = entry.git_branch.as_ref()?;
        let session = entry.ids().chain().session;
        let event_id = EventId::derive_in(
            CoreTable::SessionEvent,
            owner(),
            &[
                session,
                &GIT_BRANCH_EVENT_KIND.parse().expect("a valid native id"),
                branch,
            ],
        );
        Some(CoreRow::SessionEvent(Box::new(SessionEventRow {
            header: self
                .record
                .header(event_id, entry.timestamp, BTreeMap::new()),
            session_id: session_id(session),
            turn_id: None,
            kind: GIT_BRANCH_EVENT_KIND
                .parse()
                .expect("a valid session event kind"),
            title: Some(branch.as_str().into()),
        })))
    }

    /// The line's message row in `role`, written by `writer` and naming the model's call when
    /// `writer` names one, and its content, which names the result rows of the calls the line
    /// stores in place of their results.
    fn message(&self, entry: &Entry, role: MessageRole, writer: Writer) -> [CoreRow; 2] {
        let native_id = entry.uuid.clone();
        let event_id = message_id(&native_id);
        let cut_cause = entry
            .stream_cut_cause
            .as_ref()
            .map(|cause| (STREAM_CUT_CAUSE.to_owned(), cause.clone()));
        let attachment_type = entry.attachment.as_ref().map(|attachment| {
            (
                scry_schema::CLAUDE_CODE_ATTACHMENT_TYPE.to_owned(),
                attachment.kind.clone(),
            )
        });
        let mut attributes: BTreeMap<_, _> = cut_cause.into_iter().chain(attachment_type).collect();
        if matches!(writer, Writer::ForkLaunch)
            && let Some(usage) = entry.written_call().and_then(WrittenCall::fork_usage)
        {
            attributes.insert("claude-code.fork_usage".to_owned(), usage);
        }
        let message = MessageRow {
            header: self.record.header(event_id, entry.timestamp, attributes),
            session_id: session_id(entry.ids().chain().session),
            turn_id: self.turn(entry),
            native_id,
            parent_event_id: entry.parent_uuid.event_id(),
            role,
            is_injected: Some(matches!(writer, Writer::Harness | Writer::ForkLaunch)),
            claude_code_is_sidechain: entry.is_sidechain,
            claude_code_is_api_error: entry.is_api_error_message,
            claude_code_agent_id: entry.ids().chain().agent.cloned(),
            source_offset: self.source_offset,
            llm_call_id: match writer {
                Writer::Model { call } => call,
                Writer::Person | Writer::Harness | Writer::ForkLaunch => None,
            },
            withheld: None,
        };
        let content = entry.message.as_ref().and_then(|m| m.content.as_ref());
        let blocks = match content {
            Some(Value::String(text)) => serde_json::json!([{ "type": "text", "text": text }]),
            Some(blocks @ Value::Array(_)) => blocks.clone(),
            _ => Value::Array(Vec::new()),
        };
        let content = ContentMessageRow {
            header: self
                .record
                .header(event_id, entry.timestamp, BTreeMap::new()),
            session_id: message.session_id,
            blocks: stored_blocks(blocks, &self.stored_results)
                .to_string()
                .into(),
            text: entry.text().into(),
            secrets: Box::default(),
        };
        [
            CoreRow::Message(Box::new(message)),
            CoreRow::ContentMessages(Box::new(content)),
        ]
    }

    fn user(&self, entry: &Entry, writer: Writer) -> Vec<CoreRow> {
        let mut rows = vec![self.session(entry)];
        rows.extend(self.branch_event(entry));
        rows.extend(self.message(entry, MessageRole::User, writer));
        if let Some((prompt, starter)) = entry.turn_start() {
            rows.push(CoreRow::Turn(Box::new(TurnRow {
                header: self.record.header(
                    turn_id(prompt).into(),
                    entry.timestamp,
                    BTreeMap::new(),
                ),
                step: open_step(
                    session_id(entry.ids().chain().session),
                    None,
                    entry.timestamp,
                ),
                native_id: prompt.clone(),
                started_by: starter,
                codex_model_context_window: None,
            })));
        }
        if entry.is_interrupt() || entry.prompt_stop_ends_turn == Some(true) {
            rows.extend(self.turn_end(entry, StepStatus::Cancelled));
        }
        rows
    }

    /// The user message of `queued_command` line `body`, read as `entry`, in the running turn;
    /// a handback a compaction carried over is skipped as a copy.
    fn queued_command(&self, entry: Entry, body: &str) -> MapOutcome {
        let Ok(QueuedCommandLine { attachment: queued }) = serde_json::from_str(body) else {
            return MapOutcome::Malformed;
        };
        if queued.carried_by_compaction {
            return MapOutcome::Skipped(CARRIED_HANDBACK);
        }
        let writer = Writer::of_turn(queued.is_person_turn());
        // The line names no `promptId`, so it starts no turn.
        let entry = Entry {
            message: Some(Message {
                id: None,
                model: None,
                content: Some(queued.prompt),
                stop_reason: None,
                usage: None,
            }),
            ..entry
        };
        MapOutcome::Mapped(MappedRows::new(self.user(&entry, writer)).expect("a session row"))
    }

    /// The message an attachment line of `kind` holds, the text Claude Code sent the model for
    /// it, in the role it sent the text as.
    fn rendered_attachment(&self, kind: &RecordKind, body: &str) -> MapOutcome {
        let (
            Ok(entry),
            Ok(RenderedLine {
                rendered,
                rendered_role,
                attachment,
            }),
        ) = (
            serde_json::from_str::<Entry>(body),
            serde_json::from_str::<RenderedLine>(body),
        )
        else {
            return MapOutcome::Malformed;
        };
        let Some(rendered) = rendered else {
            return MapOutcome::Skipped(NOT_RENDERED);
        };
        // Claude Code never stores an empty rendering.
        if rendered.is_empty() {
            return MapOutcome::Malformed;
        }
        if is_fork_copy(self.record.raw(), entry.forked_from.as_ref()) {
            // A copy of a kind another module counts, a hook run's attachment, is that module's to
            // count, and its rule writes nothing from a copy.
            let is_counted_here = matches!(
                TRANSCRIPT_KINDS.declaration(kind),
                Some(KindDeclaration::Read { accounted_by, .. })
                    if accounted_by.as_str() == CONVERSATION_TRANSCRIPT
            );
            return if is_counted_here {
                self.fork_copy(&entry)
            } else {
                MapOutcome::Skipped(FORK_COPY)
            };
        }
        let Some(role) = rendered_role else {
            return MapOutcome::Malformed;
        };
        let blocks = rendered
            .into_iter()
            .flat_map(|Rendered { content }| match content {
                RenderedContent::Text(text) => vec![text],
                RenderedContent::Blocks(blocks) => blocks
                    .into_iter()
                    .map(|TextBlock::Text { text }| text)
                    .collect(),
            })
            .map(|text| serde_json::json!({ "type": "text", "text": text }))
            .collect();
        let entry = Entry {
            message: Some(Message {
                id: None,
                model: None,
                content: Some(Value::Array(blocks)),
                stop_reason: None,
                usage: None,
            }),
            ..entry
        };
        let mut rows = vec![self.session(&entry)];
        rows.extend(self.message(&entry, role, Writer::Harness));
        // A tool's hook ends the turn with no reply; a `Stop` hook runs after the reply that did.
        if kind.as_str() == RenderedAttachment::HookStoppedContinuation.as_str()
            && attachment
                .hook_event
                .is_some_and(|event| event.as_str().contains("Tool"))
        {
            rows.extend(self.turn_end(&entry, StepStatus::Cancelled));
        }
        MapOutcome::Mapped(MappedRows::new(rows).expect("a session and a message row"))
    }

    /// The end with `status` this line reports for its loop, under the line's own id: a loop can
    /// report several, and the latest is the turn's end. A subagent's line reports none.
    fn turn_end(&self, entry: &Entry, status: StepStatus) -> Option<CoreRow> {
        if entry.ids().chain().agent.is_some() {
            return None;
        }
        let event_id = EventId::derive_in(CoreTable::TurnEnd, owner(), &[&entry.uuid]);
        Some(CoreRow::TurnEnd(Box::new(TurnEndRow {
            header: self
                .record
                .header(event_id, entry.timestamp, BTreeMap::new()),
            session_id: session_id(entry.ids().chain().session),
            turn_id: Some(self.turn(entry)?),
            end_time: entry.timestamp,
            status,
            claude_code_fast_mode_state: None,
            codex_ttft_ms: None,
        })))
    }

    fn assistant(&self, entry: &mut Entry) -> MapOutcome {
        if let Some(key) = self
            .record
            .raw()
            .resource
            .get(crate::capture::REPLY_KEY.as_str())
            && entry.request_id.as_ref().map(NativeId::as_str) != Some(key)
            && let Ok(id) = key.parse()
        {
            entry.request_id = Some(id);
        }
        if let Some(requester) = entry.copied_request() {
            // The fork can outlive the original. Its copy has the same call id and
            // counts, but the file offset and current prompt belong to the fork.
            let Some(call) = entry.written_call() else {
                return MapOutcome::Skipped(FORK_COPY);
            };
            let rows = self.call(entry, call, requester);
            return MapOutcome::Mapped(MappedRows::new(rows).expect("a call").copy_of(FORK_COPY));
        }
        let mut rows = vec![self.session(entry)];
        rows.extend(self.branch_event(entry));
        let call = entry.written_call();
        let writer = if entry.message.as_ref().is_some_and(Message::is_synthetic) {
            Writer::Harness
        } else {
            Writer::Model {
                call: call.map(WrittenCall::id),
            }
        };
        rows.extend(self.message(entry, MessageRole::Assistant, writer));
        // An API error, which made no call of its own: a request that failed for good, or a
        // cut stream whose response was kept as the call before it (then with `streamCutCause`).
        if entry.is_api_error_message == Some(true) {
            rows.extend(self.error(entry));
        }
        if let Some(call) = call {
            rows.extend(self.call(entry, call, entry.ids().chain().session));
        }
        if let Some(reason) = entry.uncounted_reason() {
            rows.push(self.record.uncounted(
                Some(session_id(entry.ids().chain().session)),
                ReadKind::Assistant.as_str().parse().ok(),
                entry.reply_key().map(call_id),
                reason,
            ));
        }
        rows.extend(
            entry
                .answer_end_status()
                .and_then(|status| self.turn_end(entry, status)),
        );
        MapOutcome::Mapped(MappedRows::new(rows).expect("a session row"))
    }

    /// The API error an `isApiErrorMessage` line reports, a request that failed for good or a
    /// cut stream whose response was kept as the call, and its message template when its class
    /// is missing or the catch-all `unknown`.
    fn error(&self, entry: &Entry) -> Vec<CoreRow> {
        let event_id = EventId::derive_in(CoreTable::Error, owner(), &[&entry.uuid]);
        let error = ErrorRow {
            header: self
                .record
                .header(event_id, entry.timestamp, BTreeMap::new()),
            session_id: session_id(entry.ids().chain().session),
            turn_id: self.turn(entry),
            llm_call_id: None,
            class: entry.error.clone(),
            http_status: entry.api_error_status,
            api_error_code: entry.api_error_code.clone(),
            error_fingerprint: None,
            provider: None,
            is_retryable: entry.api_error_is_transient,
            requested_speed: None,
            is_cost_unknown: false,
            claude_code_agent_id: entry.ids().chain().agent.cloned(),
            source_offset: self.source_offset,
        };
        FallibleRow::Error(error).rows(&KIND, || {
            entry
                .error
                .as_ref()
                .is_none_or(|class| class.as_str() == UNKNOWN_CLASS)
                .then(|| match &entry.error_details {
                    Some(details) => message_template(details),
                    None => message_template(&entry.text()),
                })
                .flatten()
        })
    }

    /// The try an `api_error` line reports, which Claude Code retries: an error row with no
    /// fingerprint, so no failure group counts it, and its message's template; `None` for a line
    /// that names no failure.
    fn failed_try(&self, entry: &Entry, system: SystemLine) -> Option<Vec<CoreRow>> {
        let SystemLine {
            error,
            retry_attempt,
            max_retries,
            retry_in_ms,
            retry_source,
            ..
        } = system;
        let error = error?;
        let attributes = [
            (
                RETRY_ATTEMPT,
                retry_attempt.map(|attempt| attempt.to_string()),
            ),
            (MAX_RETRIES, max_retries.map(|limit| limit.to_string())),
            (RETRY_IN_MS, retry_in_ms.map(|wait| wait.to_string())),
            (RETRY_SOURCE, retry_source),
        ]
        .into_iter()
        .filter_map(|(key, value)| Some((key.to_owned(), value?)))
        .collect();
        // While a retry waits, Claude Code repeats the notice under new uuids for the same try,
        // whose request id they share; a try that got no response has none. The second part keeps
        // the key apart from OTel `api_error`'s, which can be the request id alone.
        let key = error.request_id.as_ref().unwrap_or(&entry.uuid);
        let retry: NativeId = "retry".parse().expect("a valid native id");
        let event_id = EventId::derive_in(CoreTable::Error, owner(), &[key, &retry]);
        let row = ErrorRow {
            header: self.record.header(event_id, entry.timestamp, attributes),
            session_id: session_id(entry.ids().chain().session),
            turn_id: self.turn(entry),
            llm_call_id: None,
            class: None,
            http_status: error.status,
            api_error_code: None,
            error_fingerprint: None,
            provider: None,
            is_retryable: Some(true),
            requested_speed: None,
            is_cost_unknown: false,
            claude_code_agent_id: entry.ids().chain().agent.cloned(),
            source_offset: self.source_offset,
        };
        Some(FallibleRow::InterimError(row).rows(&KIND, || {
            error.message.and_then(|message| message_template(&message))
        }))
    }

    /// The call row, and from a stop line its end fact and iterations.
    fn call(&self, entry: &Entry, call: WrittenCall<'_>, requester: &NativeId) -> Vec<CoreRow> {
        let id = call.id();
        let WrittenCall {
            message,
            request_id,
            usage,
        } = call;
        let session = session_id(requester);
        let is_own = requester == entry.ids().chain().session;
        let turn = is_own.then(|| self.turn(entry)).flatten();
        // Only a stop line's output counts are final.
        let has_stopped = message.stop_reason.is_some();
        // A cut reply's stop line has empty `iterations` ([`EMPTY_ITERATIONS`]) and still holds the
        // placeholder thinking count, 0.
        let is_cut = usage.iterations.as_ref().is_some_and(Vec::is_empty);
        let output_reasoning = usage
            .output_tokens_details
            .as_ref()
            .and_then(|details| details.thinking_tokens)
            .filter(|_| has_stopped && !is_cut);
        let mut rows = vec![CoreRow::LlmCall(Box::new(LlmCallRow {
            header: self
                .record
                .header(id.into(), entry.timestamp, BTreeMap::new()),
            step: StepHeader {
                root_session_id: entry.ids().root(),
                ..open_step(session, turn, entry.timestamp)
            },
            request_id: request_id.clone(),
            claude_code_api_request_id: entry
                .request_ref
                .as_ref()
                .or_else(|| entry.request_hook_changed.as_ref()?.record.as_ref())
                .map(attempt_id),
            claude_code_agent_id: entry.ids().chain().agent.cloned(),
            claude_code_agent_name: entry
                .attribution_agent
                .as_deref()
                .and_then(|agent| agent.parse().ok()),
            source_offset: self.source_offset.filter(|_| is_own),
            requested_model: entry.requested_model.clone(),
            served_model: message.model.clone(),
            reasoning_effort: entry.effort.clone(),
            output_reasoning,
            tokens: usage.counts.buckets(has_stopped),
            service_tier: usage.service_tier.clone(),
            claude_code_inference_geo: usage.inference_geo.clone(),
            speed: usage.speed,
            requested_speed: None,
        }))];
        let Some(stop_reason) = &message.stop_reason else {
            return rows;
        };

        let attributes = is_cut
            .then(|| (EMPTY_ITERATIONS.to_owned(), "true".to_owned()))
            .into_iter()
            .collect();
        rows.push(CoreRow::ClaudeCodeLlmCallEnd(Box::new(
            ClaudeCodeLlmCallEndRow {
                header: self.record.header(id.into(), entry.timestamp, attributes),
                session_id: session,
                turn_id: turn,
                stop_reason: stop_reason.as_str().into(),
                output: usage.counts.output_tokens,
                output_reasoning,
            },
        )));
        // Only a stop line's iterations are final; earlier lines hold the placeholder.
        for (index, (iteration, tokens)) in (0_u32..).zip(usage.iterations()) {
            let index_id: NativeId = index.to_string().parse().expect("a number is a native id");
            let event_id = EventId::derive_in(
                CoreTable::ClaudeCodeLlmCallIteration,
                owner(),
                &[request_id, &index_id],
            );
            rows.push(CoreRow::ClaudeCodeLlmCallIteration(Box::new(
                ClaudeCodeLlmCallIterationRow {
                    header: self
                        .record
                        .header(event_id, entry.timestamp, BTreeMap::new()),
                    session_id: session,
                    turn_id: turn,
                    parent_event_id: id,
                    iteration: index,
                    model: iteration.effective_model(message).cloned(),
                    tokens,
                },
            )));
        }
        rows
    }
}

/// An `api-request` line: one HTTP attempt, written as it goes out, with the request replay record
/// of what it sent.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiRequestLine {
    id: NativeId,
    session_id: NativeId,
    #[serde(default, deserialize_with = "lenient")]
    agent_id: Option<NativeId>,
    #[serde(default)]
    is_sidechain: Option<bool>,
    timestamp: DateTime<Utc>,
    #[serde(default, deserialize_with = "lenient")]
    request_digest: Option<NativeId>,
    #[serde(default, deserialize_with = "lenient")]
    query_source: Option<String>,
    // The request's own fields are kept as recorded, so its body rebuilds exactly.
    #[serde(default)]
    params: Option<Box<RawValue>>,
    #[serde(default)]
    cache_control: Option<Box<RawValue>>,
    #[serde(default)]
    base: Option<NativeId>,
    keep: u32,
    tail: Box<[Sha256Hash]>,
    #[serde(default)]
    shape_hash: Option<Sha256Hash>,
    #[serde(default)]
    withheld: Box<[Box<str>]>,
}

impl ApiRequestLine {
    /// Maps `log`, an `api-request` line, to its attempt's rows; malformed when it breaks the line's
    /// schema.
    fn map(record: RowContext<'_>, log: &RawLog) -> MapOutcome {
        let (Ok(request), Some(offset)) = (
            serde_json::from_str::<Self>(&log.body),
            record.raw().file_offset(),
        ) else {
            return MapOutcome::Malformed;
        };
        request
            .attempt(record, offset)
            .map_or(MapOutcome::Malformed, MapOutcome::Mapped)
    }

    /// The attempt's row, and its settings' row when the line holds `params` or `cacheControl`;
    /// `None` when `params` breaks its schema, or `base` and `keep` disagree.
    fn attempt(self, record: RowContext<'_>, source_offset: u64) -> Option<MappedRows> {
        let agent = line_agent(self.agent_id.as_ref(), self.is_sidechain);
        let speed = self
            .params
            .as_deref()
            .map(|params| serde_json::from_str::<RequestedParams>(params.get()))
            .transpose()
            .ok()?
            .and_then(|params| params.speed);
        // A line without `params.speed` asked for the standard speed.
        let requested_speed = match speed {
            None => Some(Speed::Standard),
            Some(speed) => speed.as_str().and_then(|speed| speed.parse().ok()),
        };
        // Claude Code writes `base` exactly when `keep` is above 0.
        let base = RequestBase::from_columns(self.base.as_ref().map(attempt_id), self.keep).ok()?;
        let event_id = attempt_id(&self.id);
        let session_id = session_id(agent.unwrap_or(&self.session_id));
        let header = || record.header(event_id.into(), self.timestamp, BTreeMap::new());
        let settings = (self.params.is_some() || self.cache_control.is_some()).then(|| {
            CoreRow::ContentClaudeCodeRequests(Box::new(ContentClaudeCodeRequestRow {
                header: header(),
                session_id,
                params: self.params.map_or_else(Box::default, Box::from),
                cache_control: self.cache_control.map_or_else(Box::default, Box::from),
                secrets: Box::default(),
            }))
        });
        let attempt = CoreRow::ClaudeCodeApiRequest(Box::new(ClaudeCodeApiRequestRow {
            header: header(),
            session_id,
            agent_id: agent.cloned(),
            source_offset,
            request_digest: self.request_digest,
            requested_speed,
            query_source: self.query_source.map(Into::into),
            base,
            tail: self.tail,
            shape_hash: self.shape_hash,
            withheld: self.withheld,
        }));
        MappedRows::new(std::iter::once(attempt).chain(settings).collect())
    }
}

/// The `params` of an `api-request` line that a column reads. Read on its own, every other
/// field is skipped unparsed, so a lone surrogate in one, which JavaScript writes and a `String`
/// refuses, leaves the line well-formed.
#[derive(Deserialize)]
struct RequestedParams {
    #[serde(default)]
    speed: Option<Value>,
}

/// An `api-request-blob` line: a message Claude Code stored by its hash, written once per file
/// and hash until a compaction clears its index, and again after it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BlobLine {
    session_id: NativeId,
    #[serde(default, deserialize_with = "lenient")]
    agent_id: Option<NativeId>,
    #[serde(default)]
    is_sidechain: Option<bool>,
    hash: Sha256Hash,
    message: Box<RawValue>,
}

/// An `api-request-shape` line: a request's system prompt and tools by their hash, written as a
/// blob line is.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShapeLine {
    session_id: NativeId,
    #[serde(default, deserialize_with = "lenient")]
    agent_id: Option<NativeId>,
    #[serde(default)]
    is_sidechain: Option<bool>,
    timestamp: DateTime<Utc>,
    shape_hash: Sha256Hash,
    shape: Box<RawValue>,
}

impl BlobLine {
    /// Maps `log`, a blob line, to its part's content and facts rows at the time it was received,
    /// since the line has none of its own; malformed when it breaks the line's schema.
    fn map(record: RowContext<'_>, log: &RawLog) -> MapOutcome {
        serde_json::from_str::<Self>(&log.body).map_or(MapOutcome::Malformed, |line| {
            let session =
                line_agent(line.agent_id.as_ref(), line.is_sidechain).unwrap_or(&line.session_id);
            let part = RequestPart {
                kind: ClaudeCodeRequestPartKind::Blob,
                hash: line.hash,
                body: line.message,
                ts: log.timestamp,
            };
            MapOutcome::Mapped(part.rows(record, session))
        })
    }
}

impl ShapeLine {
    /// Maps `log`, a shape line, to its part's content and facts rows; malformed when it breaks
    /// the line's schema.
    fn map(record: RowContext<'_>, log: &RawLog) -> MapOutcome {
        serde_json::from_str::<Self>(&log.body).map_or(MapOutcome::Malformed, |line| {
            let session =
                line_agent(line.agent_id.as_ref(), line.is_sidechain).unwrap_or(&line.session_id);
            let part = RequestPart {
                kind: ClaudeCodeRequestPartKind::Shape,
                hash: line.shape_hash,
                body: line.shape,
                ts: line.timestamp,
            };
            MapOutcome::Mapped(part.rows(record, session))
        })
    }
}

/// A blob or shape line's part, read from either.
struct RequestPart {
    kind: ClaudeCodeRequestPartKind,
    hash: Sha256Hash,
    body: Box<RawValue>,
    ts: DateTime<Utc>,
}

impl RequestPart {
    /// The part's content row and the row of its meta facts, in the session whose own id is
    /// `session`, whose file holds the line.
    fn rows(self, record: RowContext<'_>, session: &NativeId) -> MappedRows {
        let Self {
            kind,
            hash,
            body,
            ts,
        } = self;
        // A part is one per file and hash, its copies after a compaction included, and a
        // subagent's file is its own session's.
        let event_id = ClaudeCodeRequestPartRow::derive_id(session, kind, hash);
        let part = ClaudeCodeRequestPartRow {
            header: record.header(event_id, ts, BTreeMap::new()),
            session_id: session_id(session),
            kind,
            hash,
        };
        MappedRows::new(part.rows(body.into()).into()).expect("a part writes two rows")
    }
}

/// The fields of a `system` line that no `Entry` reads; only `compact_boundary`, the two model
/// fallbacks, `informational` and `api_error` hold an entity.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SystemLine {
    /// An `informational` line's notice.
    #[serde(default, deserialize_with = "lenient")]
    content: Option<String>,
    #[serde(default)]
    compact_metadata: Option<CompactMetadata>,
    #[serde(default, deserialize_with = "lenient")]
    original_model: Option<ModelId>,
    #[serde(default, deserialize_with = "lenient")]
    fallback_model: Option<ModelId>,
    #[serde(default, deserialize_with = "lenient")]
    scope: Option<RefusalScope>,
    /// An `api_error` line's failure, as Claude Code classified it.
    #[serde(default)]
    error: Option<RetriedError>,
    #[serde(default)]
    retry_attempt: Option<u64>,
    #[serde(default)]
    max_retries: Option<u64>,
    #[serde(default)]
    retry_in_ms: Option<u64>,
    /// What an `api_error` line retries: `request_retry` or `connection_retry`.
    #[serde(default, rename = "source", deserialize_with = "lenient")]
    retry_source: Option<String>,
}

/// The failure an `api_error` line retries: the HTTP status and the request's id, both absent
/// when no response came, and the error's message.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RetriedError {
    #[serde(default)]
    status: Option<u16>,
    #[serde(default, deserialize_with = "lenient")]
    request_id: Option<NativeId>,
    #[serde(default, deserialize_with = "lenient")]
    message: Option<String>,
}

/// A refusal fallback's reach: `session`, or `local` for one response; an unknown one is `Other`.
#[derive(Clone, Copy)]
enum RefusalScope {
    Local,
    Session,
    Other,
}

impl FromStr for RefusalScope {
    type Err = Infallible;

    fn from_str(scope: &str) -> Result<Self, Self::Err> {
        Ok(match scope {
            "local" => Self::Local,
            "session" => Self::Session,
            _ => Self::Other,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CompactMetadata {
    #[serde(default, deserialize_with = "lenient")]
    trigger: Option<CompactionTrigger>,
    #[serde(default)]
    pre_tokens: Option<u64>,
    #[serde(default)]
    post_tokens: Option<u64>,
    #[serde(default)]
    duration_ms: Option<u64>,
}

impl SystemLine {
    /// The compaction a `compact_boundary` line, read as `entry`, records, written once the
    /// compaction ended.
    fn compaction(&self, entry: &Entry, record: RowContext<'_>) -> CoreRow {
        let metadata = self.compact_metadata.as_ref();
        let duration_ms = metadata.and_then(|metadata| metadata.duration_ms);
        let event_id = EventId::derive_in(CoreTable::Compaction, owner(), &[&entry.uuid]);
        CoreRow::Compaction(Box::new(CompactionRow {
            header: record.header(event_id, entry.timestamp, BTreeMap::new()),
            step: StepHeader {
                root_session_id: entry.ids().root(),
                ..ended_step(
                    session_id(entry.ids().chain().session),
                    line_turn(entry.prompt_id.as_ref(), record),
                    entry.timestamp,
                    duration_ms,
                )
            },
            trigger: metadata.and_then(|metadata| metadata.trigger),
            llm_call_id: None,
            tokens_before: metadata.and_then(|metadata| metadata.pre_tokens),
            tokens_after: metadata.and_then(|metadata| metadata.post_tokens),
            tokens_after_estimated: None,
        }))
    }

    /// The system message an `informational` line, read as `entry`, shows, a notice such as a
    /// missing shell, keyed on the line's own id like every message.
    fn notice(
        &self,
        entry: &Entry,
        record: RowContext<'_>,
        source_offset: Option<u64>,
    ) -> Vec<CoreRow> {
        let event_id = message_id(&entry.uuid);
        let text = self.content.clone().unwrap_or_default();
        let message = MessageRow {
            header: record.header(event_id, entry.timestamp, BTreeMap::new()),
            session_id: session_id(entry.ids().chain().session),
            turn_id: line_turn(entry.prompt_id.as_ref(), record),
            native_id: entry.uuid.clone(),
            parent_event_id: entry.parent_uuid.event_id(),
            role: MessageRole::System,
            is_injected: Some(true),
            claude_code_is_sidechain: entry.is_sidechain,
            claude_code_is_api_error: None,
            claude_code_agent_id: entry.ids().chain().agent.cloned(),
            source_offset,
            llm_call_id: None,
            withheld: None,
        };
        let content = ContentMessageRow::from_text(
            record.header(event_id, entry.timestamp, BTreeMap::new()),
            message.session_id,
            &text,
        );
        vec![
            CoreRow::Message(Box::new(message)),
            CoreRow::ContentMessages(Box::new(content)),
        ]
    }

    /// A refusal fallback's scope: its turn when its `scope` is `local`, else the session.
    /// Claude Code 2.1.312 writes `session` when the session moves to the fallback model and
    /// `local` when only the one response does, and the docs make the session the default, so a
    /// line without the field, or with a value scry doesn't know, reaches the session.
    fn refusal_scope(&self) -> ModelFallbackScope {
        match self.scope {
            Some(RefusalScope::Local) => ModelFallbackScope::Turn,
            Some(RefusalScope::Session | RefusalScope::Other) | None => ModelFallbackScope::Session,
        }
    }

    /// The fallback a `model_fallback` or `model_refusal_fallback` line, read as `entry`,
    /// records, covering `scope`; none from a line that names no fallback model, which Claude
    /// Code always writes.
    fn fallback(
        &self,
        entry: &Entry,
        record: RowContext<'_>,
        scope: ModelFallbackScope,
    ) -> Option<CoreRow> {
        let fallback_model = self.fallback_model.clone()?;
        let event_id =
            EventId::derive_in(CoreTable::ClaudeCodeModelFallback, owner(), &[&entry.uuid]);
        Some(CoreRow::ClaudeCodeModelFallback(Box::new(
            ClaudeCodeModelFallbackRow {
                header: record.header(event_id, entry.timestamp, BTreeMap::new()),
                session_id: session_id(entry.ids().chain().session),
                turn_id: line_turn(entry.prompt_id.as_ref(), record),
                scope,
                original_model: self.original_model.clone(),
                fallback_model,
            },
        )))
    }
}
