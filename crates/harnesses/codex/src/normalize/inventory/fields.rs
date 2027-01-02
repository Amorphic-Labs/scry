//! The fields of each Codex record kind a normalizer reads, and what becomes of each, from Codex
//! 0.165.0's source, under `codex-rs/` at `rust-v0.165.0`. Each cite was re-checked at
//! `rust-v0.169.0` and still holds unless it is marked with another version.

use scry_pipeline::Field;

use crate::normalize::conversation::{self, ReadEvent, ReadSpan};
use crate::normalize::tools;

/// The reason a record's kind fields are dropped.
const KIND: &str = "the record's kind, which routes it";
/// The reason a line's number is dropped.
const ORDINAL: &str = "the agent's byte offset orders the lines";
/// The person the sender named, on a record without a call: only a call's OTel facet holds it.
const UNCALLED_PERSON: Field = Field::dropped(
    "resource.scry.person",
    "only a call's OTel facet holds the person",
);

/// The fields of rollout kind `kind`, which the conversation normalizer reads.
pub(super) fn conversation_rollout(kind: conversation::ReadKind) -> Box<[Field]> {
    use conversation::ReadKind;
    match kind {
        ReadKind::SessionMeta => rollout_line(&[SESSION_META], "core_session.ts"),
        ReadKind::TokenUsageRecord => rollout_line(&[TOKEN_USAGE_RECORD], "core_llm_call.end_time"),
        ReadKind::Message => rollout_line(&[MESSAGE, MESSAGE_FIELDS], "core_message.ts"),
        ReadKind::AgentMessage => rollout_line(&[AGENT_MESSAGE, MESSAGE_FIELDS], "core_message.ts"),
        ReadKind::Reasoning => rollout_line(&[REASONING], "core_message.ts"),
        ReadKind::TaskStarted => rollout_line(&[TASK_STARTED], "core_turn.start_time"),
        ReadKind::TaskComplete | ReadKind::TurnAborted => {
            rollout_line(&[TURN_END], "core_turn_end.end_time")
        }
        ReadKind::TokenCount => rollout_line(&[TOKEN_COUNT], "core_quota_sample.ts"),
    }
}

/// The fields of rollout kind `kind`, which the tools normalizer reads.
pub(super) fn tools_rollout(kind: tools::ReadKind) -> Box<[Field]> {
    use tools::ReadKind;
    let item = |own| rollout_line(&[ITEM_COMPLETED, own], ITEM_WRITTEN);
    match kind {
        ReadKind::FunctionCall | ReadKind::CustomToolCall => {
            rollout_line(&[CALL], "core_tool_call.start_time")
        }
        ReadKind::FunctionCallOutput | ReadKind::CustomToolCallOutput => {
            rollout_line(&[OUTPUT], "core_tool_call_end.end_time")
        }
        ReadKind::ThreadRolledBack => rollout_line(&[ROLLBACK], "core_session_event.ts"),
        ReadKind::CommandExecution => item(COMMAND_EXECUTION),
        ReadKind::FileChange => item(FILE_CHANGE),
        ReadKind::McpToolCall => item(MCP_TOOL_CALL),
        ReadKind::DynamicToolCall => item(DYNAMIC_TOOL_CALL),
        ReadKind::CollabAgentToolCall => item(COLLAB_AGENT_TOOL_CALL),
        ReadKind::ImageView => item(IMAGE_VIEW),
        ReadKind::Extension => item(EXTENSION),
        ReadKind::McpToolCallEnd => rollout_line(&[MCP_TOOL_CALL_END], LEGACY_END_WRITTEN),
        ReadKind::PatchApplyEnd => rollout_line(&[PATCH_APPLY_END], LEGACY_END_WRITTEN),
        ReadKind::SubAgentActivity => item(SUB_AGENT_ACTIVITY),
        ReadKind::SubAgentActivityEvent => rollout_line(
            &[SUB_AGENT_ACTIVITY_EVENT],
            "core_codex_tool_call_item.end_time",
        ),
    }
}

/// A rollout line's fields: its envelope, its kind's own `fields`, and the column its write
/// time goes to.
fn rollout_line(fields: &[&[Field]], written: &'static str) -> Box<[Field]> {
    let declared = [LINE, &[Field::column("timestamp", written)]]
        .iter()
        .chain(fields)
        .flat_map(|fields| fields.iter())
        .copied()
        .collect::<Vec<_>>();
    let unread = FILE_CONTEXT
        .iter()
        .filter(|context| declared.iter().all(|field| field.path != context.path));
    declared.iter().chain(unread).copied().collect()
}

/// The file context the agent stamps on every rollout line after the line that set it
/// (`capture/context.rs`), as a kind whose own fields don't name a key leaves it.
const FILE_CONTEXT: &[Field] = &[
    Field::dropped(
        "resource.codex.preceding_time",
        "the last timestamp before a line with no time of its own",
    ),
    Field::dropped(
        "resource.codex.copied_from",
        "the thread whose history this fork copied",
    ),
    Field::dropped(
        "resource.codex.copy_model",
        "the copied turn's model before the fork writes its own",
    ),
    Field::dropped(
        "resource.codex.model_turn",
        "the turn that supplied the model for a response without one",
    ),
    Field::dropped(
        "resource.codex.copy_baseline",
        "the last inherited total that can repeat before the first response",
    ),
    Field::dropped(
        "resource.codex.copy_has_records",
        "whether a copied total has a separate usage record",
    ),
    Field::dropped(
        "resource.codex.fork_time",
        "the timestamp of the copied block, which disambiguates turns after a clock step",
    ),
    Field::dropped(
        "resource.codex.turn_id",
        "the latest `task_started`'s turn, which no row of the line's kind takes its turn from",
    ),
    Field::dropped(
        "resource.codex.model",
        "the latest `turn_context`'s model, which only a line that records a call reads",
    ),
    Field::dropped(
        "resource.codex.effort",
        "the latest `turn_context`'s effort, which only a line that records a call reads",
    ),
    Field::dropped(
        "resource.codex.thread_service_tier",
        "the thread's latest tier, which only a line that records a call reads",
    ),
    Field::dropped(
        "resource.codex.compaction_response_id",
        "a compaction's call, which only the `token_count` after it reads",
    ),
    Field::dropped(
        "resource.codex.pending_compaction_response_id",
        "a compaction's call until the next `token_count` takes it as \
         `codex.compaction_response_id`",
    ),
    Field::dropped(
        "resource.codex.inherited_by",
        "marks a line a thread copied from its parent, which the `copied_history` rule skips",
    ),
    Field::dropped(
        "resource.codex.fork_thread",
        "a fork's own id, which tells a usage record it copied from one of its own",
    ),
    Field::dropped(
        "resource.codex.first_line_thread",
        "the first line's thread, which tells the agent whether the next line is a parent's",
    ),
    Field::dropped(
        "resource.codex.copied_at",
        "when the last copied line was written, which tells the agent where the copy ends",
    ),
    Field::dropped(
        "resource.codex.inherited_tokens",
        "the running total a fork starts from, which tells a `token_count` that repeats its \
         parent's last from one of its own",
    ),
    Field::dropped(
        "resource.codex.has_usage_records",
        "whether `token_usage_record`s write the calls from here on, which only a `token_count` \
         reads",
    ),
    Field::dropped(
        "resource.codex.rolled_back",
        "whether a total is the starting balance after a rollback",
    ),
    Field::dropped(
        "resource.codex.counted_response",
        "a response that its total already counted before its usage record arrived",
    ),
    Field::dropped(
        "resource.codex.counted_total",
        "the running total the next `token_count` is compared with, in a rollout without \
         `token_usage_record`s",
    ),
    Field::dropped(
        "resource.codex.previous_total",
        "the running total before this `token_count`'s, which what it adds is counted from",
    ),
    Field::dropped(
        "resource.codex.unreadable_total",
        "whether this `token_count` is damaged, so the usage record after it writes the call",
    ),
    Field::dropped(
        "resource.codex.in_forwarded_review",
        "whether a `token_count` here is a reviewer's, whose own rollout holds it",
    ),
];

/// What every rollout line carries beside its item and its write time.
const LINE: &[Field] = &[
    Field::dropped("type", KIND),
    Field::dropped("payload.type", KIND),
    Field::dropped("ordinal", ORDINAL),
    // `CodexHarnessMetadata` (history/src/lib.rs:64-137), persisted beside a response item.
    Field::dropped(
        "metadata",
        "the harness's own state for replaying history (retention, budgets, input order, MCP \
         attribution checkpoints, and whether a client or the harness wrote a developer message \
         or setting), never shown to the model; only whether an output is a client's context \
         is read",
    ),
    // Written only when true, beside a client's untrusted context
    // (0.169.0: core/src/state/additional_context.rs:98-103).
    Field::column(
        "metadata.additional_context_tool_output",
        "core_message.is_injected",
    ),
    // Written only when true (core/src/compact.rs:872-885; history/src/lib.rs:119-121).
    Field::gap(
        "metadata.compaction_output",
        "core_message attribute: a compaction's output, not a reply",
    ),
];

/// Where a completed item's write time goes: a command's start when Codex records none.
const ITEM_WRITTEN: &str = "core_tool_call.start_time";

/// Where a Legacy end line's write time goes: the call's completion.
const LEGACY_END_WRITTEN: &str = "core_codex_tool_call_item.end_time";

/// `session_meta` (protocol/src/protocol.rs:3278-3400).
const SESSION_META: &[Field] = &[
    Field::column("payload.id", "core_session.native_id"),
    Field::column("payload.session_id", "core_session.root_session_id"),
    Field::column("payload.forked_from_id", "core_session.parent_session_id"),
    Field::column("payload.parent_thread_id", "core_session.parent_session_id"),
    Field::column("payload.source", "core_session.relation"),
    Field::column("payload.cwd", "core_session.cwd"),
    Field::column("payload.originator", "core_session.entrypoint"),
    Field::column("payload.cli_version", "core_session.harness_version"),
    Field::column("payload.git.branch", "core_session.git_branch"),
    Field::column("payload.git.commit_hash", "core_session.codex_git_commit"),
    Field::column(
        "payload.git.repository_url",
        "core_session.git_repository_url",
    ),
    Field::dropped(
        "payload.timestamp",
        "the line's `timestamp` holds the instant",
    ),
    Field::gap(
        "payload.model_provider",
        "core_session_billing.provider without OTel",
    ),
    Field::gap(
        "payload.creator_user_id",
        "core_session attribute: who created the thread",
    ),
    Field::gap(
        "payload.creator_account_id",
        "core_session attribute: the account that created the thread",
    ),
    // 0.169.0: protocol/src/protocol.rs:3486-3488
    Field::gap(
        "payload.account_scoped",
        "core_session attribute: whether Codex lists the thread only to the account that \
         created it",
    ),
    Field::gap("payload.attached_thread", "core_session attribute"),
    Field::dropped(
        "payload.forked_from_ordinal_exclusive",
        "where a fork's copy ends; the parent's own rollout holds the copied lines",
    ),
    Field::dropped(
        "payload.subagent_history_start_ordinal",
        "marks the history the `copied_history` rule skips",
    ),
    Field::dropped(
        "payload.history_mode",
        "how Codex stores the thread's history",
    ),
    Field::dropped(
        "payload.history_base",
        "how Codex stores the thread's history",
    ),
    Field::gap("payload.runtime_workspace_roots", "core_session attribute"),
    Field::gap("payload.thread_source", "core_session attribute"),
    Field::gap(
        "payload.agent_nickname",
        "core_session attribute of a subagent",
    ),
    Field::column("payload.agent_role", "core_session.agent_type"),
    Field::column("payload.agent_type", "core_session.agent_type"),
    Field::gap("payload.agent_path", "core_session attribute of a subagent"),
    Field::gap(
        "payload.base_instructions",
        "a content table of the thread's instructions",
    ),
    // 0.63.0: protocol/src/protocol.rs:1126, since `base_instructions`
    Field::gap(
        "payload.instructions",
        "a content table of the thread's instructions",
    ),
    Field::dropped(
        "payload.dynamic_tools",
        "tool declarations, as the `additional_tools` lines the `tool_declarations` rule skips",
    ),
    Field::gap(
        "payload.selected_capability_roots",
        "core_session attribute",
    ),
    Field::gap("payload.memory_mode", "core_session attribute"),
    Field::gap("payload.multi_agent_version", "core_session attribute"),
    Field::dropped(
        "payload.context_window",
        "core_turn.codex_model_context_window holds it per turn",
    ),
];

/// `token_usage_record` (protocol/src/protocol.rs:2415-2424).
const TOKEN_USAGE_RECORD: &[Field] = &[
    Field::column("payload.thread_id", "core_llm_call.session_id"),
    Field::column("payload.turn_id", "core_llm_call.turn_id"),
    Field::column("payload.response_id", "core_llm_call.request_id"),
    // 0.180.0: protocol/src/protocol.rs:2686-2688; an older record's model is the turn's.
    Field::column("payload.model", "core_llm_call.requested_model"),
    Field::column("resource.codex.model", "core_llm_call.requested_model"),
    Field::column("resource.codex.effort", "core_llm_call.reasoning_effort"),
    Field::column(
        "resource.codex.thread_service_tier",
        "core_llm_call.service_tier",
    ),
    Field::column("payload.usage.input_tokens", "core_llm_call.input_uncached"),
    Field::column(
        "payload.usage.cached_input_tokens",
        "core_llm_call.cache_read",
    ),
    Field::column(
        "payload.usage.cache_write_input_tokens",
        "core_llm_call.cache_write_5m",
    ),
    Field::column("payload.usage.output_tokens", "core_llm_call.output"),
    Field::column(
        "payload.usage.reasoning_output_tokens",
        "core_llm_call.output_reasoning",
    ),
    Field::dropped("payload.usage.total_tokens", "the sum of the buckets"),
    Field::dropped(
        "payload.session_id",
        "the session row holds the tree's root",
    ),
    Field::dropped("payload.root_turn_id", "`task_started` holds the root turn"),
    Field::dropped("payload.turn_token_usage", "the sum of the turn's calls"),
    Field::dropped(
        "payload.thread_token_usage",
        "the sum of the thread's calls",
    ),
];

/// A `response_item` `message` (protocol/src/models.rs:1062-1083, 993-1025).
const MESSAGE: &[Field] = &[
    // The role and the content's fragment markers also decide `core_message.is_injected`, as
    // Codex's `is_contextual_user_message_content` does (core/src/event_mapping.rs:64-66).
    Field::column("payload.role", "core_message.role"),
    Field::gap(
        "payload.status",
        "core_message.codex_status: `incomplete` marks a cut message",
    ),
    Field::gap("payload.phase", "core_message.codex_phase"),
    Field::dropped("payload.encrypted_content", "ciphertext"),
];

/// Inter-agent mail (0.177.3: protocol/src/models.rs:1027-1031, 1181-1192).
const AGENT_MESSAGE: &[Field] = &[
    Field::gap("payload.author", "core_message.codex_author"),
    Field::gap("payload.recipient", "core_message.codex_recipient"),
    Field::column("payload.content[].type", "core_content_messages.blocks"),
    Field::column("payload.content[].text", "core_content_messages.text"),
    Field::dropped("payload.content[].encrypted_content", "ciphertext"),
];

/// The id, content and turn of both message kinds.
const MESSAGE_FIELDS: &[Field] = &[
    Field::column("payload.id", "core_message.native_id"),
    Field::column("payload.content", "core_content_messages.blocks"),
    Field::column("resource.codex.turn_id", "core_message.turn_id"),
    Field::column(
        "payload.internal_chat_message_metadata_passthrough.turn_id",
        "core_message.turn_id",
    ),
    Field::gap(
        "payload.internal_chat_message_metadata_passthrough.create_time",
        "core_message.created_at",
    ),
    Field::gap(
        "payload.internal_chat_message_metadata_passthrough.content_item_kinds",
        "core_content_messages.blocks, beside each block",
    ),
    Field::gap(
        "payload.internal_chat_message_metadata_passthrough.content_item_metadata",
        "core_content_messages.blocks, beside each block",
    ),
];

/// A `reasoning` item (protocol/src/models.rs:1095-1107), an assistant message.
const REASONING: &[Field] = &[
    Field::column("payload.id", "core_message.native_id"),
    Field::column("payload.summary", "core_content_messages.blocks"),
    Field::column("payload.content", "core_content_messages.blocks"),
    Field::dropped("payload.encrypted_content", "ciphertext"),
    Field::column("resource.codex.turn_id", "core_message.turn_id"),
    Field::column(
        "payload.internal_chat_message_metadata_passthrough.turn_id",
        "core_message.turn_id",
    ),
    Field::gap(
        "payload.internal_chat_message_metadata_passthrough.create_time",
        "core_message.created_at",
    ),
];

/// The id a client gave the turn it started (0.180.0: protocol/src/protocol.rs:2524-2527).
const CLIENT_TURN_ID: Field = Field::dropped(
    "payload.client_turn_id",
    "the client's own label for the turn, which no scry record joins on",
);

/// `task_started` (protocol/src/protocol.rs:2325-2348; turn_input.rs:80-86).
const TASK_STARTED: &[Field] = &[
    Field::column("payload.turn_id", "core_turn.native_id"),
    Field::gap("payload.root_turn_id", "core_turn.root_turn_id"),
    Field::gap("payload.trace_id", "core_turn.trace_id"),
    CLIENT_TURN_ID,
    Field::dropped(
        "payload.started_at",
        "the line's `timestamp` holds the instant",
    ),
    Field::column(
        "payload.model_context_window",
        "core_turn.codex_model_context_window",
    ),
    Field::gap("payload.collaboration_mode_kind", "core_turn.codex_mode"),
    Field::column(
        "payload.turn_attribution.turn_trigger",
        "core_turn.started_by",
    ),
    // Its presence also makes the turn's `core_turn.started_by` the harness.
    Field::gap(
        "payload.turn_attribution.parent_turn_id",
        "core_turn.parent_turn_id",
    ),
    Field::gap(
        "payload.turn_attribution.initiating_agent_path",
        "core_turn attribute",
    ),
    Field::dropped("payload.turn_attribution.turn_id", "a copy of `turn_id`"),
    Field::dropped(
        "payload.turn_attribution.root_turn_id",
        "a copy of `root_turn_id`",
    ),
];

/// `task_complete` and `turn_aborted` (protocol/src/protocol.rs:2295-2322, 4393-4416).
const TURN_END: &[Field] = &[
    Field::column("payload.turn_id", "core_turn_end.turn_id"),
    Field::column(
        "payload.time_to_first_token_ms",
        "core_turn_end.codex_ttft_ms",
    ),
    // Its tag is the class, and a connection error's `http_status_code` the HTTP status.
    Field::column("payload.error.codex_error_info", "core_error.class"),
    // Read when the class is missing or the catch-all `other`.
    Field::column(
        "payload.error.message",
        "core_content_errors.message_template",
    ),
    // 0.169.0: protocol/src/protocol.rs:2355-2359
    Field::dropped(
        "payload.error.rejected_audio_file_ids",
        "the uploaded audio files the request was rejected for, which Codex keeps to avoid \
         resending them",
    ),
    Field::dropped(
        "payload.last_agent_message",
        "the turn's last assistant message",
    ),
    Field::dropped("payload.started_at", "the turn's own rows hold its times"),
    Field::dropped("payload.completed_at", "the turn's own rows hold its times"),
    Field::dropped("payload.duration_ms", "the turn's own rows hold its times"),
    Field::dropped("payload.root_turn_id", "`task_started` holds the root turn"),
    Field::gap("payload.reason", "core_turn_end.codex_abort_reason"),
    CLIENT_TURN_ID,
];

/// `token_count` (protocol/src/protocol.rs:2494-2567). Its usage writes the call in a rollout from
/// before Codex wrote a `token_usage_record` per response, and copies that record in a later one.
const TOKEN_COUNT: &[Field] = &[
    // The running total names the call, which has no id there.
    Field::column("payload.info.total_token_usage", "core_llm_call.request_id"),
    Field::column(
        "payload.info.last_token_usage.total_tokens",
        "core_compaction.tokens_after_estimated",
    ),
    Field::column(
        "payload.info.last_token_usage.input_tokens",
        "core_llm_call.input_uncached",
    ),
    Field::column(
        "payload.info.last_token_usage.cached_input_tokens",
        "core_llm_call.cache_read",
    ),
    Field::column(
        "payload.info.last_token_usage.cache_write_input_tokens",
        "core_llm_call.cache_write_5m",
    ),
    Field::column(
        "payload.info.last_token_usage.output_tokens",
        "core_llm_call.output",
    ),
    Field::column(
        "payload.info.last_token_usage.reasoning_output_tokens",
        "core_llm_call.output_reasoning",
    ),
    Field::column("resource.codex.model", "core_llm_call.requested_model"),
    Field::column("resource.codex.effort", "core_llm_call.reasoning_effort"),
    Field::column(
        "resource.codex.thread_service_tier",
        "core_llm_call.service_tier",
    ),
    // 0.169.0: protocol/src/protocol.rs:2583-2586
    Field::dropped(
        "payload.info.last_usage_includes_reasoning",
        "whether the last context count includes earlier turns' reasoning, which only Codex's \
         context budgeting reads",
    ),
    Field::dropped(
        "payload.info.model_context_window",
        "core_turn.codex_model_context_window holds it, from `task_started`",
    ),
    // `core_compaction.turn_id` too, on an estimate.
    Field::column("resource.codex.turn_id", "core_llm_call.turn_id"),
    Field::column(
        "resource.codex.compaction_response_id",
        "core_compaction.llm_call_id",
    ),
    Field::column("payload.rate_limits.limit_id", "core_quota_sample.event_id"),
    Field::gap(
        "payload.rate_limits.limit_name",
        "core_quota_sample.codex_limit_name",
    ),
    Field::gap(
        "payload.rate_limits.normal_model_slug",
        "core_quota_sample.codex_model",
    ),
    Field::column(
        "payload.rate_limits.primary.used_percent",
        "core_quota_sample.used_basis_points",
    ),
    Field::column(
        "payload.rate_limits.primary.window_minutes",
        "core_quota_sample.window_minutes",
    ),
    Field::column(
        "payload.rate_limits.primary.resets_at",
        "core_quota_sample.resets_at",
    ),
    // 0.46.0: protocol/src/protocol.rs:647, since `resets_at`
    Field::gap(
        "payload.rate_limits.primary.resets_in_seconds",
        "core_quota_sample.resets_at",
    ),
    Field::gap(
        "payload.rate_limits.secondary.resets_in_seconds",
        "core_quota_sample.resets_at",
    ),
    Field::column(
        "payload.rate_limits.secondary.used_percent",
        "core_quota_sample.used_basis_points",
    ),
    Field::column(
        "payload.rate_limits.secondary.window_minutes",
        "core_quota_sample.window_minutes",
    ),
    Field::column(
        "payload.rate_limits.secondary.resets_at",
        "core_quota_sample.resets_at",
    ),
    Field::column(
        "payload.rate_limits.credits.has_credits",
        "core_quota_sample.codex_has_credits",
    ),
    Field::gap(
        "payload.rate_limits.credits.unlimited",
        "core_quota_sample.codex_credits_unlimited",
    ),
    Field::gap(
        "payload.rate_limits.credits.balance",
        "core_quota_sample.codex_credits_balance",
    ),
    Field::gap(
        "payload.rate_limits.individual_limit",
        "core_quota_sample.codex_spend_limit, codex_spend_used, \
         codex_spend_remaining_basis_points, codex_spend_resets_at",
    ),
    Field::gap(
        "payload.rate_limits.spend_control_reached",
        "core_quota_sample.codex_spend_control_reached",
    ),
    Field::column(
        "payload.rate_limits.plan_type",
        "core_quota_sample.codex_plan_type",
    ),
    Field::gap(
        "payload.rate_limits.rate_limit_reached_type",
        "core_quota_sample.codex_limit_reached",
    ),
];

/// The metadata Codex records beside a call or its output.
const PASSTHROUGH: &str = "payload.internal_chat_message_metadata_passthrough";

/// A `function_call` or `custom_tool_call` (protocol/src/models.rs:1124-1149, 1193-1216).
const CALL: &[Field] = &[
    Field::column("payload.call_id", "core_tool_call.native_id"),
    Field::column("resource.codex.turn_id", "core_tool_call.turn_id"),
    Field::column("payload.name", "core_tool_call.name"),
    Field::column("payload.namespace", "core_tool_call.codex_namespace"),
    Field::column("payload.arguments", "core_content_tool_io.arguments"),
    Field::column("payload.input", "core_content_tool_io.arguments"),
    Field::dropped(
        "payload.id",
        "the Responses item id; `call_id` is the call's",
    ),
    Field::dropped(
        "payload.status",
        "always `completed` for a call Codex dispatches",
    ),
    Field::dropped("payload.encrypted_content", "ciphertext"),
    Field::dropped("payload.encrypted_function_args", "ciphertext"),
    Field::column(
        "payload.internal_chat_message_metadata_passthrough.turn_id",
        "core_tool_call.turn_id",
    ),
    Field::gap(
        "payload.internal_chat_message_metadata_passthrough.create_time",
        "core_tool_call.created_at",
    ),
    Field::dropped(
        PASSTHROUGH,
        "about content entries, which a call has none of",
    ),
];

/// A `function_call_output` or `custom_tool_call_output` (protocol/src/models.rs:1173-1191,
/// 1217-1231, 993-1025).
const OUTPUT: &[Field] = &[
    Field::column("payload.call_id", "core_tool_call_end.event_id"),
    Field::column("resource.codex.turn_id", "core_tool_call_end.turn_id"),
    Field::column("payload.output", "core_content_tool_results.result"),
    // A call's output drops it; an output Codex injected (a client's context or an approved plan's
    // chunk) keys its message on it.
    Field::column("payload.id", "core_message.native_id"),
    // A call's output repeats its call row's name; a client's context output names the context,
    // which the 0.165.0 message text carried as `<external_KEY>`, and an approved plan's chunk is
    // `agent`'s `proposed_plan`, which the conversation module reads to write it as a message.
    Field::gap("payload.name", "core_message attribute: the context's name"),
    Field::gap(
        "payload.namespace",
        "core_message attribute: the context's namespace",
    ),
    Field::column(
        "payload.internal_chat_message_metadata_passthrough.turn_id",
        "core_tool_call_end.turn_id",
    ),
    Field::gap(
        "payload.internal_chat_message_metadata_passthrough.create_time",
        "core_tool_call_end.created_at",
    ),
    Field::gap(
        "payload.internal_chat_message_metadata_passthrough.cell_id",
        "core_codex_tool_call_cell.cell_id",
    ),
    Field::gap(
        "payload.internal_chat_message_metadata_passthrough.executed_tool_calls",
        "core_codex_tool_call_cell rows of the calls a cell ran",
    ),
    Field::dropped(
        PASSTHROUGH,
        "about content entries, which an output's result holds",
    ),
];

/// `thread_rolled_back` (protocol/src/protocol.rs:3842-3845).
const ROLLBACK: &[Field] = &[
    Field::column("payload.num_turns", "core_session_event.attributes"),
    Field::column("ordinal", "core_session_event.event_id"),
];

/// What every `item_completed` carries beside its item (protocol/src/protocol.rs:2086-2098).
const ITEM_COMPLETED: &[Field] = &[
    Field::column("payload.thread_id", "core_tool_call.session_id"),
    Field::column("payload.turn_id", "core_tool_call.turn_id"),
    Field::column("payload.started_at_ms", "core_tool_call.start_time"),
    Field::column("payload.completed_at_ms", "core_tool_call.end_time"),
    Field::dropped("payload.item.type", KIND),
    Field::column("payload.item.id", "core_tool_call.native_id"),
    Field::column("payload.item.status", "core_tool_call.status"),
];

/// A `CommandExecution` item (protocol/src/items.rs:251-290).
const COMMAND_EXECUTION: &[Field] = &[
    // A model-level call's item row holds it instead.
    Field::column("payload.item.exit_code", "core_tool_call_end.exit_code"),
    Field::column(
        "payload.item.duration",
        "core_codex_tool_call_item.duration_ms",
    ),
    Field::gap(
        "payload.item.aggregated_output",
        "core_content_tool_results.result of an `exec-…` command",
    ),
    Field::gap(
        "payload.item.command",
        "core_content_tool_io.arguments of an `exec-…` command",
    ),
    Field::gap("payload.item.cwd", "core_tool_call.cwd"),
    Field::gap(
        "payload.item.parsed_cmd",
        "core_tool_call.codex_command_category",
    ),
    Field::gap("payload.item.source", "core_tool_call.codex_command_source"),
    Field::gap("payload.item.process_id", "core_tool_call.codex_process_id"),
    Field::gap(
        "payload.item.interaction_input",
        "core_content_tool_io.arguments of the interaction",
    ),
    Field::column(
        "payload.item.plugin_id",
        "core_codex_tool_call_item.plugin_id",
    ),
    Field::gap("payload.item.script_path", "core_tool_call.script_path"),
];

/// A `FileChange` item (protocol/src/items.rs:418-433).
const FILE_CHANGE: &[Field] = &[
    Field::gap("payload.item.changes", "a `file_change` entity"),
    Field::gap(
        "payload.item.stdout",
        "core_content_tool_results.result of an `exec-…` patch",
    ),
    Field::gap(
        "payload.item.stderr",
        "core_content_tool_results.result of an `exec-…` patch",
    ),
    Field::gap(
        "payload.item.auto_approved",
        "core_tool_call_decision.decision_source `config` when no decision arrives",
    ),
];

/// An `McpToolCall` item (protocol/src/items.rs:455-497), whose fields are camelCase.
const MCP_TOOL_CALL: &[Field] = &[
    Field::column("payload.item.server", "core_tool_call.server"),
    // 0.172.0: protocol/src/items.rs:484-487, the scope that registered the server.
    Field::gap(
        "payload.item.environmentId",
        "core_codex_tool_call_item.environment_id",
    ),
    Field::column("payload.item.tool", "core_tool_call.name"),
    Field::column("payload.item.arguments", "core_content_tool_io.arguments"),
    Field::column("payload.item.result", "core_content_tool_results.result"),
    // A failure without an exit code.
    Field::column("payload.item.error", "core_content_errors.message_template"),
    Field::column(
        "payload.item.duration",
        "core_codex_tool_call_item.duration_ms",
    ),
    Field::column(
        "payload.item.connectorId",
        "core_codex_tool_call_item.connector_id",
    ),
    Field::column(
        "payload.item.pluginId",
        "core_codex_tool_call_item.plugin_id",
    ),
    Field::column("payload.item.appName", "core_codex_tool_call_item.app_name"),
    Field::column(
        "payload.item.actionName",
        "core_codex_tool_call_item.action_name",
    ),
    Field::column("payload.item.linkId", "core_codex_tool_call_item.link_id"),
    Field::column(
        "payload.item.readOnlyHint",
        "core_codex_tool_call_item.read_only_hint",
    ),
    Field::dropped("payload.item.mcpAppResourceUri", "a UI rendering hint"),
    Field::dropped("payload.item.mcpAppUi", "a UI rendering hint"),
];

/// A `DynamicToolCall` item (protocol/src/items.rs:299-319).
const DYNAMIC_TOOL_CALL: &[Field] = &[
    Field::column("payload.item.tool", "core_tool_call.name"),
    Field::column("payload.item.namespace", "core_tool_call.codex_namespace"),
    Field::gap(
        "payload.item.arguments",
        "core_content_tool_io.arguments of an `exec-…` call",
    ),
    Field::gap(
        "payload.item.content_items",
        "core_content_tool_results.result of an `exec-…` call",
    ),
    Field::dropped(
        "payload.item.success",
        "the status, which Codex sets from it (core/src/tools/handlers/dynamic.rs:244-274)",
    ),
    // A failure without an exit code.
    Field::column("payload.item.error", "core_content_errors.message_template"),
    Field::column(
        "payload.item.duration",
        "core_codex_tool_call_item.duration_ms",
    ),
];

/// A `SubAgentActivity` item (protocol/src/items.rs:368-377): a start names its spawn call's
/// child.
const SUB_AGENT_ACTIVITY: &[Field] = &[
    Field::column(
        "payload.item.agent_thread_id",
        "core_codex_tool_call_item.spawned_session_id",
    ),
    Field::dropped(
        "payload.item.kind",
        "which activity it is; only a start writes a row",
    ),
    Field::dropped(
        "payload.item.agent_path",
        "the spawn call's arguments hold it as `task_name`",
    ),
    Field::dropped(
        "payload.item.model",
        "the child session's calls name their model",
    ),
    Field::dropped(
        "payload.item.reasoning_effort",
        "the child session's turns record their effort",
    ),
];

/// A Legacy thread's `sub_agent_activity` (protocol/src/protocol.rs:4544-4557), its item's copy.
const SUB_AGENT_ACTIVITY_EVENT: &[Field] = &[
    Field::column("payload.event_id", "core_codex_tool_call_item.event_id"),
    Field::column(
        "payload.agent_thread_id",
        "core_codex_tool_call_item.spawned_session_id",
    ),
    Field::column(
        "resource.codex.turn_id",
        "core_codex_tool_call_item.turn_id",
    ),
    Field::column(
        "payload.occurred_at_ms",
        "core_codex_tool_call_item.end_time",
    ),
    Field::dropped(
        "payload.kind",
        "which activity it is; only a start writes a row",
    ),
    Field::dropped(
        "payload.agent_path",
        "the spawn call's arguments hold it as `task_name`",
    ),
    Field::dropped(
        "payload.model",
        "the child session's calls name their model",
    ),
    Field::dropped(
        "payload.reasoning_effort",
        "the child session's turns record their effort",
    ),
];

/// A `CollabAgentToolCall` item (protocol/src/items.rs:345-366).
const COLLAB_AGENT_TOOL_CALL: &[Field] = &[
    Field::column("payload.item.tool", "core_tool_call.name"),
    Field::dropped("payload.item.sender_thread_id", "the session holds it"),
    // A `spawn_agent` call's one receiver is the session it started; an inner command's end holds
    // it instead.
    Field::column(
        "payload.item.receiver_thread_ids",
        "core_codex_tool_call_item.spawned_session_id",
    ),
    Field::gap("payload.item.receiver_agents", "core_tool_call attribute"),
    Field::gap("payload.item.agents_states", "core_tool_call attribute"),
    Field::gap("payload.item.prompt", "core_content_tool_io.arguments"),
    Field::gap("payload.item.model", "core_tool_call attribute"),
    Field::gap("payload.item.reasoning_effort", "core_tool_call attribute"),
];

/// A Legacy thread's `mcp_tool_call_end` (protocol/src/protocol.rs:2853-2888).
const MCP_TOOL_CALL_END: &[Field] = &[
    Field::column("payload.call_id", "core_codex_tool_call_item.event_id"),
    Field::column("payload.turn_id", "core_codex_tool_call_item.turn_id"),
    Field::column(
        "resource.codex.turn_id",
        "core_codex_tool_call_item.turn_id",
    ),
    Field::dropped(
        "payload.invocation",
        "the call's row and arguments hold its server, tool and arguments",
    ),
    Field::column(
        "payload.connector_id",
        "core_codex_tool_call_item.connector_id",
    ),
    Field::column("payload.plugin_id", "core_codex_tool_call_item.plugin_id"),
    Field::column("payload.app_name", "core_codex_tool_call_item.app_name"),
    Field::column(
        "payload.action_name",
        "core_codex_tool_call_item.action_name",
    ),
    Field::column("payload.link_id", "core_codex_tool_call_item.link_id"),
    Field::column(
        "payload.read_only_hint",
        "core_codex_tool_call_item.read_only_hint",
    ),
    Field::dropped("payload.mcp_app_resource_uri", "a UI rendering hint"),
    Field::dropped("payload.mcp_app_ui", "a UI rendering hint"),
    Field::column("payload.duration", "core_codex_tool_call_item.duration_ms"),
    Field::dropped("payload.result.Ok", "the call's output holds the result"),
    Field::column(
        "payload.result.Ok.isError",
        "core_codex_tool_call_item.status",
    ),
    Field::column("payload.result.Err", "core_content_errors.message_template"),
];

/// A Legacy thread's `patch_apply_end` (protocol/src/protocol.rs:3887-3913).
const PATCH_APPLY_END: &[Field] = &[
    Field::column("payload.call_id", "core_codex_tool_call_item.event_id"),
    Field::column("payload.turn_id", "core_codex_tool_call_item.turn_id"),
    Field::column(
        "resource.codex.turn_id",
        "core_codex_tool_call_item.turn_id",
    ),
    Field::column("payload.status", "core_codex_tool_call_item.status"),
    // The status when the line has none, as before Codex wrote one (`rust-v0.100.0`
    // protocol/src/protocol.rs:2222-2238).
    Field::column("payload.success", "core_codex_tool_call_item.status"),
    Field::gap(
        "payload.stdout",
        "core_content_tool_results.result of the patch's own output",
    ),
    Field::gap(
        "payload.stderr",
        "core_content_tool_results.result of the patch's own output",
    ),
    Field::gap("payload.changes", "a `file_change` entity"),
];

/// An `ImageView` item (protocol/src/items.rs:395-400).
const IMAGE_VIEW: &[Field] = &[Field::gap(
    "payload.item.path",
    "core_content_tool_io.arguments of an `exec-…` call",
)];

/// An `Extension` item: its kind names its tool, and its other fields are the extension's own
/// (codex-extension-items).
const EXTENSION: &[Field] = &[
    Field::column("payload.item.kind", "core_tool_call.name"),
    Field::gap(
        "payload.item",
        "per extension kind: the call's arguments and outcome",
    ),
];

/// The fields of OTel log event `event`, which the conversation module reads.
pub(super) fn conversation_otel_log(event: ReadEvent) -> Box<[Field]> {
    let own = match event {
        ReadEvent::SseEvent => SSE_EVENT,
        ReadEvent::TurnCost => TURN_COST,
        ReadEvent::ConversationStarts => CONVERSATION_STARTS,
        ReadEvent::UserPrompt => USER_PROMPT,
    };
    [OTEL_RESOURCE, LOG_COMMON, own].concat().into()
}

/// The fields of OTel log event `event`, which the tools module reads.
pub(super) fn tools_otel_log(event: tools::ReadEvent) -> Box<[Field]> {
    let own = match event {
        tools::ReadEvent::ToolDecision => TOOL_DECISION,
        tools::ReadEvent::ToolResult => TOOL_RESULT,
    };
    [OTEL_RESOURCE, LOG_COMMON, own].concat().into()
}

/// The resource Codex exports every record under (otel/src/provider.rs:366-390).
const OTEL_RESOURCE: &[Field] = &[
    Field::dropped("resource.service.name", "routes the record to its stream"),
    Field::dropped(
        "resource.service.version",
        "the store reads it as the record's version, which every row's header holds",
    ),
    Field::dropped("resource.env", "a host fact, the agent's host row holds"),
    Field::dropped("resource.host.name", "the agent's host id names the host"),
    Field::dropped(
        "resource.telemetry.sdk",
        "the OpenTelemetry SDK's own name, language and version, not a Codex field",
    ),
];

/// What `tracing-opentelemetry` 0.32.1 adds to every span Codex exports: its timings, source
/// location, target and thread. They are the tracing library's, not Codex fields.
const TRACING: &[Field] = &[
    Field::dropped("busy_ns", "the tracing library's span timing"),
    Field::dropped("idle_ns", "the tracing library's span timing"),
    Field::dropped("code", "the tracing library's source location of the span"),
    Field::dropped("target", "the tracing library's module target of the span"),
    Field::dropped(
        "thread",
        "the tracing library's thread, usually a tokio worker",
    ),
];

/// The attributes every log event carries whose fate is the same on each
/// (otel/src/events/shared.rs:14-31).
const LOG_COMMON: &[Field] = &[
    Field::dropped("event.name", KIND),
    Field::dropped("app.version", "the header's harness_version holds it"),
    Field::dropped(
        "originator",
        "the rollout's `session_meta` gives core_session.entrypoint unsanitized; a session with \
         no rollout has no session row to hold it",
    ),
];

/// A `codex.sse_event` (otel/src/events/session_telemetry.rs:1057-1146).
const SSE_EVENT: &[Field] = &[
    Field::column("resource.scry.person", "core_llm_call_otel.person"),
    Field::column("conversation.id", "core_llm_call_otel.session_id"),
    Field::column("event.timestamp", "core_llm_call_otel.event_id"),
    Field::dropped("event.kind", KIND),
    Field::column("user.account_id", "core_llm_call_otel.account"),
    Field::column("user.email", "core_llm_call_otel.user_email"),
    Field::dropped("auth_mode", "core_session_billing.auth_mode holds it"),
    Field::dropped(
        "terminal.type",
        "the session's `codex.conversation_starts` carries it",
    ),
    Field::column("model", "core_llm_call_otel.requested_model"),
    Field::dropped("slug", "`model` holds it"),
    Field::column(
        "input_token_count",
        "core_llm_call_otel.check_input_uncached",
    ),
    Field::column("cached_token_count", "core_llm_call_otel.check_cache_read"),
    Field::column(
        "cache_write_token_count",
        "core_llm_call_otel.check_cache_write_5m",
    ),
    Field::column("output_token_count", "core_llm_call_otel.check_output"),
    Field::column(
        "reasoning_token_count",
        "core_llm_call_otel.output_reasoning",
    ),
    Field::dropped("tool_token_count", "the sum of the buckets"),
    Field::column("ttft_ms", "core_llm_call_otel.ttft_ms"),
    Field::column("service_tier", "core_llm_call_otel.service_tier"),
    Field::column(
        "model_reasoning_effort",
        "core_llm_call_otel.reasoning_effort",
    ),
    Field::dropped(
        "error.message",
        "marks a failed try, which its `PostModelRequest` hook records",
    ),
    Field::dropped("duration_ms", "a stream event's timing, with no call key"),
];

/// A `codex.turn_cost` (otel/src/events/session_telemetry.rs:398-450).
const TURN_COST: &[Field] = &[
    UNCALLED_PERSON,
    Field::column("conversation.id", "core_codex_turn_cost.session_id"),
    Field::dropped("event.timestamp", "the record's own time holds it"),
    Field::dropped("user.account_id", "the call's facet holds the account"),
    Field::dropped("user.email", "the call's facet holds the account's email"),
    Field::dropped("auth_mode", "core_session_billing.auth_mode holds it"),
    Field::dropped(
        "terminal.type",
        "the session's `codex.conversation_starts` carries it",
    ),
    Field::dropped("model", "the turn's calls hold their model"),
    Field::dropped("slug", "the turn's calls hold their model"),
    Field::column("turn.id", "core_codex_turn_cost.turn_id"),
    Field::column(
        "usage.estimated_usd",
        "core_codex_turn_cost.cost_reported_nano_usd",
    ),
    Field::column("speed", "core_codex_turn_cost.speed"),
    Field::dropped(
        "turn.interrupted",
        "the turn's `turn_aborted` line holds it",
    ),
    Field::dropped(
        "reasoning_effort",
        "each call holds the effort its request sent",
    ),
];

/// A `codex.conversation_starts` (otel/src/events/session_telemetry.rs:678-715).
const CONVERSATION_STARTS: &[Field] = &[
    UNCALLED_PERSON,
    Field::column("conversation.id", "core_session_billing.event_id"),
    Field::column("event.timestamp", "core_session_billing.ts"),
    Field::dropped("user.account_id", "the calls' facets hold the account"),
    Field::dropped("user.email", "the calls' facets hold the account's email"),
    Field::column("auth_mode", "core_session_billing.auth_mode"),
    Field::gap("terminal.type", "core_session.terminal"),
    Field::dropped("model", "the session's calls hold their model"),
    Field::dropped("slug", "the session's calls hold their model"),
    Field::column("provider_name", "core_session_billing.provider"),
    Field::dropped(
        "reasoning_effort",
        "each call holds the effort its request sent",
    ),
    Field::gap("reasoning_summary", "core_session attribute"),
    Field::dropped(
        "context_window",
        "core_turn.codex_model_context_window holds it per turn",
    ),
    Field::gap(
        "auto_compact_token_limit",
        "core_session.codex_auto_compact_token_limit",
    ),
    Field::gap("approval_policy", "core_session.approval_policy"),
    Field::gap("sandbox_policy", "core_session.sandbox_policy"),
    Field::gap("mcp_servers", "core_session.mcp_servers"),
    Field::gap(
        "auth",
        "core_session_billing attributes: how the session authenticated",
    ),
    // 0.169.0: otel/src/events/session_telemetry.rs:707-711
    Field::gap(
        "config.legacy_multi_agent_disabled_sources",
        "core_session attribute: the config layers that turn `features.multi_agent` off",
    ),
];

/// A `codex.user_prompt` (otel/src/events/session_telemetry.rs:1150-1195). Its input counts go
/// only on the trace-only twin event, a span event of the enclosing phase span.
const USER_PROMPT: &[Field] = &[
    UNCALLED_PERSON,
    Field::column("conversation.id", "core_message.session_id"),
    Field::column("event.timestamp", "core_message.native_id"),
    Field::dropped("user.account_id", "the calls' facets hold the account"),
    Field::dropped("user.email", "the calls' facets hold the account's email"),
    Field::dropped("auth_mode", "core_session_billing.auth_mode holds it"),
    Field::dropped(
        "terminal.type",
        "the session's `codex.conversation_starts` carries it",
    ),
    Field::dropped("model", "the turn's calls hold their model"),
    Field::dropped("slug", "the turn's calls hold their model"),
    Field::column("prompt", "core_content_messages.text"),
    Field::column("prompt_length", "core_message.withheld_length"),
];

/// A `codex.tool_decision` (otel/src/events/session_telemetry.rs:1196-1224).
const TOOL_DECISION: &[Field] = &[
    UNCALLED_PERSON,
    Field::column("conversation.id", "core_wait_end.session_id"),
    Field::column("event.timestamp", "core_wait_end.event_id"),
    Field::dropped("user.account_id", "the calls' facets hold the account"),
    Field::dropped("user.email", "the calls' facets hold the account's email"),
    Field::dropped("auth_mode", "core_session_billing.auth_mode holds it"),
    Field::dropped(
        "terminal.type",
        "the session's `codex.conversation_starts` carries it",
    ),
    Field::dropped("model", "the turn's calls hold their model"),
    Field::dropped("slug", "the turn's calls hold their model"),
    Field::column("call_id", "core_wait_end.attributes"),
    Field::column("decision", "core_wait_end.permission_decision"),
    Field::column("source", "core_wait_end.decision_source"),
    Field::column("tool_name", "core_tool_call.name"),
    Field::column("tool_namespace", "core_tool_call.codex_namespace"),
];

/// A `codex.tool_result` (otel/src/tool_result.rs:35-82).
const TOOL_RESULT: &[Field] = &[
    UNCALLED_PERSON,
    Field::column("conversation.id", "core_tool_call_otel.session_id"),
    Field::dropped("event.timestamp", "the record's own time holds it"),
    Field::dropped("user.account_id", "the calls' facets hold the account"),
    Field::dropped("user.email", "the calls' facets hold the account's email"),
    Field::dropped("auth_mode", "core_session_billing.auth_mode holds it"),
    Field::dropped(
        "terminal.type",
        "the session's `codex.conversation_starts` carries it",
    ),
    Field::dropped("model", "the turn's calls hold their model"),
    Field::dropped("slug", "the turn's calls hold their model"),
    Field::column("call_id", "core_tool_call_otel.event_id"),
    Field::column("success", "core_tool_call_otel.codex_has_run"),
    Field::column("duration_ms", "core_tool_call_otel.duration_ms"),
    Field::dropped("tool_result_seq", "an order local to one Codex process"),
    Field::dropped("output_truncated", "whether the `output` preview was cut"),
    Field::dropped("tool_name", "the rollout's tool call holds it"),
    Field::dropped("tool_namespace", "the rollout's tool call holds it"),
    Field::dropped("mcp_server", "the rollout's tool call holds it"),
    Field::dropped("mcp_server_origin", "the rollout's tool call holds it"),
    Field::dropped(
        "product_sku",
        "the thread's product label for Codex's own analytics",
    ),
    Field::gap(
        "arguments",
        "core_content_tool_io.arguments of a call no rollout records",
    ),
    Field::gap(
        "output",
        "core_content_tool_results.result of a call no rollout records",
    ),
    Field::gap(
        "agent_name",
        "core_session attribute: a subagent's path or nickname",
    ),
];

/// What every read span carries beside its resource, `tracing`'s keys and its own: the sender's
/// person and the events `tracing` names by line.
const SPAN_COMMON: &[Field] = &[UNCALLED_PERSON, LINE_NAMED_EVENTS];

/// The events `tracing` names by their source line (`event <file>:<line>`), which the field walk
/// reads as one event: the copies `trace_event!` and `log_and_trace_event!` export beside OTel
/// log events (otel/src/events/shared.rs:34-63), and diagnostics such as a retry's
/// (codex-client/src/retry.rs:72-80).
const LINE_NAMED_EVENTS: Field = Field::dropped(
    "events[event <file>:<line>]",
    "copies of OTel log events the log stream carries, and diagnostics no column holds",
);

/// The attributes and events of span `span`, which the conversation module reads.
pub(super) fn span(span: ReadSpan) -> Box<[Field]> {
    let own = match span {
        ReadSpan::TryRunSamplingRequest => TRY_RUN_SAMPLING_REQUEST,
        ReadSpan::Sampling => SAMPLING,
        ReadSpan::ReceivingStream => &[],
        ReadSpan::HandleResponses => HANDLE_RESPONSES,
    };
    [OTEL_RESOURCE, TRACING, SPAN_COMMON, own].concat().into()
}

/// The attributes and events of a `code_mode.handler.execute` or `code_mode.handler.wait` span,
/// which the tools module reads.
pub(super) fn code_mode_handler() -> Box<[Field]> {
    [OTEL_RESOURCE, TRACING, SPAN_COMMON, CODE_MODE_HANDLER]
        .concat()
        .into()
}

/// The attributes and events of a span carrying a cell's dispatch event, which the tools module
/// reads.
pub(super) fn nested() -> Box<[Field]> {
    [
        OTEL_RESOURCE,
        TRACING,
        SPAN_COMMON,
        NESTED,
        DISPATCHED,
        DISPATCH_INTERRUPTED,
    ]
    .concat()
    .into()
}

/// `try_run_sampling_request` (core/src/session/turn.rs:2646-2654), and the event its loop
/// emits when mail cuts the response short (core/src/session/turn.rs:3029-3036).
const TRY_RUN_SAMPLING_REQUEST: &[Field] = &[
    Field::column("turn_id", "core_codex_llm_call_span.turn_id"),
    Field::dropped("model", "the call's requested_model holds it"),
    Field::dropped(
        "events[codex.mailbox_preemption]",
        "a response cut short to deliver mailbox mail, which no table models",
    ),
];

/// `codex.sampling` (core/src/session/turn.rs:2689-2694).
const SAMPLING: &[Field] = &[
    Field::column("conversation.id", "core_codex_llm_call_span.session_id"),
    Field::column("turn.id", "core_codex_llm_call_span.turn_id"),
    Field::dropped("codex.turn.phase", "always `sampling` on this span"),
];

/// `handle_responses` (core/src/session/turn.rs:2803-2822).
const HANDLE_RESPONSES: &[Field] = &[
    Field::column(
        "gen_ai.usage.input_tokens",
        "core_codex_llm_call_span.check_input_uncached",
    ),
    Field::column(
        "gen_ai.usage.cache_read.input_tokens",
        "core_codex_llm_call_span.check_cache_read",
    ),
    Field::column(
        "gen_ai.usage.cache_write.input_tokens",
        "core_codex_llm_call_span.check_cache_write_5m",
    ),
    Field::column(
        "gen_ai.usage.output_tokens",
        "core_codex_llm_call_span.check_output",
    ),
    Field::dropped(
        "codex.usage.reasoning_output_tokens",
        "the call's row or facet holds it",
    ),
    Field::dropped("codex.usage.total_tokens", "the sum of the buckets"),
    Field::dropped(
        "codex.request.reasoning_effort",
        "the call's row or facet holds it",
    ),
    Field::dropped("otel.name", "the span's name, which routes it"),
    Field::dropped(
        "tool_name",
        "a stream event's tool, which the call rows hold",
    ),
    Field::dropped("from", "a stream event's source"),
    // 0.169.0: core/src/session/turn.rs:3090, 3101-3104
    Field::dropped(
        "codex.response.receive_wait_ms",
        "the wait for this stream event, which the span's `receiving` child span times",
    ),
];

/// `code_mode.handler.execute` and `code_mode.handler.wait`, which declare the same fields
/// (core/src/tools/code_mode/execute_handler.rs:200-212, wait_handler.rs:82-93).
const CODE_MODE_HANDLER: &[Field] = &[
    Field::column("conversation.id", "core_codex_tool_call_cell.session_id"),
    Field::column("turn_id", "core_codex_tool_call_cell.turn_id"),
    Field::column("call_id", "core_codex_tool_call_cell.event_id"),
    Field::column("cell.id", "core_codex_tool_call_cell.cell_id"),
    Field::column("outcome", "core_codex_tool_call_cell.status"),
];

/// The span that carries a cell's dispatch event, `code_mode.broker.invoke_tool`
/// (core/src/tools/code_mode/delegate.rs:305-316), and its other events
/// (core/src/tools/call_trace.rs:32-80): the cell is on the dispatch event.
const NESTED: &[Field] = &[
    Field::dropped("conversation.id", "a copy of the dispatch event's"),
    Field::dropped("cell.id", "a copy of the dispatch event's"),
    Field::dropped(
        "runtime_tool_call_id",
        "the cell runtime's own id for the call, which nothing else names",
    ),
    Field::dropped(
        "tool_name",
        "the inner command's own tool call holds its name",
    ),
    Field::dropped(
        "tool_namespace",
        "the inner command's own tool call holds its namespace",
    ),
    Field::dropped(
        "events[codex.tool_call_received]",
        "the broker's receipt of the call, before the dispatch event names its turn",
    ),
    Field::dropped(
        "events[codex.tool_result_ready]",
        "a milestone of the inner command, whose own rows hold its result",
    ),
];

/// The dispatch event, `codex.code_mode.nested_tool_dispatched`
/// (core/src/tools/code_mode/mod.rs:358-368), with what `tracing-opentelemetry` adds to every
/// event: its level, target and source location.
const DISPATCHED: &[Field] = &[
    Field::dropped(
        "events[codex.code_mode.nested_tool_dispatched].event.name",
        KIND,
    ),
    Field::column(
        "events[codex.code_mode.nested_tool_dispatched].conversation.id",
        "core_codex_tool_call_cell.session_id",
    ),
    Field::column(
        "events[codex.code_mode.nested_tool_dispatched].turn_id",
        "core_codex_tool_call_cell.turn_id",
    ),
    Field::column(
        "events[codex.code_mode.nested_tool_dispatched].call_id",
        "core_codex_tool_call_cell.event_id",
    ),
    Field::column(
        "events[codex.code_mode.nested_tool_dispatched].cell.id",
        "core_codex_tool_call_cell.cell_id",
    ),
    Field::dropped(
        "events[codex.code_mode.nested_tool_dispatched].runtime_tool_call_id",
        "the cell runtime's own id for the call, which nothing else names",
    ),
    // 0.169.0: core/src/tools/code_mode/mod.rs:370-372
    Field::dropped(
        "events[codex.code_mode.nested_tool_dispatched].tool_name",
        "the inner command's own tool call holds its name",
    ),
    Field::dropped(
        "events[codex.code_mode.nested_tool_dispatched].tool_namespace",
        "the inner command's own tool call holds its namespace",
    ),
    Field::dropped(
        "events[codex.code_mode.nested_tool_dispatched].tool_source",
        "always `code_mode` on this event",
    ),
    Field::dropped(
        "events[codex.code_mode.nested_tool_dispatched].level",
        "the tracing library's event level",
    ),
    Field::dropped(
        "events[codex.code_mode.nested_tool_dispatched].target",
        "the tracing library's module target of the event",
    ),
    Field::dropped(
        "events[codex.code_mode.nested_tool_dispatched].code",
        "the tracing library's source location of the event",
    ),
];

/// The event an interrupted dispatch leaves on the dispatch's span,
/// `codex.code_mode.nested_tool_dispatch_interrupted`
/// (core/src/tools/code_mode/telemetry.rs:152-162), with what `tracing-opentelemetry` adds to
/// every event.
const DISPATCH_INTERRUPTED: &[Field] = &[
    Field::dropped(
        "events[codex.code_mode.nested_tool_dispatch_interrupted].event.name",
        KIND,
    ),
    Field::dropped(
        "events[codex.code_mode.nested_tool_dispatch_interrupted].conversation.id",
        "a copy of the dispatch event's",
    ),
    Field::dropped(
        "events[codex.code_mode.nested_tool_dispatch_interrupted].call_id",
        "a copy of the dispatch event's",
    ),
    Field::gap(
        "events[codex.code_mode.nested_tool_dispatch_interrupted].outcome",
        "core_tool_call_end.status of the inner command",
    ),
    Field::dropped(
        "events[codex.code_mode.nested_tool_dispatch_interrupted].level",
        "the tracing library's event level",
    ),
    Field::dropped(
        "events[codex.code_mode.nested_tool_dispatch_interrupted].target",
        "the tracing library's module target of the event",
    ),
    Field::dropped(
        "events[codex.code_mode.nested_tool_dispatch_interrupted].code",
        "the tracing library's source location of the event",
    ),
];

/// The fields of the hook payload whose `cwd` the conversation module stores in the session's hook
/// facet ([`conversation::FACET_HOOK`]): [`HOOK`]'s, with that `cwd` a column.
pub(super) fn facet_hook() -> Box<[Field]> {
    let cwd = Field::column("cwd", "core_session_hook.cwd");
    HOOK.iter()
        .map(|field| if field.path == cwd.path { cwd } else { *field })
        .collect()
}

/// Every hook payload's fields, each event carrying a subset (`hooks/src/schema.rs:279-640`,
/// `hooks/src/events/model_request.rs:20-80`). Its ids place the row it writes, a tool hook, a
/// wait, a session event, a try's error or a session end, declared here under the wait's columns,
/// except `tool_use_id` and `parent_tool_use_id`, which only a tool hook's row holds, and
/// `thread_id`, which only a model-request hook carries, declared under its error row's; a payload
/// that writes none is skipped.
pub(super) const HOOK: &[Field] = &[
    Field::dropped("hook_event_name", KIND),
    Field::column("transcript_path", "core_wait.session_id"),
    Field::column("session_id", "core_wait.session_id"),
    Field::column("turn_id", "core_wait.turn_id"),
    Field::column("tool_use_id", "core_codex_tool_hook.tool_call_id"),
    Field::column("parent_tool_use_id", "core_codex_tool_hook.tool_call_id"),
    Field::column("agent_id", "core_wait.session_id"),
    Field::dropped("agent_type", "the subagent's `session_meta` holds its role"),
    Field::dropped(
        "agent_transcript_path",
        "the subagent's rollout surface knows its file",
    ),
    Field::dropped(
        "cwd",
        "the session's folder, or on PreToolUse, PostToolUse and PermissionRequest a local \
         tool's own working folder (0.169.0: hooks/src/events/common.rs:24-29), which \
         session_meta, the SessionStart facet or the rollout's tool call holds",
    ),
    Field::dropped("model", "the rollout's calls hold their model"),
    Field::gap(
        "permission_mode",
        "core_turn attribute: the permission mode",
    ),
    Field::dropped(
        "tool_name",
        "the rollout holds the name. PreToolUse and PermissionRequest hash it with the input",
    ),
    Field::dropped(
        "tool_input",
        "the rollout holds the arguments. PreToolUse and PermissionRequest hash them, or a \
         command alone, and a `write_stdin` prompt's name its call",
    ),
    Field::dropped("tool_response", "the rollout's tool output holds it"),
    Field::dropped(
        "workspace_cwd",
        "the session's folder, which session_meta holds, beside the patch's own `cwd`",
    ),
    Field::gap(
        "tool_target_is_remote",
        "core_tool_call attribute: the tool's files are not on the hook's machine",
    ),
    Field::gap(
        "review_only",
        "core_tool_call attribute: a recorded review, which runs no tool",
    ),
    Field::dropped("trigger", "the rollout's compaction holds it"),
    Field::column("source", "core_session_event.kind"),
    Field::dropped(
        "reason",
        "`SessionEnd`'s is always `other` (`hooks/src/events/session_end.rs:24`, \
         `hooks/src/schema.rs:805-807`)",
    ),
    Field::dropped("prompt", "the rollout holds the prompt"),
    Field::dropped("stop_hook_active", "whether a Stop hook is already running"),
    Field::dropped("last_assistant_message", "the rollout holds the message"),
    Field::column("status", "core_error.attributes"),
    Field::column("error", "core_content_errors.message_template"),
    Field::dropped(
        "token_usage",
        "a cut try's usage, summed over its resampled responses (0.169.0: \
         core/src/session/turn.rs:3148-3152, 3543-3547) or one response's from 0.172.0 \
         (0.172.0: core/src/hook_runtime/sampling.rs:1-3), which its calls' records hold",
    ),
    // 0.172.0: hooks/src/events/model_request.rs:32-34, 124-131, the model-request hooks' fields.
    Field::column("kind", "core_error.attributes"),
    Field::column("request_id", "core_error.attributes"),
    Field::column("attempt_number", "core_error.attributes"),
    Field::gap(
        "response_id",
        "core_error.llm_call_id: the response a cut try got, the key of its call",
    ),
    Field::gap(
        "thread_id",
        "core_error.session_id: the issuing thread, which capture::ids infers from agent_id, \
         transcript_path or session_id",
    ),
];

/// The quota poll's `account/rateLimits/read` answer
/// (`app-server-protocol/src/protocol/v2/account.rs:337-351, 670-783`).
pub(super) const QUOTA: &[Field] = &[
    Field::dropped("id", "the JSON-RPC request's id"),
    // The poll adds the account `auth.json` names, since the answer names none.
    Field::column("codex.account_id", "core_quota_sample.account"),
    Field::column(
        "result.ordinaryUsageAllowed",
        "core_quota_sample.codex_is_ordinary_usage_allowed",
    ),
    Field::column("result.rateLimits.limitId", "core_quota_sample.event_id"),
    Field::gap(
        "result.rateLimits.limitName",
        "core_quota_sample.codex_limit_name",
    ),
    Field::gap(
        "result.rateLimits.normalModelSlug",
        "core_quota_sample.codex_model",
    ),
    Field::column(
        "result.rateLimits.primary.usedPercent",
        "core_quota_sample.used_basis_points",
    ),
    Field::column(
        "result.rateLimits.primary.windowDurationMins",
        "core_quota_sample.window_minutes",
    ),
    Field::column(
        "result.rateLimits.primary.resetsAt",
        "core_quota_sample.resets_at",
    ),
    Field::column(
        "result.rateLimits.secondary.usedPercent",
        "core_quota_sample.used_basis_points",
    ),
    Field::column(
        "result.rateLimits.secondary.windowDurationMins",
        "core_quota_sample.window_minutes",
    ),
    Field::column(
        "result.rateLimits.secondary.resetsAt",
        "core_quota_sample.resets_at",
    ),
    Field::column(
        "result.rateLimits.credits.hasCredits",
        "core_quota_sample.codex_has_credits",
    ),
    Field::gap(
        "result.rateLimits.credits.unlimited",
        "core_quota_sample.codex_credits_unlimited",
    ),
    Field::gap(
        "result.rateLimits.credits.balance",
        "core_quota_sample.codex_credits_balance",
    ),
    Field::gap(
        "result.rateLimits.individualLimit",
        "core_quota_sample.codex_spend_limit, codex_spend_used, \
         codex_spend_remaining_basis_points, codex_spend_resets_at",
    ),
    Field::gap(
        "result.rateLimits.spendControlReached",
        "core_quota_sample.codex_spend_control_reached",
    ),
    Field::column(
        "result.rateLimits.planType",
        "core_quota_sample.codex_plan_type",
    ),
    Field::gap(
        "result.rateLimits.rateLimitReachedType",
        "core_quota_sample.codex_limit_reached",
    ),
    // Keyed by each metered bucket's limit id.
    Field::keyed("result.rateLimitsByLimitId"),
    Field::gap(
        "result.rateLimitsByLimitId.*",
        "core_quota_sample rows per metered bucket",
    ),
    Field::gap(
        "result.rateLimitResetCredits",
        "core_quota_sample attribute",
    ),
    Field::dropped(
        "result.accountId",
        "the poll's own `auth.json` account keys its samples, added as the `codex.account_id` attribute",
    ),
    Field::dropped("result.rateLimitUpsell", "a UI banner"),
];
