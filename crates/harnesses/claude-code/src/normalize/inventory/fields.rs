//! The fields of each Claude Code record kind a normalizer reads, and what becomes of each: those
//! of 2.1.312, and those later versions add.

use scry_pipeline::Field;
use scry_schema::ClaudeCodeSpanKind;

use crate::normalize::conversation::{self, ReadEvent, ReadMetric};
use crate::normalize::tools;

/// The reason a record's `type` is dropped.
const KIND: &str = "the record's kind, which routes it";
/// The reason a UI hint is dropped.
const UI: &str = "UI state";
/// The person the sender named, on an event without a call: only a call's OTel facet holds it.
const UNCALLED_PERSON: Field = Field::dropped(
    "resource.scry.person",
    "only a call's OTel facet holds the person",
);

/// The fields of transcript kind `kind`, which the conversation normalizer reads.
pub(super) fn conversation_transcript(kind: conversation::ReadKind) -> Box<[Field]> {
    use conversation::ReadKind;
    transcript(match kind {
        ReadKind::User => USER_LINE,
        ReadKind::Assistant => ASSISTANT_LINE,
        ReadKind::ApiRequest => &[API_REQUEST],
        ReadKind::ApiRequestBlob => &[API_REQUEST_BLOB],
        ReadKind::ApiRequestShape => &[API_REQUEST_SHAPE],
        ReadKind::CostState => &[COST_STATE],
        ReadKind::CompactBoundary => &[SYSTEM, LINE_CONTEXT, SYSTEM_FORK, COMPACT_BOUNDARY],
        ReadKind::ModelFallback | ReadKind::ModelRefusalFallback => {
            &[SYSTEM, LINE_CONTEXT, SYSTEM_FORK, MODEL_FALLBACK]
        }
        ReadKind::Informational => &[SYSTEM, LINE_CONTEXT, SYSTEM_FORK, INFORMATIONAL],
        ReadKind::ApiError => &[SYSTEM, LINE_CONTEXT, SYSTEM_FORK, API_ERROR],
        ReadKind::QueuedCommand => &[ENTRY, MESSAGE_SESSION, QUEUED_COMMAND],
        ReadKind::MaxTurnsReached => &[LINE_CONTEXT, SYSTEM_FORK, MAX_TURNS_REACHED],
    })
}

/// The fields of transcript kind `kind`, which the tools normalizer reads.
pub(super) fn tools_transcript(kind: tools::ReadKind) -> Box<[Field]> {
    use tools::ReadKind;
    transcript(match kind {
        ReadKind::User => USER_LINE,
        ReadKind::Assistant => ASSISTANT_LINE,
        ReadKind::AiTitle | ReadKind::CustomTitle | ReadKind::AgentName => &[TITLE],
        ReadKind::Relocated => &[RELOCATED],
        ReadKind::WorktreeState => &[WORKTREE_STATE],
        ReadKind::PrLink => &[PR_LINK],
        ReadKind::FrameLink => &[FRAME_LINK],
        ReadKind::HookErrorDuringExecution => &[
            HOOK_ATTACHMENT,
            HOOK_CONTEXT,
            LINE_CONTEXT,
            FORK_COPY_MARK,
            HOOK_ERROR,
        ],
        ReadKind::HookSuccess | ReadKind::HookBlockingError => &[
            HOOK_ATTACHMENT,
            MESSAGE_SESSION,
            RENDERED_HOOK_CONTEXT,
            FORK_COPY_MARK,
            HOOK_OUTPUT,
            RENDERING,
        ],
        ReadKind::HookNonBlockingError | ReadKind::HookCancelled => &[
            HOOK_ATTACHMENT,
            HOOK_CONTEXT,
            LINE_CONTEXT,
            FORK_COPY_MARK,
            HOOK_OUTPUT,
        ],
        ReadKind::StopHookSummary => &[SYSTEM, LINE_CONTEXT, FORK_COPY_MARK, STOP_HOOK_SUMMARY],
    })
}

/// A `user` line's fields, which both transcript normalizers read.
const USER_LINE: &[&[Field]] = &[ENTRY, MESSAGE_SESSION, USER];
/// An `assistant` line's fields, which both transcript normalizers read.
const ASSISTANT_LINE: &[&[Field]] = &[ENTRY, MESSAGE_SESSION, ASSISTANT];

/// The fields of an attachment line of kind `kind`, whose type can render text for the model and
/// which the conversation normalizer reads alone.
pub(super) fn rendered_attachment(kind: conversation::RenderedAttachment) -> Box<[Field]> {
    use conversation::RenderedAttachment;
    transcript(match kind {
        RenderedAttachment::HookStoppedContinuation => &[
            ENTRY,
            MESSAGE_SESSION,
            HOOK_STOP,
            RENDERED_ATTACHMENT,
            RENDERING,
        ],
        _ => &[ENTRY, MESSAGE_SESSION, RENDERED_ATTACHMENT, RENDERING],
    })
}

/// A transcript line's fields: its kind's own `parts`, then the file context they don't name.
pub(super) fn transcript(parts: &[&[Field]]) -> Box<[Field]> {
    let own = parts.concat();
    let unread = FILE_CONTEXT
        .iter()
        .filter(|context| own.iter().all(|field| field.path != context.path));
    own.iter().chain(unread).copied().collect()
}

/// File context on a transcript line whose own kind doesn't read the key.
const FILE_CONTEXT: &[Field] = &[
    Field::dropped(
        "resource.claude-code.resumed",
        "the first total after a resume starts from the previous session's balance",
    ),
    Field::dropped(
        "resource.claude-code.preceding_time",
        "the last timestamp before a line with no time of its own",
    ),
    Field::dropped(
        "resource.claude-code.reply_key",
        "the last assistant reply's key on a line that writes no call",
    ),
    Field::dropped(
        "resource.claude-code.reply_line",
        "the first original line of a reply that started without a request id",
    ),
    Field::dropped(
        "resource.claude-code.message_id",
        "the message whose later blocks keep the reply's key",
    ),
    Field::dropped(
        "resource.claude-code.reused_request",
        "a request id common to separate replies",
    ),
    Field::dropped(
        "resource.claude-code.prompt_id",
        "the file's latest `promptId`, which no row of the line's kind takes its turn from",
    ),
    Field::dropped(
        "resource.claude-code.fork_copy",
        "marks a headless fork's copy of the line, which the `fork_copy` rule skips",
    ),
    Field::dropped(
        "resource.claude-code.queued_at",
        "when the file's headless run queued its prompt, by which the agent marks a fork's copies",
    ),
    Field::dropped(
        "resource.claude-code.copied_answer_at",
        "when the first answer the fork copied was written, by which its running total is told from its \
         original's (rule `carried_total`)",
    ),
];

/// The envelope of every `user` and `assistant` line, but its `MESSAGE_SESSION`.
const ENTRY: &[Field] = &[
    Field::dropped("type", KIND),
    Field::column("uuid", "core_message.native_id"),
    Field::gap(
        "logicalParentUuid",
        "core_link kind `logical_parent`: the parent across a compaction",
    ),
    Field::column("isSidechain", "core_message.claude_code_is_sidechain"),
    Field::column("agentId", "core_message.claude_code_agent_id"),
    Field::column("sessionId", "core_message.session_id"),
    Field::column("promptId", "core_message.turn_id"),
    Field::column("resource.claude-code.prompt_id", "core_message.turn_id"),
    Field::column("timestamp", "core_message.ts"),
    Field::column("version", "core_message.harness_version"),
    Field::column("forkedFrom", "core_session.parent_session_id"),
    Field::gap("sessionKind", "core_session.relation `background` for `bg`"),
    Field::gap("teamName", "core_session.team_name"),
    Field::gap("agentName", "core_session.agent_name"),
    Field::column("isApiErrorMessage", "core_message.claude_code_is_api_error"),
    Field::column("message.role", "core_message.role"),
    // Except a `thinking` block's `signature`, an opaque token no table keeps, and a
    // `tool_result` block's `content`, which its call's `core_content_tool_results.result` keeps.
    Field::column("message.content", "core_content_messages.blocks"),
    Field::column("streamCutCause", "core_message.attributes"),
    Field::dropped("isVirtual", "virtual lines are display-only"),
    // Set on the refusal line and on the prompt it refused.
    Field::gap(
        "refusedMessageId",
        "a link between a refusal and the refused response",
    ),
];

/// The tools a session's or an agent's settings allow or forbid, which later versions than
/// 2.1.325 repeat on each of its lines.
const TOOL_LIMITS: Field = Field::dropped(
    "toolLimits",
    "each request's `api-request-shape` line holds the tools it offered",
);

/// Which of web search and the connectors a session is held to once it has used one, which 2.1.358
/// repeats from its `isolation-latch` line on each later one.
const HELD_TO_WEB: Field = Field::dropped("heldToWeb", ISOLATION);
const HELD_TO_CONNECTORS: Field = Field::dropped("heldToConnectors", ISOLATION);
const ISOLATION: &str =
    "the session's isolation latch; an `api-request-shape` line holds the tools a request offered";

/// The session Claude Code opened with, on the lines a terminal session writes after a request
/// (2.1.358, run offline): after `/clear`, a reply names the cleared session here and its own in
/// `sessionId`.
const OPENED_SESSION: Field = Field::gap(
    "session_id",
    "core_session link: the session a `/clear` left",
);

/// The parent of a line's message and its session's context, on every line the conversation
/// reader writes a message for.
const MESSAGE_SESSION: &[Field] = &[
    TOOL_LIMITS,
    HELD_TO_WEB,
    HELD_TO_CONNECTORS,
    OPENED_SESSION,
    Field::column("parentUuid", "core_message.parent_event_id"),
    Field::column("cwd", "core_session.cwd"),
    Field::column("entrypoint", "core_session.entrypoint"),
    Field::column("gitBranch", "core_session.git_branch"),
    Field::gap(
        "slug",
        "core_session_event kind `slug`, the slug as its title",
    ),
    Field::dropped("userType", "always `external` in this build"),
];

/// The type of an attachment line the conversation reader writes a message for, which the
/// message's attributes keep.
const ATTACHMENT_TYPE_ATTRIBUTE: Field =
    Field::column("attachment.type", "core_message.attributes");

/// The column proposed for the Agent tool's account of its subagent's run.
const SPAWNED_SESSION_END: &str = "core_session_end of the spawned session";

/// A `user` line's own fields.
const USER: &[Field] = &[
    Field::column("isMeta", "core_turn.started_by"),
    Field::column("isCompactSummary", "core_turn.started_by"),
    Field::column("turnOrigin", "core_turn.started_by"),
    Field::column("origin", "core_message.is_injected"),
    Field::column("stackedExpansion", "core_message.is_injected"),
    Field::gap("promptSource", "core_turn attribute: `sdk` or the REPL"),
    Field::dropped("repeatsCompactSummary", "a flag on a copied summary"),
    Field::gap(
        "summarizeMetadata",
        "core_compaction attribute: the range summarized",
    ),
    Field::column(
        "toolUseResult.agentId",
        "core_tool_call_end.spawned_session_id",
    ),
    Field::column(
        "toolUseResult.resumedAgentId",
        "core_tool_call_end.spawned_session_id",
    ),
    Field::column(
        "toolUseResult.agentType",
        "core_tool_call_end.spawned_agent_type",
    ),
    Field::column("toolUseResult.runId", "core_tool_call_end.attributes"),
    Field::dropped(
        "toolUseResult",
        "a copy of the tool's result, which core_content_tool_results holds",
    ),
    // The Agent tool's own result (2.1.312): its subagent's run, which no other table holds; its
    // `content` and `handbackReport` copy the report.
    Field::gap("toolUseResult.status", SPAWNED_SESSION_END),
    Field::gap("toolUseResult.totalDurationMs", SPAWNED_SESSION_END),
    Field::gap("toolUseResult.totalTokens", SPAWNED_SESSION_END),
    Field::gap("toolUseResult.totalToolUseCount", SPAWNED_SESSION_END),
    Field::gap("toolUseResult.usage", SPAWNED_SESSION_END),
    Field::gap("toolUseResult.toolStats", SPAWNED_SESSION_END),
    Field::gap("toolUseResult.toolsUsed", SPAWNED_SESSION_END),
    Field::gap("toolUseResult.resolvedModel", SPAWNED_SESSION_END),
    Field::gap("toolUseResult.modelsUsed", SPAWNED_SESSION_END),
    Field::gap("toolUseResult.handback", SPAWNED_SESSION_END),
    Field::dropped(
        "toolResultParts[].kind",
        "divides the result's text, which core_content_tool_results holds, as Grep's `hits`",
    ),
    Field::dropped(
        "toolResultParts[].length",
        "divides the result's text, which core_content_tool_results holds",
    ),
    Field::dropped(
        "sourceToolAssistantUUID",
        "`parentUuid` and the `tool_use_id` link the result to its call",
    ),
    Field::column("toolDenialKind", "core_tool_call_end.status"),
    // A refusal after the call ran gives no status, and an interruption still cancels it (2.1.325).
    Field::column("toolDenialAfterRun", "core_tool_call_end.status"),
    Field::dropped(
        "toolDenialBeforeRun",
        "a refusal without `toolDenialAfterRun` says the call never ran",
    ),
    Field::gap(
        "toolDenialFromHost",
        "core_tool_call_decision.decision_source: the SDK host refused a remote tool",
    ),
    Field::gap(
        "holdsPersonsWords",
        "core_content_tool_results: a result that holds the person's own words, such as a \
         refusal's reason",
    ),
    Field::gap(
        "mcpCallNotReadOnly",
        "core_tool_call attribute: the MCP tool isn't marked read-only",
    ),
    Field::gap(
        "connectorFileLines",
        "core_tool_call_end attribute: file lines a connector tool delivered",
    ),
    Field::dropped("toolResultTypedCommand", UI),
    Field::gap(
        "toolDenialEndsTurn",
        "core_turn_end: a turn the denial ended",
    ),
    Field::gap(
        "toolDenialMonitorBlocked",
        "core_tool_call_decision.decision_source `classifier`",
    ),
    Field::dropped("toolDenialUnanswered", UI),
    Field::gap(
        "userFeedback",
        "core_content_tool_results: the person's reason",
    ),
    Field::dropped("toolResultRemedy", UI),
    Field::gap(
        "permissionDecision",
        "core_tool_call_decision.permission_decision",
    ),
    Field::gap(
        "permissionMode",
        "core_turn attribute: the mode the person prompted in",
    ),
    Field::gap("sandboxViolations", "core_tool_call_end attribute"),
    Field::gap("sandboxed", "core_tool_call_end attribute"),
    Field::dropped("mcpMeta", "the MCP server's `_meta` echo"),
    Field::gap(
        "interruptedMessageId",
        "core_turn_end of the interrupt, linked to the cut message",
    ),
    Field::gap(
        "interruptedByShutdown",
        "core_turn_end status cancelled, reason `shutdown`",
    ),
    Field::gap(
        "invokedSkill",
        "core_turn attribute: the skill the person invoked",
    ),
    Field::gap(
        "mcpSkill",
        "core_turn attribute: the skill the person invoked",
    ),
    Field::gap("toolEndsTurn", "core_turn_end: a turn the tool ended"),
    Field::dropped("turnPosition", "follows from the turns' order"),
    Field::gap(
        "summarizedTurnPromptUuids",
        "core_compaction attribute: the prompts a summary summarized",
    ),
    Field::gap(
        "turnAttributionKey",
        "core_turn attribute: the key Claude Code attributes the turn to",
    ),
    Field::gap(
        "wakeupSource",
        "core_turn attribute: what woke a scheduled turn",
    ),
    Field::gap(
        "sourceToolUseID",
        "core_message link to the tool call whose output the line carries",
    ),
    Field::dropped(
        "joinedNoticeLengths",
        "how to split the notices joined into the prompt's text, which `message.content` holds",
    ),
    Field::dropped(
        "joinedNoticeOwn",
        "how to split the notices joined into the prompt's text, which `message.content` holds",
    ),
    Field::dropped(
        "joinedNoticeRunIds",
        "the ids of background runs, which no row names",
    ),
    Field::dropped(
        "queueSkipAttachments",
        "how Claude Code queued the prompt; `turnOrigin` says who started the turn",
    ),
    Field::dropped(
        "queueSkipSlashCommands",
        "how Claude Code queued the prompt; `turnOrigin` says who started the turn",
    ),
    Field::dropped(
        "queueTranscriptOnly",
        "how Claude Code queued the prompt; `turnOrigin` says who started the turn",
    ),
    Field::dropped(
        "mergedSendUuids",
        "the ids of queued prompts sent as this one, which no row names",
    ),
    Field::dropped("imagePasteIds", UI),
    Field::dropped("promptShellHandOff", UI),
    Field::dropped("ephemeral", UI),
    Field::dropped("turnCompanion", UI),
    Field::dropped("usageLimitNote", UI),
    Field::dropped("replacesSpan", UI),
    Field::column("isVisibleInTranscriptOnly", "core_message.is_injected"),
    Field::dropped("modelOnlyText", "classifier plumbing"),
    Field::dropped("classifierMetaLines", "classifier plumbing"),
    Field::dropped("classifierBoundary", "classifier plumbing"),
    Field::dropped("serverClassifierContext", "classifier plumbing"),
    Field::dropped("hostClassifierContext", "classifier plumbing"),
    // Fields 2.1.346 and 2.1.357 write, read from their lines.
    Field::dropped("toolResultScreened", "classifier plumbing"),
    Field::dropped(
        "turnPromptId",
        "a copy of `promptId`, but a prompt a headless fork copied keeps its original's",
    ),
    Field::dropped(
        "ownNote",
        "marks a note Claude Code wrote itself, which `isMeta` holds",
    ),
    Field::gap("sentAtMs", "core_turn attribute: when the prompt was sent"),
    Field::gap("rowSource", ROW_SOURCE),
    Field::gap(
        "brief",
        "core_message attribute of a subagent's prompt, `asked` or `other`",
    ),
    Field::gap(
        "interruptedByCancel",
        "core_turn_end status cancelled, reason `cancel`",
    ),
    Field::gap(
        "toolCallEnded",
        "core_tool_call_end attribute: why the call ended with no result of its own",
    ),
    Field::gap(
        "toolResultFileRefusal",
        "core_tool_call_end attribute: why a file tool refused the file",
    ),
    Field::gap(
        "toolResultWriteKind",
        "core_tool_call_end attribute: `create` for a write that made the file",
    ),
    // Fields 2.1.358 writes; 2.1.346 writes the two `hookText` fields too.
    Field::gap("hookText", "core_message attribute: a hook wrote the text"),
    Field::dropped(
        "hookTextLead",
        "the fixed words Claude Code puts before a hook's text for the model",
    ),
    Field::dropped(
        "hookFeedback",
        "the hook event that sent Claude back, whose run core_hook_run holds, and where the \
         hook's words start",
    ),
    Field::column("promptStopEndsTurn", "core_turn_end.status"),
    Field::gap(
        "executedInput",
        "core_tool_call attribute: what changed the call's input before it ran",
    ),
    Field::gap(
        "toolInputInvalid",
        "core_tool_call_end attribute: the input didn't match the tool's schema",
    ),
    Field::gap(
        "toolDenialByPerson",
        "core_tool_call_decision.decision_source: a person refused the call",
    ),
    Field::dropped(
        "toolRefusal",
        "Claude Code's fixed words in a refusal, whose text core_content_tool_results holds",
    ),
    Field::gap(
        "feedbackTyped",
        "core_content_tool_results: the person typed the reason",
    ),
    Field::gap(
        "refusalRetry",
        "core_message attribute: Claude Code's retry of a refused reply",
    ),
    Field::gap(
        "textAuthors",
        "core_message attribute: who wrote each part of the prompt's text",
    ),
    Field::dropped(
        "planContent",
        "a copy of the approved plan, which `message.content` holds",
    ),
    Field::dropped(
        "planFeedback",
        "a copy of the person's words on the plan, which `message.content` holds",
    ),
    Field::dropped(
        "spokenOnCall",
        "the ids of the voice call's lines whose words the prompt holds",
    ),
];

/// The attribute proposed for who wrote a prompt's line.
const ROW_SOURCE: &str = "core_message attribute: `harness`, `hook`, `local` or `recorded`";

/// A background task notification's `usage` (2.1.312).
const TASK_TOTALS: &str =
    "a background task's totals, which its agents' own calls and tool runs hold";
/// What a relay that delivered a queued prompt records about it (2.1.312).
const RELAY_MARK: &str =
    "how a Slack, email or projects relay delivered the prompt, which no column holds";
/// How Claude Code frames or places a queued prompt for the model (2.1.312).
const PROMPT_FRAMING: &str =
    "how Claude Code frames or places the prompt for the model, whose text `rendered` holds";

/// A `queued_command` attachment line's own fields: the prompt queued, which its message holds.
/// 2.1.312 writes one for a queued prompt, whose batches it marks, for an inbox message and for a
/// person's turn forwarded to an agent. 2.1.325 also writes one for a handback report a compaction
/// carries over.
const QUEUED_COMMAND: &[Field] = &[
    ATTACHMENT_TYPE_ATTRIBUTE,
    Field::column("attachment.prompt", "core_content_messages.blocks"),
    Field::dropped(
        "attachment.source_uuid",
        "the id of the user message Claude Code builds from the attachment at send time, which \
         a mid-turn `user_prompt` event's message, when Claude Code sends one, holds as \
         `native_id` (2.1.325 sends it as `message.uuid`)",
    ),
    Field::dropped(
        "attachment.carriedByCompaction",
        "marks a carried copy, which `carried_handback` skips",
    ),
    Field::gap(
        "attachment.typedByPerson",
        "core_message.is_injected: a person typed the prompt",
    ),
    Field::gap(
        "attachment.textNotTyped",
        "core_message.is_injected: text the person didn't type",
    ),
    Field::gap(
        "attachment.savedFiles",
        "core_message attribute: files saved from the prompt",
    ),
    Field::dropped("attachment.inlinedImageNames", UI),
    Field::dropped("attachment.imageFileUuids", UI),
    Field::dropped("attachment.widgetViews", UI),
    Field::dropped("attachment.widgetViewsMore", UI),
    Field::dropped("attachment.fromConnector", RELAY_MARK),
    Field::dropped("attachment.hostsOwnTurn", PROMPT_FRAMING),
    Field::dropped("attachment.delivery_id", "queue bookkeeping"),
    Field::dropped(
        "attachment.timestamp",
        "when the person queued it; the line's `timestamp` is when the model got it",
    ),
    // Who queued it, which says whether a person did (2.1.312).
    Field::column("attachment.origin", "core_message.is_injected"),
    Field::column("attachment.commandMode", "core_message.is_injected"),
    Field::column("attachment.isMeta", "core_message.is_injected"),
    Field::dropped("attachment.imagePasteIds", UI),
    Field::dropped("attachment.inlinedImagePaths", UI),
    Field::dropped(
        "attachment.fileAttachments",
        "files the prompt names, which its content holds",
    ),
    Field::dropped("attachment.promptRewritten", UI),
    Field::dropped(
        "attachment.runId",
        "the id of a background run, which no row names",
    ),
    Field::dropped(
        "attachment.reminderId",
        "a random id Claude Code collapses a forwarded, peer or coordinator turn's repeated \
         reminders by (2.1.312), which names nothing scry keys",
    ),
    Field::dropped("attachment.usage.totalTokens", TASK_TOTALS),
    Field::dropped("attachment.usage.toolUses", TASK_TOTALS),
    Field::dropped("attachment.usage.durationMs", TASK_TOTALS),
    Field::dropped(
        "attachment.taskDelivery",
        "the background task whose output the prompt delivers, which no row names",
    ),
    Field::dropped(
        "attachment.toolsUsedDelta",
        "the tools the sender used, which Claude Code lists beside the prompt for the model; no \
         column holds them",
    ),
    Field::dropped(
        "attachment.inputSource",
        "where the prompt came in, which Claude Code reports as a turn's `promptSource`; the \
         line starts no turn",
    ),
    Field::gap(
        "attachment.forwardedIntent.lineage",
        "core_link from a forwarded turn to the person's line it copies",
    ),
    Field::dropped(
        "attachment.forwardedIntent.source",
        "whose turn was forwarded, which the person's own line records",
    ),
    Field::dropped(
        "attachment.batchedRelayPrompts",
        "the prompts of a batch Claude Code renders as one, each of which its own line's \
         `attachment.prompt` holds",
    ),
    Field::dropped(
        "attachment.renderedByBatchHead",
        "a prompt its batch's first line renders, which its own `attachment.prompt` holds",
    ),
    Field::dropped("attachment.verifiedSlackHumanTurn", RELAY_MARK),
    Field::dropped("attachment.projectsUserTurn", RELAY_MARK),
    Field::dropped("attachment.emailSenderTurn", RELAY_MARK),
    Field::dropped("attachment.hearthRelayRows", RELAY_MARK),
    Field::dropped("attachment.hearthRelayThreadTs", RELAY_MARK),
    Field::dropped("attachment.hearthRelayMessageIds", RELAY_MARK),
    Field::dropped("attachment.sendMessageToolAbsent", PROMPT_FRAMING),
    Field::dropped("attachment.humanTurn", PROMPT_FRAMING),
    Field::dropped("attachment.besideToolResults", PROMPT_FRAMING),
    Field::dropped("placement", PROMPT_FRAMING),
    Field::gap("attachment.rowSource", ROW_SOURCE),
    Field::dropped(
        "rendered",
        "the prompt inside Claude Code's mid-turn wrapper (2.1.312), which adds nothing \
         `attachment.prompt` doesn't name",
    ),
    Field::dropped(
        "renderedInHumanTurn",
        "the prompt as the model gets it in a person's turn, which `attachment.prompt` holds",
    ),
    Field::dropped(
        "renderedRole",
        "the role the wrapped prompt went to the model in: `system`, or `user` for a relayed or \
         forwarded prompt; the message holds the prompt itself, in the user role",
    ),
];

/// A rendered attachment line's own fields, but its rendering's (2.1.312).
const RENDERED_ATTACHMENT: &[Field] = &[
    ATTACHMENT_TYPE_ATTRIBUTE,
    Field::dropped(
        "attachment",
        "the data Claude Code renders from, whose text for the model `rendered` holds",
    ),
    Field::dropped(
        "renderedBesideToolResult",
        "where in the request Claude Code places the text",
    ),
];

/// A `hook_stopped_continuation` attachment's event, which tells a hook that ended the turn from
/// one that ran after the turn's reply.
const HOOK_STOP: &[Field] = &[
    Field::column("attachment.hookEvent", "core_turn_end.status"),
    Field::gap(
        "attachment.toolUseID",
        "core_hook_run of a `PostToolUse` hook that ended its turn, which no other record reports",
    ),
];

/// The text an attachment line's type rendered for the model, and the role it went in (2.1.312).
const RENDERING: &[Field] = &[
    Field::column("rendered", "core_content_messages.blocks"),
    Field::column("renderedRole", "core_message.role"),
];

/// An `assistant` line's own fields.
const ASSISTANT: &[Field] = &[
    Field::dropped(
        "message.id",
        "one id per response; `requestId` keys the call",
    ),
    Field::dropped("message.type", "always `message`"),
    Field::column("message.model", "core_llm_call.served_model"),
    Field::column(
        "message.stop_reason",
        "core_claude_code_llm_call_end.stop_reason",
    ),
    Field::dropped(
        "message.stop_sequence",
        "set only when the API stops on a sequence, which Claude Code never asks for",
    ),
    Field::gap(
        "message.stop_details",
        "core_claude_code_llm_call_end attribute: the refusal category",
    ),
    Field::gap(
        "message.input_transformations",
        "core_claude_code_llm_call_end attribute: the changes the API made to the request",
    ),
    Field::gap(
        "message.context_management",
        "core_claude_code_llm_call_end attribute: the tool uses the server cleared",
    ),
    Field::dropped("message.container", "null in this build"),
    Field::dropped("message.diagnostics", "null in this build"),
    Field::column("message.usage.input_tokens", "core_llm_call.input_uncached"),
    Field::column(
        "message.usage.cache_read_input_tokens",
        "core_llm_call.cache_read",
    ),
    Field::column(
        "message.usage.cache_creation_input_tokens",
        "core_llm_call.cache_write_5m",
    ),
    Field::column(
        "message.usage.cache_creation.ephemeral_5m_input_tokens",
        "core_llm_call.cache_write_5m",
    ),
    Field::column(
        "message.usage.cache_creation.ephemeral_1h_input_tokens",
        "core_llm_call.cache_write_1h",
    ),
    Field::column("message.usage.output_tokens", "core_llm_call.output"),
    Field::column("message.usage.service_tier", "core_llm_call.service_tier"),
    Field::column(
        "message.usage.inference_geo",
        "core_llm_call.claude_code_inference_geo",
    ),
    Field::column("message.usage.speed", "core_llm_call.speed"),
    // An empty list marks a cut response; each element is one of the call's iterations, its
    // index the row's `iteration`.
    Field::column(
        "message.usage.iterations",
        "core_claude_code_llm_call_iteration.iteration",
    ),
    Field::column(
        "message.usage.iterations[].input_tokens",
        "core_claude_code_llm_call_iteration.input_uncached",
    ),
    Field::column(
        "message.usage.iterations[].cache_read_input_tokens",
        "core_claude_code_llm_call_iteration.cache_read",
    ),
    Field::column(
        "message.usage.iterations[].cache_creation_input_tokens",
        "core_claude_code_llm_call_iteration.cache_write_5m",
    ),
    Field::column(
        "message.usage.iterations[].cache_creation.ephemeral_5m_input_tokens",
        "core_claude_code_llm_call_iteration.cache_write_5m",
    ),
    Field::column(
        "message.usage.iterations[].cache_creation.ephemeral_1h_input_tokens",
        "core_claude_code_llm_call_iteration.cache_write_1h",
    ),
    Field::column(
        "message.usage.iterations[].output_tokens",
        "core_claude_code_llm_call_iteration.output",
    ),
    Field::column(
        "message.usage.iterations[].model",
        "core_claude_code_llm_call_iteration.model",
    ),
    // `message`, `fallback_message`, `advisor_message` or `compaction`.
    Field::gap(
        "message.usage.iterations[].type",
        "core_claude_code_llm_call_iteration.kind",
    ),
    Field::gap(
        "message.usage.server_tool_use",
        "core_llm_call.server_tool_web_search, server_tool_web_fetch",
    ),
    Field::gap(
        "message.usage.fallback_credit",
        "core_llm_call attribute: a fallback credit paid",
    ),
    Field::column(
        "message.usage.output_tokens_details.thinking_tokens",
        "core_llm_call.output_reasoning",
    ),
    Field::column("requestId", "core_llm_call.request_id"),
    Field::column("resource.claude-code.reply_key", "core_llm_call.request_id"),
    // A fetch hook's change to the request moves the ref (2.1.325).
    Field::column("requestRef", "core_llm_call.claude_code_api_request_id"),
    Field::column(
        "requestHookChanged.record",
        "core_llm_call.claude_code_api_request_id",
    ),
    Field::dropped(
        "requestHookChanged.what",
        "which parts of the request a fetch hook changed, which no column holds",
    ),
    Field::gap(
        "requestNotRecorded",
        "core_llm_call attribute: the call's request has no `api-request` line",
    ),
    // A queued fork's copy also names the fork's parent.
    Field::column("requestSessionId", "core_llm_call.session_id"),
    Field::column("requestedModel", "core_llm_call.requested_model"),
    Field::gap(
        "promptCacheRequested",
        "core_llm_call attribute: the cache lifetime asked for, `5m`, `1h` or `off`",
    ),
    Field::gap(
        "toolInputStreamMs",
        "core_llm_call attribute: how long the tool input streamed",
    ),
    Field::gap(
        "madeBy",
        "core_message attribute: who wrote the line, `model`, `input` or `other` (an imported \
         line)",
    ),
    Field::dropped("serverClassifierContextWithheld", "classifier plumbing"),
    Field::dropped("serverClassifierRequest", "classifier plumbing"),
    Field::dropped(
        "staysIfReplyIsCut",
        "whether Claude Code keeps the line when the rest of the reply is cut",
    ),
    Field::dropped("namesPlanFile", UI),
    Field::dropped(
        "apiBlockIndex",
        "`blocks` holds the order of a response's blocks",
    ),
    Field::column("attributionAgent", "core_llm_call.claude_code_agent_name"),
    Field::gap("attributionSkill", "core_llm_call.claude_code_skill_name"),
    Field::gap("attributionPlugin", "core_llm_call.claude_code_plugin_name"),
    Field::gap(
        "attributionMcpServer",
        "core_llm_call.claude_code_mcp_server_name",
    ),
    Field::gap(
        "attributionMcpTool",
        "core_llm_call.claude_code_mcp_tool_name",
    ),
    Field::column("effort", "core_llm_call.reasoning_effort"),
    Field::gap(
        "perTurnEffort",
        "core_turn attribute: the turn's own effort, when it differs from `effort`",
    ),
    Field::gap("perTurnTiming", "shape not resolved"),
    Field::gap("thinkingDurationMs", "core_llm_call.thinking_duration_ms"),
    Field::gap(
        "thinkingDisplay",
        "core_llm_call attribute: how the response's thinking shows",
    ),
    Field::gap(
        "advisorModel",
        "core_llm_call attribute: the advisor model consulted",
    ),
    Field::gap(
        "isAbortedMidStream",
        "core_claude_code_llm_call_end attribute: an abort cut the response",
    ),
    Field::dropped(
        "batchToolUses",
        "a wire copy of `tool_use` inputs `blocks` holds",
    ),
    Field::dropped(
        "wireToolInputs",
        "a wire copy of `tool_use` inputs `blocks` holds",
    ),
    Field::dropped(
        "wireIngestContext",
        "a wire copy of `tool_use` inputs `blocks` holds",
    ),
    Field::column("error", "core_error.class"),
    Field::column("apiErrorStatus", "core_error.http_status"),
    Field::column("apiErrorCode", "core_error.api_error_code"),
    Field::dropped("apiError", "the message text the content holds"),
    Field::dropped("apiErrorParams", "the message text the content holds"),
    Field::gap("apiErrorType", "core_error attribute: the API's error type"),
    Field::dropped(
        "failedResponseHadNoToolCall",
        "the failed response's content shows it",
    ),
    // Read when the class is the catch-all `unknown`.
    Field::column("errorDetails", "core_content_errors.message_template"),
    Field::column("apiErrorIsTransient", "core_error.is_retryable"),
    Field::gap(
        "quotaLimits",
        "core_quota_sample rows, source `api_error`; shape not resolved",
    ),
    Field::gap("truncatedAfterOutput", "core_error attribute"),
];

/// An `api-request` line: one request attempt.
const API_REQUEST: &[Field] = &[
    Field::dropped("type", KIND),
    Field::column("id", "core_claude_code_api_request.event_id"),
    Field::column("sessionId", "core_claude_code_api_request.session_id"),
    Field::column("agentId", "core_claude_code_api_request.agent_id"),
    Field::column("isSidechain", "core_claude_code_api_request.agent_id"),
    Field::column("timestamp", "core_claude_code_api_request.ts"),
    Field::column("querySource", "core_claude_code_api_request.query_source"),
    Field::column(
        "requestDigest",
        "core_claude_code_api_request.request_digest",
    ),
    Field::gap("cut", "core_claude_code_api_request attribute"),
    Field::gap(
        "cutRequestDigest",
        "core_claude_code_api_request.request_digest",
    ),
    Field::column(
        "params.speed",
        "core_claude_code_api_request.requested_speed",
    ),
    Field::gap(
        "params.model",
        "core_claude_code_api_request.requested_model",
    ),
    Field::gap(
        "params.output_config.effort",
        "core_claude_code_api_request.requested_effort",
    ),
    Field::column("params", "core_content_claude_code_requests.params"),
    Field::column("version", "core_claude_code_api_request.harness_version"),
    Field::column("shapeHash", "core_claude_code_api_request.shape_hash"),
    Field::column("base", "core_claude_code_api_request.base"),
    Field::column("keep", "core_claude_code_api_request.keep"),
    Field::column("tail", "core_claude_code_api_request.tail"),
    Field::column(
        "cacheControl",
        "core_content_claude_code_requests.cache_control",
    ),
    Field::column("withheld", "core_claude_code_api_request.withheld"),
    Field::dropped(
        "echoWireToolInputs",
        "how Claude Code sends tool inputs back, whose text the request's messages hold",
    ),
    Field::gap(
        "thread",
        "core_claude_code_api_request attribute: the stored thread the request created or \
         continued, and after which message",
    ),
];

/// An `api-request-blob` line: one message a request's tail names.
const API_REQUEST_BLOB: &[Field] = &[
    Field::dropped("type", KIND),
    Field::column(
        "sessionId",
        "core_content_claude_code_request_parts.session_id",
    ),
    Field::column(
        "agentId",
        "core_content_claude_code_request_parts.session_id",
    ),
    Field::column(
        "isSidechain",
        "core_content_claude_code_request_parts.session_id",
    ),
    Field::column("hash", "core_claude_code_request_part.hash"),
    Field::column("message", "core_content_claude_code_request_parts.body"),
];

/// A `cost-state` line: the session's running total, by model.
const COST_STATE: &[Field] = &[
    Field::dropped("type", KIND),
    Field::column("sessionId", "core_session_metric.session_id"),
    Field::column("startTime", "core_session_metric.series_start"),
    Field::keyed("modelUsage"),
    Field::column("modelUsage.*.inputTokens", "core_session_metric.value"),
    Field::column("modelUsage.*.outputTokens", "core_session_metric.value"),
    Field::column(
        "modelUsage.*.cacheReadInputTokens",
        "core_session_metric.value",
    ),
    Field::column(
        "modelUsage.*.cacheCreationInputTokens",
        "core_session_metric.value",
    ),
    Field::column(
        "modelUsage.*.cacheCreationEphemeral1hInputTokens",
        "core_session_metric.value",
    ),
    Field::dropped(
        "modelUsage.*.cacheCreationEphemeral5mInputTokens",
        "the rest of `cacheCreationInputTokens`",
    ),
    Field::dropped(
        "modelUsage.*.thinkingTokens",
        "a part of `outputTokens`, which each listed call states for itself",
    ),
    Field::dropped(
        "modelUsage.*.webSearchRequests",
        "a count of searches, which the price list doesn't price",
    ),
    Field::dropped("modelUsage.*.costUSD", OWN_COST),
    Field::dropped("totalCostUSD", OWN_COST),
    Field::dropped(
        "hasUnknownModelCost",
        "about Claude Code's own estimate, which no column holds",
    ),
    Field::dropped("totalAPIDuration", SUMMED_ROWS),
    Field::dropped("totalAPIDurationWithoutRetries", SUMMED_ROWS),
    Field::dropped("totalDuration", SUMMED_ROWS),
    Field::dropped("totalToolDuration", SUMMED_ROWS),
    Field::dropped("totalLinesAdded", SUMMED_ROWS),
    Field::dropped("totalLinesRemoved", SUMMED_ROWS),
];
/// Why a running total's cost is dropped.
const OWN_COST: &str = "Claude Code's own estimate, where scry prices the tokens itself";
/// Why a running total's other sums are dropped.
const SUMMED_ROWS: &str = "a sum of what the session's own rows state one by one";

/// An `api-request-shape` line: a request's system prompt and tools.
const API_REQUEST_SHAPE: &[Field] = &[
    Field::dropped("type", KIND),
    Field::column(
        "sessionId",
        "core_content_claude_code_request_parts.session_id",
    ),
    Field::column(
        "agentId",
        "core_content_claude_code_request_parts.session_id",
    ),
    Field::column(
        "isSidechain",
        "core_content_claude_code_request_parts.session_id",
    ),
    Field::column("timestamp", "core_content_claude_code_request_parts.ts"),
    Field::column(
        "version",
        "core_content_claude_code_request_parts.harness_version",
    ),
    Field::column("shapeHash", "core_claude_code_request_part.hash"),
    Field::column("shape", "core_content_claude_code_request_parts.body"),
];

/// What every `system` line carries whatever row its subtype writes, but its `forkedFrom`, which
/// each reader declares, and its `LINE_CONTEXT`.
const SYSTEM: &[Field] = &[
    Field::dropped("type", KIND),
    Field::dropped("subtype", KIND),
    Field::gap(
        "logicalParentUuid",
        "core_link kind `logical_parent`: the parent across a compaction",
    ),
    Field::gap(
        "gitBranch",
        "core_session_event kind `git_branch` from system lines",
    ),
    Field::dropped("isMeta", "a notice's display flag"),
    Field::dropped("level", "a notice's display level"),
];

/// The session context a `system` line, or a hook attachment line of a type that never renders
/// text for the model, carries, which no row of the line takes.
const LINE_CONTEXT: &[Field] = &[
    TOOL_LIMITS,
    HELD_TO_WEB,
    HELD_TO_CONNECTORS,
    OPENED_SESSION,
    Field::dropped(
        "cwd",
        "the session's `user` and `assistant` lines write its row",
    ),
    Field::dropped(
        "entrypoint",
        "the session's `user` and `assistant` lines write its row",
    ),
    Field::gap(
        "slug",
        "core_session_event kind `slug`, the slug as its title",
    ),
    Field::dropped("userType", "always `external` in this build"),
];

/// A `system` line's `forkedFrom` in the conversation reader, where a fork's copy writes only the
/// fork's session row.
const SYSTEM_FORK: &[Field] = &[Field::column(
    "forkedFrom",
    "core_session.parent_session_id",
)];

/// A `forkedFrom` in a reader that writes nothing from a fork's copy.
const FORK_COPY_MARK: &[Field] = &[Field::dropped(
    "forkedFrom",
    "marks a forked session's copy of the line, which the `fork_copy` rule skips",
)];

/// A `compact_boundary` line's own fields: its compaction row.
const COMPACT_BOUNDARY: &[Field] = &[
    Field::column("uuid", "core_compaction.event_id"),
    Field::gap(
        "parentUuid",
        "core_compaction.parent_event_id: the line the boundary follows",
    ),
    Field::column("isSidechain", "core_compaction.session_id"),
    Field::column("agentId", "core_compaction.session_id"),
    Field::column("sessionId", "core_compaction.session_id"),
    Field::column("promptId", "core_compaction.turn_id"),
    Field::column("resource.claude-code.prompt_id", "core_compaction.turn_id"),
    Field::column("timestamp", "core_compaction.end_time"),
    Field::column("version", "core_compaction.harness_version"),
    Field::column("compactMetadata.trigger", "core_compaction.trigger"),
    Field::column("compactMetadata.preTokens", "core_compaction.tokens_before"),
    Field::column("compactMetadata.postTokens", "core_compaction.tokens_after"),
    Field::column("compactMetadata.durationMs", "core_compaction.start_time"),
    Field::gap(
        "compactMetadata.messagesSummarized",
        "core_compaction attribute",
    ),
    Field::gap("compactMetadata.precomputed", "core_compaction attribute"),
    Field::dropped("compactMetadata", "segment bookkeeping"),
    Field::dropped("content", "the boundary's display text"),
];

/// A `model_fallback` or `model_refusal_fallback` line's own fields: its fallback row.
const MODEL_FALLBACK: &[Field] = &[
    Field::column("uuid", "core_claude_code_model_fallback.event_id"),
    Field::gap(
        "parentUuid",
        "core_claude_code_model_fallback attribute: the line the fallback follows",
    ),
    Field::column("isSidechain", "core_claude_code_model_fallback.session_id"),
    Field::column("agentId", "core_claude_code_model_fallback.session_id"),
    Field::column("sessionId", "core_claude_code_model_fallback.session_id"),
    Field::column("promptId", "core_claude_code_model_fallback.turn_id"),
    Field::column(
        "resource.claude-code.prompt_id",
        "core_claude_code_model_fallback.turn_id",
    ),
    Field::column("timestamp", "core_claude_code_model_fallback.ts"),
    Field::column("version", "core_claude_code_model_fallback.harness_version"),
    Field::column(
        "originalModel",
        "core_claude_code_model_fallback.original_model",
    ),
    Field::column(
        "fallbackModel",
        "core_claude_code_model_fallback.fallback_model",
    ),
    Field::column("scope", "core_claude_code_model_fallback.scope"),
    Field::gap("trigger", "core_claude_code_model_fallback.trigger"),
    Field::gap("requestId", "core_claude_code_model_fallback.request_id"),
    Field::gap(
        "apiRefusalCategory",
        "core_claude_code_model_fallback attribute",
    ),
    Field::gap("direction", "core_claude_code_model_fallback attribute"),
    // A `model_refusal_fallback` line's own fields (2.1.312; 2.1.325 adds
    // `apiRefusalCyberVerification`).
    Field::gap(
        "apiRefusalExplanation",
        "core_claude_code_model_fallback attribute",
    ),
    Field::gap(
        "apiRefusalCyberVerification",
        "core_claude_code_model_fallback attribute",
    ),
    Field::gap(
        "sawCyberRefusal",
        "core_claude_code_model_fallback attribute",
    ),
    Field::gap(
        "provisional",
        "core_claude_code_model_fallback attribute: a fallback the next response can undo",
    ),
    Field::gap(
        "refusedUserMessageUuid",
        "a link between a refusal and the refused prompt",
    ),
    Field::gap(
        "retractedMessageUuids",
        "a link between a refusal and the responses it retracted",
    ),
    Field::dropped("content", "the fallback's display text"),
];

/// An `informational` line's own fields: its system message.
const INFORMATIONAL: &[Field] = &[
    Field::column("uuid", "core_message.native_id"),
    Field::column("parentUuid", "core_message.parent_event_id"),
    Field::column("isSidechain", "core_message.claude_code_is_sidechain"),
    Field::column("agentId", "core_message.claude_code_agent_id"),
    Field::column("sessionId", "core_message.session_id"),
    Field::column("promptId", "core_message.turn_id"),
    Field::column("resource.claude-code.prompt_id", "core_message.turn_id"),
    Field::column("timestamp", "core_message.ts"),
    Field::column("version", "core_message.harness_version"),
    Field::column("content", "core_content_messages.text"),
    // A prompt a `UserPromptSubmit` hook blocked or halted (2.1.358, run offline), which no `user`
    // line holds.
    Field::gap(
        "promptSubmitEnding",
        "core_turn_end: a prompt a hook stopped, and its reason",
    ),
    Field::dropped(
        "preventContinuation",
        "a stop, which `promptSubmitEnding` describes",
    ),
    Field::dropped(
        "promptHookNotice",
        "where the notice's text holds the hook's reason and the prompt",
    ),
];

/// A `max_turns_reached` attachment line's own fields (2.1.358, run offline): the end of a run that
/// `--max-turns` stopped.
const MAX_TURNS_REACHED: &[Field] = &[
    Field::dropped("type", KIND),
    Field::dropped("attachment.type", KIND),
    Field::column("uuid", "core_turn_end.event_id"),
    Field::dropped("parentUuid", "the line the end follows, not its step"),
    Field::column("isSidechain", "core_turn_end.session_id"),
    Field::column("agentId", "core_turn_end.session_id"),
    Field::column("sessionId", "core_turn_end.session_id"),
    Field::column("promptId", "core_turn_end.turn_id"),
    Field::column("resource.claude-code.prompt_id", "core_turn_end.turn_id"),
    Field::column("timestamp", "core_turn_end.end_time"),
    Field::column("version", "core_turn_end.harness_version"),
    Field::gap(
        "gitBranch",
        "core_session_event kind `git_branch` from attachment lines",
    ),
    Field::gap(
        "attachment.maxTurns",
        "core_turn_end attribute: the limit that ended the turn",
    ),
    Field::dropped("attachment.turnCount", "the count that passed `maxTurns`"),
    Field::dropped("attachment.exitCommitted", "how the process exits"),
];

/// An `api_error` line's own fields: a failed try's error row. Claude Code 2.1.312 writes the line
/// for a retry of a request or a connection, and repeats it while a retry waits.
const API_ERROR: &[Field] = &[
    Field::column("uuid", "core_error.event_id"),
    Field::dropped(
        "parentUuid",
        "an error row has no parent; its turn places it",
    ),
    Field::column("isSidechain", "core_error.session_id"),
    Field::column("agentId", "core_error.claude_code_agent_id"),
    Field::column("sessionId", "core_error.session_id"),
    Field::column("promptId", "core_error.turn_id"),
    Field::column("resource.claude-code.prompt_id", "core_error.turn_id"),
    Field::column("timestamp", "core_error.ts"),
    Field::column("version", "core_error.harness_version"),
    Field::column("error.status", "core_error.http_status"),
    Field::column("error.message", "core_content_errors.message_template"),
    Field::column("error.requestId", "core_error.event_id"),
    Field::dropped(
        "error.formatted",
        "the message as Claude Code shows it, which `error.message` holds",
    ),
    Field::gap(
        "error.connection",
        "core_error.class for a try that got no response: the connection failure",
    ),
    Field::dropped(
        "error.isNetworkDown",
        "a display hint; `error.connection` holds the failure",
    ),
    Field::gap(
        "error.rateLimits",
        "core_quota_sample: the limit a retried 429 hit, and when it resets",
    ),
    Field::dropped(
        "error.noResponse",
        "the wait Claude Code shows while no response comes; `retryInMs` holds the next one",
    ),
    Field::dropped(
        "error.isCloudCredentialError",
        "a hint to sign in to the cloud provider again",
    ),
    Field::column("retryAttempt", "core_error.attributes"),
    Field::column("maxRetries", "core_error.attributes"),
    Field::column("retryInMs", "core_error.attributes"),
    Field::column("source", "core_error.attributes"),
];

/// An `ai-title`, `custom-title` or `agent-name` line.
const TITLE: &[Field] = &[
    Field::dropped("type", KIND),
    Field::column("sessionId", "core_session_event.session_id"),
    Field::column("aiTitle", "core_session_event.title"),
    Field::column("customTitle", "core_session_event.title"),
    Field::column("agentName", "core_session_event.title"),
    Field::column("timestamp", "core_session_event.ts"),
    Field::dropped("uuid", "a random id nothing joins on"),
];

/// A `relocated` line (2.1.312).
const RELOCATED: &[Field] = &[
    Field::dropped("type", KIND),
    Field::column("sessionId", "core_session_event.session_id"),
    Field::column("relocatedCwd", "core_session_event.title"),
];

/// A `worktree-state` line (2.1.312).
const WORKTREE_STATE: &[Field] = &[
    Field::dropped("type", KIND),
    Field::column("sessionId", "core_session_event.session_id"),
    Field::column("worktreeSession.worktreePath", "core_session_event.title"),
    Field::column(
        "worktreeSession.worktreeName",
        "core_session_event.attributes",
    ),
    Field::column(
        "worktreeSession.worktreeBranch",
        "core_session_event.attributes",
    ),
    Field::column(
        "worktreeSession.originalCwd",
        "core_session_event.attributes",
    ),
    Field::column(
        "worktreeSession.preEnterOriginalCwd",
        "core_session_event.attributes",
    ),
    Field::column(
        "worktreeSession.originalBranch",
        "core_session_event.attributes",
    ),
    Field::column(
        "worktreeSession.originalHeadCommit",
        "core_session_event.attributes",
    ),
    Field::column("worktreeSession.sessionId", "core_session_event.attributes"),
    Field::column(
        "worktreeSession.tmuxSessionName",
        "core_session_event.attributes",
    ),
    Field::column("worktreeSession.hookBased", "core_session_event.attributes"),
    Field::column(
        "worktreeSession.enteredExisting",
        "core_session_event.attributes",
    ),
    Field::column(
        "worktreeSession.madeElsewhere",
        "core_session_event.attributes",
    ),
    Field::dropped(
        "worktreeSession.extensionRoot",
        "the folder the worktree was entered from, as `originalCwd`",
    ),
];

/// A hook result attachment line: one run of a hook command, but its context (`HOOK_CONTEXT`, or
/// `MESSAGE_SESSION` and `RENDERED_HOOK_CONTEXT`) and its `forkedFrom`, which the tools reader's
/// `FORK_COPY_MARK` declares.
const HOOK_ATTACHMENT: &[Field] = &[
    Field::dropped("type", KIND),
    Field::column("uuid", "core_hook_run.event_id"),
    Field::column("sessionId", "core_hook_run.session_id"),
    Field::column("agentId", "core_hook_run.session_id"),
    Field::column("isSidechain", "core_hook_run.session_id"),
    Field::column("promptId", "core_hook_run.turn_id"),
    Field::column("resource.claude-code.prompt_id", "core_hook_run.turn_id"),
    Field::column("timestamp", "core_hook_run.end_time"),
    Field::column("version", "core_hook_run.harness_version"),
    Field::dropped(
        "attachment.hookName",
        "the event and tool matcher, which `hookEvent` and the parent tool call hold",
    ),
    Field::column("attachment.hookEvent", "core_hook_run.event"),
    Field::column("attachment.toolUseID", "core_hook_run.parent_event_id"),
    Field::column("attachment.command", "core_hook_run.command"),
    Field::column("attachment.exitCode", "core_hook_run.exit_code"),
    Field::column("attachment.durationMs", "core_hook_run.duration_ms"),
    // A failure's first line; a success's is no error.
    Field::column("attachment.stderr", "core_content_errors.message_template"),
    Field::column(
        "attachment.blockingError.blockingError",
        "core_content_errors.message_template",
    ),
    Field::column("attachment.blockingError.command", "core_hook_run.command"),
    Field::gap("attachment.stdout", "a hook output content table"),
    Field::gap(
        "attachment.timedOut",
        "core_hook_run attribute: a cancel that was a timeout",
    ),
    Field::gap("attachment.timeoutMs", "core_hook_run attribute"),
    Field::dropped("attachment.accountMemoryBatch", "account memory plumbing"),
];

/// A `stop_hook_summary` line's own fields: the runs of a turn end's `Stop` hooks, of which it
/// writes the blocks no attachment records.
const STOP_HOOK_SUMMARY: &[Field] = &[
    Field::column("uuid", "core_hook_run.event_id"),
    Field::dropped(
        "parentUuid",
        "the line the summary follows, not the hook's step",
    ),
    Field::column("sessionId", "core_hook_run.session_id"),
    Field::column("agentId", "core_hook_run.session_id"),
    Field::column("isSidechain", "core_hook_run.session_id"),
    Field::column("resource.claude-code.prompt_id", "core_hook_run.turn_id"),
    Field::column("timestamp", "core_hook_run.end_time"),
    Field::column("version", "core_hook_run.harness_version"),
    Field::dropped("hookCount", "the number of runs, which `hookInfos` lists"),
    Field::dropped(
        "hookInfos",
        "the runs, each of which its attachment records unless it blocked with none",
    ),
    Field::column("hookInfos[].command", "core_hook_run.command"),
    Field::dropped(
        "hookInfos[].promptText",
        "a prompt hook's prompt, which `command` holds; it marks a run with no exit code",
    ),
    Field::dropped(
        "hookInfos[].durationMs",
        "the duration of the attachment that records the run, which writes it",
    ),
    Field::column("hookErrors", "core_content_errors.message_template"),
    Field::dropped(
        "failedHookErrorIndexes",
        "which of `hookErrors` a failed hook wrote",
    ),
    Field::dropped(
        "hookAdditionalContext",
        "context sent to the model, which `hook_additional_context` attachments carry",
    ),
    Field::dropped(
        "preventedContinuation",
        "a stop, which a `hook_stopped_continuation` attachment records",
    ),
    Field::dropped(
        "stopReason",
        "a stop, which a `hook_stopped_continuation` attachment records",
    ),
    Field::dropped("hasOutput", UI),
    Field::dropped("hookLabel", UI),
    Field::dropped(
        "toolUseID",
        "the id the event's runs share, which names no tool call",
    ),
    Field::dropped(
        "totalDurationMs",
        "the sum of the runs' durations, which their attachments record",
    ),
];

/// The context of a hook result attachment line the model got no text for, which its run row
/// doesn't take; with its `LINE_CONTEXT`.
const HOOK_CONTEXT: &[Field] = &[
    Field::dropped(
        "parentUuid",
        "the line the attachment follows, not the hook's step",
    ),
    Field::gap(
        "gitBranch",
        "core_session_event kind `git_branch` from attachment lines",
    ),
    Field::dropped("attachment.type", KIND),
];

/// The context of a hook result attachment line of a type that can render text for the model,
/// beside its `MESSAGE_SESSION`, which the conversation reader writes to the text's message
/// (2.1.312 renders a `hook_success` and a `hook_blocking_error`).
const RENDERED_HOOK_CONTEXT: &[Field] = &[ATTACHMENT_TYPE_ATTRIBUTE];

/// The `content` of a hook result attachment but a `hook_error_during_execution`: the run's
/// output.
const HOOK_OUTPUT: &[Field] = &[Field::gap(
    "attachment.content",
    "a hook output content table",
)];

/// A `hook_error_during_execution`'s `content`: its error.
const HOOK_ERROR: &[Field] = &[Field::column(
    "attachment.content",
    "core_content_errors.message_template",
)];

/// A `pr-link` line.
const PR_LINK: &[Field] = &[
    Field::dropped("type", KIND),
    Field::column("sessionId", "core_artifact.session_id"),
    Field::column("prNumber", "core_artifact.number"),
    Field::column("prRepository", "core_artifact.repository"),
    Field::column("prUrl", "core_artifact.url"),
    Field::column("timestamp", "core_artifact.ts"),
];

/// A `frame-link` line.
const FRAME_LINK: &[Field] = &[
    Field::dropped("type", KIND),
    Field::column("sessionId", "core_artifact.session_id"),
    Field::column("frameUrl", "core_artifact.url"),
    Field::column("title", "core_artifact.title"),
    Field::column("path", "core_artifact.attributes"),
    Field::column("artifactCount", "core_session_event.title"),
    Field::column("timestamp", "core_artifact.ts"),
];

/// The fields of OTel event `event`, which the conversation module reads.
pub(super) fn conversation_otel(event: ReadEvent) -> Box<[Field]> {
    let own = match event {
        ReadEvent::ApiRequest => API_REQUEST_EVENT,
        ReadEvent::ApiError => API_ERROR_EVENT,
        ReadEvent::Compaction => COMPACTION_EVENT,
        ReadEvent::UserPrompt => USER_PROMPT_EVENT,
    };
    [OTEL_COMMON, own].concat().into()
}

/// The attributes and events of span `span`, which the conversation module reads.
pub(super) fn claude_code_span(span: ClaudeCodeSpanKind) -> Box<[Field]> {
    let own = match span {
        ClaudeCodeSpanKind::LlmRequest => LLM_REQUEST_SPAN_FIELDS,
        ClaudeCodeSpanKind::Tool => TOOL_SPAN_FIELDS,
        ClaudeCodeSpanKind::PermissionCheck => PERMISSION_CHECK_SPAN_FIELDS,
        ClaudeCodeSpanKind::Interaction => INTERACTION_SPAN_FIELDS,
    };
    [OTEL_COMMON, SPAN_COMMON, own].concat().into()
}

/// The fields of OTel event `event`, which the tools module reads.
pub(super) fn tools_otel(event: tools::ReadEvent) -> Box<[Field]> {
    let own = match event {
        tools::ReadEvent::ToolDecision => TOOL_DECISION_EVENT,
        tools::ReadEvent::ToolResult => TOOL_RESULT_EVENT,
        tools::ReadEvent::HookExecutionComplete => HOOK_EXECUTION_COMPLETE_EVENT,
    };
    [OTEL_COMMON, own].concat().into()
}

/// The fields of OTel metric `metric`, which the conversation module reads: the attributes Claude
/// Code puts on every point, and the metric's own, which tell its series apart in the session.
pub(super) fn conversation_metric(metric: ReadMetric) -> Box<[Field]> {
    let own = metric
        .series_attributes()
        .iter()
        .map(|&key| Field::column(key, "core_session_metric.metric_attributes"));
    OTEL_COMMON
        .iter()
        .chain(METRIC_COMMON)
        .copied()
        .chain(own)
        .collect()
}

/// The attributes Claude Code puts on every metric point beside [`OTEL_COMMON`], a gateway's
/// identity keys among them (2.1.312 and 2.1.325).
const METRIC_COMMON: &[Field] = &[
    Field::column("session.id", "core_session_metric.session_id"),
    Field::dropped(
        "user.account_uuid",
        "the calls' OTel facets hold the account",
    ),
    Field::dropped(
        "user.email",
        "the calls' OTel facets hold the account's email",
    ),
    INSTALL_HELD,
    ORGANIZATION_HELD,
    Field::dropped(
        "canonical_model",
        "`model`, which tells the series apart, names it",
    ),
    Field::gap("identity.source", "core_session_billing.identity_source"),
    Field::gap("user.groups", "core_session_billing.user_groups"),
    UNCALLED_PERSON,
];

/// The install of the record's Claude Code, which only a call's OTel facet keeps.
const INSTALL_HELD: Field = Field::dropped("user.id", "the calls' OTel facets hold it");

/// The organization of the record's claude.ai login, which only a call's OTel facet keeps.
const ORGANIZATION_HELD: Field =
    Field::dropped("organization.id", "the calls' OTel facets hold it");

/// An event's place among its process's events, which only a key that needs it reads.
const EVENT_SEQUENCE: Field = Field::dropped("event.sequence", "an ordering counter");

/// The attributes Claude Code puts on every event and metric point, and its resource's, but the
/// ones whose fate depends on the event or metric.
const OTEL_COMMON: &[Field] = &[
    Field::dropped("event.name", KIND),
    Field::dropped("user.account_id", "a tagged form of `user.account_uuid`"),
    Field::dropped("terminal.type", "core_session.entrypoint holds it"),
    Field::dropped("app.version", "the header's harness_version holds it"),
    Field::dropped("app.entrypoint", "core_session.entrypoint holds it"),
    Field::dropped("workspace.host_paths", "the transcript's `cwd` holds it"),
    Field::dropped("ccr.session.id", "a remote session's id nothing joins on"),
    Field::dropped(
        "vcs.repository",
        "a `user_prompt` event's `vcs.repository.url.full` fills a `git_repository_url` session \
         event, and the URL holds the name, owner and host",
    ),
    Field::dropped("vcs", "the transcript's `gitBranch` holds the branch"),
    Field::dropped("vcs.owner", "`vcs.repository.url.full` holds the owner"),
    Field::dropped("vcs.provider", "`vcs.repository.url.full` holds the host"),
    Field::dropped(
        "parent_agent_id",
        "the subagent's session row holds its parent",
    ),
    Field::dropped(
        "workflow.run_id",
        "the subagent's session row holds its Workflow run, from its transcript's folder",
    ),
    Field::gap("workflow.name", "core_llm_call attribute"),
    // 2.1.325 adds the provider to each, and the plan and seat only under an OAuth login.
    Field::gap("anthropic.provider", "core_session_billing.provider"),
    Field::gap(
        "anthropic.custom_base_url",
        "core_session_billing attribute: a gateway or custom endpoint serves the calls",
    ),
    Field::gap(
        "anthropic.plan",
        "core_session_billing attribute: the claude.ai plan",
    ),
    Field::gap(
        "anthropic.seat_type",
        "core_session_billing attribute: the plan's seat type",
    ),
    Field::dropped("resource.service.name", "routes the record to its stream"),
    Field::dropped(
        "resource.service.version",
        "the store reads it as the record's version, which every row's header holds",
    ),
    Field::dropped(
        "resource.os.type",
        "a host fact, the agent's host row holds",
    ),
    Field::dropped(
        "resource.os.version",
        "a host fact, the agent's host row holds",
    ),
    Field::dropped(
        "resource.host.arch",
        "a host fact, the agent's host row holds",
    ),
    Field::dropped(
        "resource.wsl.version",
        "a host fact, the agent's host row holds",
    ),
];

/// An `api_request` event's own attributes.
const API_REQUEST_EVENT: &[Field] = &[
    Field::column("event.sequence", "core_llm_call_otel.event_id"),
    Field::column("resource.scry.person", "core_llm_call_otel.person"),
    Field::column("session.id", "core_llm_call_otel.session_id"),
    Field::column("agent_id", "core_llm_call_otel.session_id"),
    Field::column("prompt.id", "core_llm_call_otel.turn_id"),
    Field::column("event.timestamp", "core_llm_call_otel.ts"),
    Field::column("user.account_uuid", "core_llm_call_otel.account"),
    Field::column("user.email", "core_llm_call_otel.user_email"),
    Field::column(
        "organization.id",
        "core_llm_call_otel.claude_code_organization_id",
    ),
    Field::column("user.id", "core_llm_call_otel.claude_code_user_id"),
    // A response without a request id is keyed on its session, `event.timestamp` and
    // `event.sequence` instead.
    Field::column("request_id", "core_llm_call_otel.event_id"),
    Field::gap("client_request_id", "core_llm_call_otel.client_request_id"),
    // Every event's facet holds them; a compaction's call row holds them too.
    Field::column("model", "core_llm_call_otel.requested_model"),
    Field::column("input_tokens", "core_llm_call_otel.check_input_uncached"),
    Field::column("output_tokens", "core_llm_call_otel.check_output"),
    Field::column("cache_read_tokens", "core_llm_call_otel.check_cache_read"),
    Field::column(
        "cache_creation_tokens",
        "core_llm_call_otel.check_cache_write_5m",
    ),
    Field::column(
        "cache_creation_5m_tokens",
        "core_llm_call_otel.check_cache_write_5m",
    ),
    Field::column(
        "cache_creation_1h_tokens",
        "core_llm_call_otel.check_cache_write_1h",
    ),
    Field::column("cost_usd", "core_llm_call_otel.cost_reported_nano_usd"),
    Field::dropped("cost_usd_micros", "`cost_usd` in other units"),
    Field::column("duration_ms", "core_llm_call_otel.duration_ms"),
    Field::column("ttft_ms", "core_llm_call_otel.ttft_ms"),
    Field::column("speed", "core_llm_call_otel.requested_speed"),
    Field::gap("query_source", "core_llm_call_otel.query_source"),
    Field::column("effort", "core_llm_call_otel.reasoning_effort"),
    // `failed` or `cancelled`, on a reply that ended early (2.1.357).
    Field::column("request_status", "core_llm_call_otel.attributes"),
    Field::gap("cache_outcome", "core_llm_call_otel.cache_outcome"),
    Field::gap("cache_miss_cause", "core_llm_call_otel.cache_miss_cause"),
    Field::gap("cache_ttl", "core_llm_call_otel.cache_ttl"),
    Field::gap("canonical_model", "core_llm_call_otel.canonical_model"),
    Field::gap(
        "context_window_size",
        "core_llm_call_otel.context_window_size",
    ),
    Field::column("agent.name", "core_llm_call_otel.claude_code_agent_name"),
    Field::column("skill.name", "core_llm_call_otel.claude_code_skill_name"),
    Field::column("plugin.name", "core_llm_call_otel.claude_code_plugin_name"),
    Field::gap(
        "marketplace.name",
        "core_llm_call_otel.claude_code_marketplace_name",
    ),
    Field::column(
        "mcp_server.name",
        "core_llm_call_otel.claude_code_mcp_server_name",
    ),
    Field::column(
        "mcp_tool.name",
        "core_llm_call_otel.claude_code_mcp_tool_name",
    ),
];

/// The reason a span attribute the call's other records hold is dropped.
const CALL_HOLDS: &str = "the call's transcript lines or `api_request` event hold it";
/// The reason a request's endpoint is dropped.
const ENDPOINT: &str = "where the request went, whose provider `gen_ai.provider.name` names";
/// The reason request and response content from detailed beta tracing is dropped.
const TRACED_CONTENT: &str = "content detailed beta tracing adds, which no metadata column holds";

/// The reason a span's duration attribute is dropped.
const SPAN_TIMES: &str = "the span's start and end hold it";
/// The reason a span's copy of its call's arguments is dropped.
const ARGUMENTS_COPY: &str = "a copy of the call's arguments, which core_content_tool_io holds";
/// The reason a tool's content on its span is dropped (2.1.325 adds a `tool.output` event under
/// `OTEL_LOG_TOOL_CONTENT`).
const TOOL_CONTENT: &str =
    "the call's input or output, which core_content_tool_io and core_content_tool_results hold";

/// The attributes every span carries beside OTel's common ones: its type, session, conversation,
/// agent and account (2.1.312).
const SPAN_COMMON: &[Field] = &[
    Field::dropped("span.type", KIND),
    Field::column("gen_ai.conversation.id", "core_claude_code_span.session_id"),
    // A teammate's span has no `gen_ai.conversation.id` (2.1.312).
    Field::column("session.id", "core_claude_code_span.session_id"),
    Field::dropped("agent_id", "`gen_ai.conversation.id` names the subagent"),
    Field::dropped("resource.scry.person", "the calls' OTel facets hold it"),
    Field::dropped("user.account_uuid", "the calls' OTel facets hold it"),
    Field::dropped("user.email", "the calls' OTel facets hold it"),
    INSTALL_HELD,
    ORGANIZATION_HELD,
];

/// A `claude_code.llm_request` span's own attributes and events (2.1.312), with the content it
/// carries under detailed beta tracing.
const LLM_REQUEST_SPAN_FIELDS: &[Field] = &[
    Field::column("request_id", "core_claude_code_span.step_event_id"),
    Field::dropped(
        "gen_ai.response.id",
        "one id per response, the message's from 2.1.347 and the request's before; `request_id` \
         keys the call",
    ),
    Field::column("gen_ai.provider.name", "core_claude_code_span.provider"),
    Field::column("gen_ai.output.type", "core_claude_code_span.attributes"),
    Field::dropped("gen_ai.system", "always `anthropic`, whatever the provider"),
    Field::dropped("model", CALL_HOLDS),
    Field::dropped("gen_ai.request.model", CALL_HOLDS),
    Field::dropped("speed", CALL_HOLDS),
    Field::dropped("input_tokens", CALL_HOLDS),
    Field::dropped("output_tokens", CALL_HOLDS),
    Field::dropped("cache_read_tokens", CALL_HOLDS),
    Field::dropped("cache_creation_tokens", CALL_HOLDS),
    Field::dropped("duration_ms", CALL_HOLDS),
    Field::dropped("ttft_ms", CALL_HOLDS),
    Field::dropped("stop_reason", CALL_HOLDS),
    Field::dropped("gen_ai.response.finish_reasons", CALL_HOLDS),
    Field::dropped("response.has_tool_call", CALL_HOLDS),
    Field::gap("query_source", "core_llm_call_otel.query_source"),
    Field::dropped("query_source_safe", "`query_source` with `:` as `.`"),
    Field::dropped("effort", CALL_HOLDS),
    Field::dropped("cost_usd", CALL_HOLDS),
    Field::dropped("cache_outcome", CALL_HOLDS),
    Field::dropped("cache_miss_cause", CALL_HOLDS),
    Field::dropped("cache_ttl", CALL_HOLDS),
    Field::dropped("canonical_model", CALL_HOLDS),
    Field::dropped("gen_ai.request.reasoning.level", CALL_HOLDS),
    Field::dropped("gen_ai.response.model", CALL_HOLDS),
    Field::dropped("gen_ai.response.time_to_first_chunk", CALL_HOLDS),
    Field::dropped("gen_ai.usage.input_tokens", CALL_HOLDS),
    Field::dropped("gen_ai.usage.output_tokens", CALL_HOLDS),
    Field::dropped("gen_ai.usage.cache_read.input_tokens", CALL_HOLDS),
    Field::dropped("gen_ai.usage.cache_write.input_tokens", CALL_HOLDS),
    Field::gap(
        "gen_ai.usage.reasoning.output_tokens",
        "core_llm_call_otel.output_reasoning of a call no transcript line records",
    ),
    Field::dropped("gen_ai.operation.name", "always `chat`"),
    Field::dropped(
        "gen_ai.request.stream",
        "how the reply was sent, not what it was",
    ),
    Field::dropped(
        "gen_ai.request.max_tokens",
        "the transcript's `api-request` line holds the request's `params`",
    ),
    Field::dropped(
        "gen_ai.tool.definitions",
        "the transcript's `api-request-shape` line holds the tools",
    ),
    Field::dropped(
        "gen_ai.conversation.compacted",
        "core_compaction holds the session's compactions",
    ),
    Field::dropped("server.address", ENDPOINT),
    Field::dropped("server.port", ENDPOINT),
    Field::gap("error.type", "core_error.class"),
    Field::gap(
        "llm_request.context",
        "core_claude_code_span attribute: a tool's, an interaction's or a standalone request",
    ),
    Field::gap("status_code", "core_claude_code_span.http_status"),
    Field::gap(
        "success",
        "core_error row of a request that failed for good",
    ),
    Field::gap("error", "core_error.class"),
    Field::gap("error_class", "core_error.class"),
    Field::gap("attempt", "core_claude_code_span.attempt"),
    Field::gap("client_request_id", "core_llm_call_otel.client_request_id"),
    Field::gap("first_content_ms", "core_claude_code_span.first_content_ms"),
    Field::dropped(
        "events[gen_ai.request.attempt].attempt",
        "the transcript's `api-request` lines record each attempt",
    ),
    Field::dropped(
        "events[gen_ai.request.attempt].client_request_id",
        "the transcript's `api-request` lines record each attempt",
    ),
    Field::dropped("system_prompt_hash", TRACED_CONTENT),
    Field::dropped("system_prompt_preview", TRACED_CONTENT),
    Field::dropped("system_prompt_length", TRACED_CONTENT),
    Field::dropped("user_system_prompt", TRACED_CONTENT),
    Field::dropped("user_system_prompt_truncated", TRACED_CONTENT),
    Field::dropped("user_system_prompt_original_length", TRACED_CONTENT),
    Field::dropped("tools", TRACED_CONTENT),
    Field::dropped("tools_count", TRACED_CONTENT),
    Field::dropped("tools_parse_error", TRACED_CONTENT),
    Field::dropped("new_context_message_count", TRACED_CONTENT),
    Field::dropped("new_context", TRACED_CONTENT),
    Field::dropped("new_context_truncated", TRACED_CONTENT),
    Field::dropped("new_context_original_length", TRACED_CONTENT),
    Field::dropped("system_reminders_count", TRACED_CONTENT),
    Field::dropped("system_reminders", TRACED_CONTENT),
    Field::dropped("system_reminders_truncated", TRACED_CONTENT),
    Field::dropped("system_reminders_original_length", TRACED_CONTENT),
    Field::dropped("response.model_output", TRACED_CONTENT),
    Field::dropped("response.model_output_truncated", TRACED_CONTENT),
    Field::dropped("response.model_output_original_length", TRACED_CONTENT),
];

/// A `claude_code.tool` span's own attributes (2.1.312), with the content it carries under detailed
/// beta tracing. The span starts after the `PreToolUse` hooks.
const TOOL_SPAN_FIELDS: &[Field] = &[
    Field::column("tool_use_id", "core_claude_code_span.step_event_id"),
    Field::dropped("gen_ai.tool.call.id", "`tool_use_id` holds it"),
    Field::dropped(
        "gen_ai.provider.name",
        "the calls' `llm_request` spans hold it",
    ),
    Field::dropped("gen_ai.operation.name", "always `execute_tool`"),
    Field::dropped("gen_ai.tool.type", "always `function`"),
    Field::dropped("tool_name", "the tool call row holds it"),
    Field::dropped(
        "tool_name_safe",
        "`tool_name`, with names outside a safe set replaced",
    ),
    Field::dropped("gen_ai.tool.name", "the tool call row holds the tool"),
    Field::dropped(
        "anthropic.mcp.server.name",
        "core_tool_call.server holds it",
    ),
    Field::dropped("file_path", ARGUMENTS_COPY),
    Field::dropped("full_command", ARGUMENTS_COPY),
    Field::dropped(
        "skill_name",
        "core_tool_call.skill_name holds it, from the call's input",
    ),
    Field::dropped(
        "subagent_type",
        "core_tool_call.requested_agent_type holds it, from the call's input",
    ),
    Field::dropped(
        "bash_argv0",
        "core_tool_call_shell holds each stage's program",
    ),
    Field::column(
        "bash_command_class",
        "core_claude_code_span.bash_command_class",
    ),
    Field::dropped("duration_ms", SPAN_TIMES),
    Field::gap("result_tokens", "core_claude_code_span attribute"),
    Field::dropped("tool_input", TRACED_CONTENT),
    Field::dropped("tool_input_truncated", TRACED_CONTENT),
    Field::dropped("tool_input_original_length", TRACED_CONTENT),
    Field::dropped("new_context", TRACED_CONTENT),
    Field::dropped("new_context_truncated", TRACED_CONTENT),
    Field::dropped("new_context_original_length", TRACED_CONTENT),
    Field::dropped("events[tool.output].bash_command", TOOL_CONTENT),
    Field::dropped("events[tool.output].bash_command_truncated", TOOL_CONTENT),
    Field::dropped(
        "events[tool.output].bash_command_original_length",
        TOOL_CONTENT,
    ),
    Field::dropped("events[tool.output].output", TOOL_CONTENT),
    Field::dropped("events[tool.output].output_truncated", TOOL_CONTENT),
    Field::dropped("events[tool.output].output_original_length", TOOL_CONTENT),
    Field::dropped("events[tool.output].file_path", TOOL_CONTENT),
    Field::dropped("events[tool.output].file_path_truncated", TOOL_CONTENT),
    Field::dropped(
        "events[tool.output].file_path_original_length",
        TOOL_CONTENT,
    ),
    Field::dropped("events[tool.output].content", TOOL_CONTENT),
    Field::dropped("events[tool.output].content_truncated", TOOL_CONTENT),
    Field::dropped("events[tool.output].content_original_length", TOOL_CONTENT),
    Field::dropped("events[tool.output].diff", TOOL_CONTENT),
    Field::dropped("events[tool.output].diff_truncated", TOOL_CONTENT),
    Field::dropped("events[tool.output].diff_original_length", TOOL_CONTENT),
];

/// The reason a permission check's span drops what names its tool call.
const CHECKED_CALL: &str = "the parent `claude_code.tool` span names the call";

/// A `claude_code.tool.blocked_on_user` span's own attributes (2.1.312).
const PERMISSION_CHECK_SPAN_FIELDS: &[Field] = &[
    Field::dropped(
        "gen_ai.provider.name",
        "the calls' `llm_request` spans hold it",
    ),
    Field::column("decision", "core_claude_code_span.permission_decision"),
    Field::column("source", "core_claude_code_span.decision_source"),
    Field::dropped("tool_use_id", CHECKED_CALL),
    Field::dropped("gen_ai.tool.call.id", CHECKED_CALL),
    Field::dropped("tool_name", CHECKED_CALL),
    Field::dropped("tool_name_safe", CHECKED_CALL),
    Field::dropped("duration_ms", SPAN_TIMES),
];

/// A `claude_code.interaction` span's own attributes (2.1.312), the prompt added once known, with
/// the content it carries under detailed beta tracing.
const INTERACTION_SPAN_FIELDS: &[Field] = &[
    Field::dropped(
        "gen_ai.provider.name",
        "the calls' `llm_request` spans hold it",
    ),
    Field::dropped("gen_ai.operation.name", "always `invoke_agent`"),
    Field::dropped(
        "user_prompt",
        "the transcript's `user` line holds the prompt",
    ),
    Field::dropped(
        "user_prompt_length",
        "the length of the prompt the transcript's `user` line holds",
    ),
    Field::column(
        "interaction.sequence",
        "core_claude_code_span.interaction_sequence",
    ),
    Field::column("queued_sends", "core_claude_code_span.queued_send_count"),
    Field::column("parent.source", "core_claude_code_span.trace_parent_source"),
    Field::dropped("interaction.duration_ms", SPAN_TIMES),
    Field::dropped("error.type", "the failed request's `error.type` holds it"),
    Field::dropped("new_context", TRACED_CONTENT),
    Field::dropped("new_context_truncated", TRACED_CONTENT),
    Field::dropped("new_context_original_length", TRACED_CONTENT),
];

/// An `api_error` event's own attributes: a failure the transcript's API error line records,
/// else its own `core_error` row.
const API_ERROR_EVENT: &[Field] = &[
    EVENT_SEQUENCE,
    UNCALLED_PERSON,
    Field::column("session.id", "core_error.session_id"),
    Field::column("agent_id", "core_error.session_id"),
    Field::column("prompt.id", "core_error.turn_id"),
    Field::column("event.timestamp", "core_error.ts"),
    Field::dropped("user.account_uuid", "the call's facet holds the account"),
    Field::dropped("user.email", "the call's facet holds the account's email"),
    INSTALL_HELD,
    ORGANIZATION_HELD,
    Field::gap("model", "core_error.requested_model"),
    Field::gap("canonical_model", "core_error.canonical_model"),
    // An internal class or the API's message, so only a template keeps it.
    Field::column("error", "core_content_errors.message_template"),
    Field::column("status_code", "core_error.http_status"),
    Field::gap("duration_ms", "core_error attribute"),
    Field::gap("attempt", "core_error attribute"),
    Field::column("request_id", "core_error.llm_call_id"),
    Field::column("speed", "core_error.requested_speed"),
    Field::column("client_request_id", "core_error.event_id"),
    Field::gap(
        "effort",
        "core_error attribute: the effort the call asked for",
    ),
    // The call's attribution, as on `api_request`.
    Field::gap(
        "agent.name",
        "core_error attributes: what the failed call is attributed to",
    ),
    Field::gap(
        "skill.name",
        "core_error attributes: what the failed call is attributed to",
    ),
    Field::gap(
        "plugin.name",
        "core_error attributes: what the failed call is attributed to",
    ),
    Field::gap(
        "marketplace.name",
        "core_error attributes: what the failed call is attributed to",
    ),
    Field::gap(
        "mcp_server.name",
        "core_error attributes: what the failed call is attributed to",
    ),
    Field::gap(
        "mcp_tool.name",
        "core_error attributes: what the failed call is attributed to",
    ),
    Field::dropped(
        "query_source",
        "tells whether the transcript records the failure, and goes with the call's facet",
    ),
];

/// A `compaction` event's own attributes: a compaction the transcript records, else a failed
/// one no column holds yet.
const COMPACTION_EVENT: &[Field] = &[
    EVENT_SEQUENCE,
    UNCALLED_PERSON,
    Field::dropped("session.id", "the transcript's `compact_boundary` holds it"),
    Field::dropped("agent_id", "the transcript's `compact_boundary` holds it"),
    Field::dropped("prompt.id", "the transcript's `compact_boundary` holds it"),
    Field::dropped(
        "event.timestamp",
        "the transcript's `compact_boundary` holds it",
    ),
    Field::dropped("user.account_uuid", "the call's facet holds the account"),
    Field::dropped("user.email", "the call's facet holds the account's email"),
    INSTALL_HELD,
    ORGANIZATION_HELD,
    Field::dropped(
        "success",
        "tells whether the transcript records the compaction",
    ),
    Field::dropped("trigger", "the transcript's `compact_boundary` holds it"),
    Field::dropped(
        "duration_ms",
        "the transcript's `compact_boundary` holds it",
    ),
    Field::dropped("pre_tokens", "the transcript's `compact_boundary` holds it"),
    Field::dropped(
        "post_tokens",
        "the transcript's `compact_boundary` holds it",
    ),
    Field::gap("error", "core_error row of a failed compaction"),
    Field::gap(
        "precompute_reuse",
        "core_compaction attribute: whether a precomputed summary was reused",
    ),
];

/// A `user_prompt` event's own attributes, with the prompt's `prompt.id`, `message.uuid` or slash
/// command (2.1.312).
const USER_PROMPT_EVENT: &[Field] = &[
    UNCALLED_PERSON,
    Field::column("session.id", "core_message.session_id"),
    Field::column("agent_id", "core_message.session_id"),
    Field::column("prompt.id", "core_message.turn_id"),
    Field::column("event.timestamp", "core_message.event_id"),
    Field::column("event.sequence", "core_message.event_id"),
    Field::dropped("user.account_uuid", "the call's facet holds the account"),
    Field::dropped("user.email", "the call's facet holds the account's email"),
    INSTALL_HELD,
    ORGANIZATION_HELD,
    Field::column("message.uuid", "core_message.native_id"),
    Field::column("prompt", "core_content_messages.text"),
    Field::dropped("prompt_text", "a copy of `prompt`"),
    Field::column("prompt_length", "core_message.withheld_length"),
    Field::column("vcs.repository.url.full", "core_session_event.title"),
    Field::gap(
        "command_name",
        "core_message attribute: the slash command the prompt ran",
    ),
    Field::gap(
        "command_source",
        "core_message attribute: whether the slash command is built in or custom",
    ),
    Field::gap(
        "delivery.mode",
        "core_message attribute: `mid_turn` for a queued prompt delivered inside a turn (2.1.325)",
    ),
];

/// A `tool_decision` event's own attributes. Claude Code 2.1.312 sends it after an answered prompt
/// and after a check no prompt answered; one with a `user_*` source also writes them to the wait
/// end it ends.
const TOOL_DECISION_EVENT: &[Field] = &[
    EVENT_SEQUENCE,
    UNCALLED_PERSON,
    Field::column("session.id", "core_tool_call_decision.session_id"),
    Field::column("agent_id", "core_tool_call_decision.session_id"),
    Field::column("prompt.id", "core_tool_call_decision.turn_id"),
    Field::column("event.timestamp", "core_tool_call_decision.ts"),
    Field::dropped("user.account_uuid", "the call's facet holds the account"),
    Field::dropped("user.email", "the call's facet holds the account's email"),
    INSTALL_HELD,
    ORGANIZATION_HELD,
    Field::dropped("model", "the call that made the tool call holds it"),
    Field::dropped(
        "canonical_model",
        "the call that made the tool call holds it",
    ),
    Field::column("tool_use_id", "core_tool_call_decision.tool_call_id"),
    Field::dropped("tool_name", "the tool call row holds it"),
    Field::column("decision", "core_tool_call_decision.permission_decision"),
    Field::column("source", "core_tool_call_decision.decision_source"),
    Field::dropped("tool_source", "core_tool_call.kind holds it"),
    Field::dropped(
        "tool_parameters",
        "a copy of the call's arguments, which core_content_tool_io holds",
    ),
    Field::dropped(
        "request_id",
        "the transcript links the call to its tool call",
    ),
    Field::column("classifier_verdict", "core_tool_call_decision.attributes"),
    Field::column("classifier_category", "core_tool_call_decision.attributes"),
    Field::column("permission_mode", "core_tool_call_decision.attributes"),
];

/// Why `tool_result` drops its decision: it copies the call's `tool_decision`, which
/// `core_tool_call_decision` holds. Only an answered prompt's decision reaches `tool_result`, never
/// a rule's (2.1.312).
const DECISION_COPY: &str = "a copy of the call's `tool_decision`, whose decision \
                             core_tool_call_decision holds";

/// A `tool_result` event's own attributes, on success and on failure (2.1.312).
const TOOL_RESULT_EVENT: &[Field] = &[
    EVENT_SEQUENCE,
    UNCALLED_PERSON,
    Field::column("session.id", "core_tool_call_otel.session_id"),
    Field::column("agent_id", "core_tool_call_otel.session_id"),
    Field::column("prompt.id", "core_tool_call_otel.turn_id"),
    Field::column("event.timestamp", "core_tool_call_otel.ts"),
    Field::dropped("user.account_uuid", "the call's facet holds the account"),
    Field::dropped("user.email", "the call's facet holds the account's email"),
    INSTALL_HELD,
    ORGANIZATION_HELD,
    Field::column("tool_use_id", "core_tool_call_otel.event_id"),
    Field::dropped("tool_name", "the tool call row holds it"),
    Field::dropped(
        "success",
        "whether the call succeeded, which the transcript's core_tool_call_end.status holds",
    ),
    Field::column("duration_ms", "core_tool_call_otel.duration_ms"),
    Field::column("error_type", "core_tool_call_otel.claude_code_error_type"),
    Field::dropped(
        "error",
        "the failure's text, whose template the transcript's result writes to core_content_errors",
    ),
    Field::dropped(
        "tool_parameters",
        "a copy of the call's arguments, which core_content_tool_io holds",
    ),
    Field::dropped(
        "tool_input",
        "a copy of the call's arguments, which core_content_tool_io holds",
    ),
    Field::dropped(
        "tool_input_size_bytes",
        "the size of the arguments core_content_tool_io holds",
    ),
    Field::dropped(
        "tool_result_size_bytes",
        "core_tool_call_end.result_size_bytes holds it, from the transcript",
    ),
    Field::dropped("decision_source", DECISION_COPY),
    Field::dropped("decision_type", DECISION_COPY),
    Field::gap(
        "mcp_server_scope",
        "core_tool_call attribute: the MCP server's configuration scope",
    ),
    Field::dropped(
        "request_id",
        "the transcript links the call to its tool call",
    ),
];

/// A `hook_execution_complete` event's own attributes. Claude Code 2.1.312 sends it after every
/// hook event it runs, and 2.1.325 sends the same keys.
const HOOK_EXECUTION_COMPLETE_EVENT: &[Field] = &[
    Field::column("session.id", "core_claude_code_hook_event_run.session_id"),
    Field::column("agent_id", "core_claude_code_hook_event_run.session_id"),
    Field::column("prompt.id", "core_claude_code_hook_event_run.turn_id"),
    Field::column(
        "event.timestamp",
        "core_claude_code_hook_event_run.end_time",
    ),
    Field::column("event.sequence", "core_claude_code_hook_event_run.event_id"),
    UNCALLED_PERSON,
    Field::dropped(
        "user.account_uuid",
        "the calls' OTel facets hold the account",
    ),
    Field::dropped(
        "user.email",
        "the calls' OTel facets hold the account's email",
    ),
    INSTALL_HELD,
    ORGANIZATION_HELD,
    Field::column("hook_event", "core_claude_code_hook_event_run.event"),
    Field::column("hook_name", "core_claude_code_hook_event_run.match_query"),
    Field::column("num_hooks", "core_claude_code_hook_event_run.hook_count"),
    Field::column(
        "num_success",
        "core_claude_code_hook_event_run.success_count",
    ),
    Field::column(
        "num_blocking",
        "core_claude_code_hook_event_run.blocking_count",
    ),
    Field::column(
        "num_non_blocking_error",
        "core_claude_code_hook_event_run.non_blocking_error_count",
    ),
    Field::column(
        "num_cancelled",
        "core_claude_code_hook_event_run.cancelled_count",
    ),
    Field::column(
        "total_duration_ms",
        "core_claude_code_hook_event_run.duration_ms",
    ),
    Field::column(
        "stdout_chars",
        "core_claude_code_hook_event_run.stdout_chars",
    ),
    Field::column(
        "additional_context_chars",
        "core_claude_code_hook_event_run.additional_context_chars",
    ),
    Field::column(
        "system_message_chars",
        "core_claude_code_hook_event_run.system_message_chars",
    ),
    Field::column(
        "initial_user_message_chars",
        "core_claude_code_hook_event_run.initial_user_message_chars",
    ),
    Field::column(
        "num_outputs_persisted",
        "core_claude_code_hook_event_run.persisted_output_count",
    ),
    Field::column(
        "managed_only",
        "core_claude_code_hook_event_run.is_managed_only",
    ),
    Field::dropped(
        "hook_source",
        "`policySettings` when `managed_only`, else `merged`",
    ),
    Field::column("safe_mode", "core_claude_code_hook_event_run.is_safe_mode"),
    Field::dropped(
        "hook_definitions",
        "the event's hooks' commands, prompts and URLs, `[]` unless tool details are on: \
         content copied from the person's settings, which no metadata column holds",
    ),
];

/// The fields of hook event `event`'s payloads; every hook `scry hook claude-code` runs on has
/// them.
///
/// # Panics
///
/// On a hook scry doesn't capture, which is a bug in the inventory.
pub(super) fn hook(event: &str) -> Box<[Field]> {
    if event == crate::status_line::STATUS_LINE {
        return STATUS_LINE.into();
    }
    let own: &[&[Field]] = match event {
        "Stop" => &[MODEL_HOOK, STOP_HOOK],
        "SubagentStop" => &[MODEL_HOOK, STOP_HOOK, SUBAGENT_STOP_HOOK],
        "StopFailure" => &[MODEL_HOOK, STOP_FAILURE_HOOK],
        "SessionEnd" => &[SESSION_END_HOOK],
        "SessionStart" => &[SESSION_START_HOOK],
        "PreToolUse" | "PermissionRequest" => &[MODEL_HOOK, TOOL_HOOK, DIGEST_INPUT],
        "PostToolUse" | "PostToolUseFailure" | "PermissionDenied" => {
            &[MODEL_HOOK, TOOL_HOOK, DROPPED_INPUT]
        }
        "UserPromptSubmit" => &[PROMPT_HOOK],
        "Notification" => &[NOTIFICATION_HOOK],
        "PreCompact" | "PostCompact" => &[COMPACT_HOOK],
        // `agent_id` and `agent_type`, its only fields beside the common ones, are common.
        "SubagentStart" => &[],
        other => panic!("{other} is captured, so it declares its fields"),
    };
    [&[HOOK_COMMON], own].concat().concat().into()
}

/// The fields of the record of a status line run (`status_line.rs`). `rate_limits` is a keyed
/// object whose keys are window names.
const STATUS_LINE: &[Field] = &[
    Field::dropped("hook_event_name", "the record's kind"),
    Field::column("session_id", "core_quota_sample.session_id"),
    Field::column("account_uuid", "core_quota_sample.account"),
    Field::keyed("rate_limits"),
    Field::column(
        "rate_limits.*.used_percentage",
        "core_quota_sample.used_basis_points",
    ),
    Field::column("rate_limits.*.resets_at", "core_quota_sample.resets_at"),
    // A gateway's spend limit, a window in dollars.
    Field::gap("rate_limits.*.used_usd", "core_quota_sample.used_minor"),
    Field::gap("rate_limits.*.limit_usd", "core_quota_sample.limit_minor"),
    Field::gap("rate_limits.*.period", "core_quota_sample.window"),
];

/// The fields every hook payload carries. Its ids place the row it writes, a tool hook time, a
/// wait, a turn end or a session end, declared here under the tool hook time's columns; a payload
/// that writes none is skipped.
const HOOK_COMMON: &[Field] = &[
    Field::column("hook_event_name", "core_claude_code_tool_hook.event"),
    Field::column("session_id", "core_claude_code_tool_hook.session_id"),
    Field::column("agent_id", "core_claude_code_tool_hook.session_id"),
    Field::column("prompt_id", "core_claude_code_tool_hook.turn_id"),
    Field::column("tool_use_id", "core_claude_code_tool_hook.tool_call_id"),
    Field::dropped("transcript_path", "the transcript surface knows its files"),
    Field::dropped("cwd", "the transcript's `cwd` holds it"),
    Field::dropped(
        "scratchpad_dir",
        "a path the session uses, nothing joins on",
    ),
    Field::gap(
        "permission_mode",
        "core_turn attribute: the permission mode",
    ),
    Field::gap("effort", "core_turn attribute: the effort level"),
    Field::gap("agent_type", "core_session.agent_type"),
];

/// The model a tool or stop hook's session runs on (2.1.346).
const MODEL_HOOK: &[Field] = &[
    Field::dropped("model", "the session's calls hold it"),
    Field::dropped(
        "context_window",
        "the calls' `api_request` events hold the window's size",
    ),
];

/// A `Stop` or `SubagentStop` payload's own fields.
const STOP_HOOK: &[Field] = &[
    Field::dropped("stop_hook_active", "whether a Stop hook is already running"),
    Field::dropped("last_assistant_message", "the transcript holds the message"),
    Field::gap(
        "background_tasks",
        "core_turn_end attribute: work still running",
    ),
    Field::dropped(
        "session_crons",
        "scheduled prompts, which run as their own turns",
    ),
];

/// A `SubagentStop` payload's fields beside a `Stop` payload's: the path of the subagent's
/// transcript, which can be empty.
const SUBAGENT_STOP_HOOK: &[Field] = &[Field::dropped(
    "agent_transcript_path",
    "the transcript surface knows the subagent's file",
)];

/// A `StopFailure` payload's own fields.
const STOP_FAILURE_HOOK: &[Field] = &[
    Field::gap("error", "core_turn_end attribute: the error class"),
    Field::dropped(
        "error_details",
        "the transcript's `core_error` holds the detail",
    ),
    Field::dropped("last_assistant_message", "the transcript holds the message"),
];

/// A `SessionEnd` payload's own fields.
const SESSION_END_HOOK: &[Field] = &[Field::column("reason", "core_session_end.reason")];

/// A `SessionStart` payload's own fields.
const SESSION_START_HOOK: &[Field] = &[
    Field::gap(
        "source",
        "core_session.relation: resume, clear, fork or compact",
    ),
    Field::gap("model", "core_session attribute"),
    Field::gap("session_title", "core_session_event attribute on a resume"),
    Field::gap(
        "seconds_since_last_response",
        "core_session_event attribute on a resume",
    ),
    Field::gap("context_tokens", "core_session_event attribute on a resume"),
    Field::gap(
        "prompt_cache_likely_expired",
        "core_session_event attribute on a resume",
    ),
    Field::gap(
        "estimated_cache_write_usd",
        "core_session_event attribute on a resume",
    ),
];

const DIGEST_ONLY: &str = "hook and wait attributes keep only the combined digest when available";
const DIGEST_INPUT: &[Field] = &[
    Field::dropped("tool_name", DIGEST_ONLY),
    Field::dropped("tool_input", DIGEST_ONLY),
];
const DROPPED_INPUT: &[Field] = &[
    Field::dropped("tool_name", "the transcript's tool call holds it"),
    Field::dropped("tool_input", "the transcript's tool call holds it"),
];

/// A tool hook's own fields.
const TOOL_HOOK: &[Field] = &[
    Field::dropped("tool_response", "the transcript's tool result holds it"),
    Field::dropped("mcp_server", "the transcript's tool call holds it"),
    Field::gap("duration_ms", "core_tool_call_end.duration_ms"),
    Field::gap("error", "core_tool_call_end attribute"),
    Field::gap("is_interrupt", "core_tool_call_end.status `cancelled`"),
    Field::dropped("permission_suggestions", UI),
    Field::gap(
        "reason",
        "core_tool_call_decision.permission_decision `deny`, the reason an attribute",
    ),
];

/// A `UserPromptSubmit` payload's own fields.
const PROMPT_HOOK: &[Field] = &[
    Field::dropped("prompt", "the transcript holds the prompt"),
    Field::dropped("session_title", "the title lines hold it"),
    // Set only for a prompt a poll delivered (2.1.325).
    Field::gap(
        "source",
        "core_turn attribute: `poll_event` for a prompt a poll delivered",
    ),
    // The prompt's images and documents, each `{type, media_type, file_path?}` (2.1.357).
    Field::dropped(
        "attachments",
        "the transcript's `user` line holds the prompt's images and documents",
    ),
];

/// A `Notification` payload's own fields.
const NOTIFICATION_HOOK: &[Field] = &[
    Field::gap(
        "notification_type",
        "core_wait start: `permission_prompt`, `idle_prompt` or `agent_needs_input`",
    ),
    Field::dropped("message", "the notification's display text"),
    Field::dropped("title", "the notification's display text"),
];

/// A `PreCompact` or `PostCompact` payload's own fields.
const COMPACT_HOOK: &[Field] = &[
    Field::dropped("trigger", "core_compaction holds it, from the transcript"),
    Field::dropped("custom_instructions", "the person's text for the summary"),
    Field::dropped("compact_summary", "message content the transcript holds"),
];

/// The usage cache's `cachedUsageUtilization` (2.1.312): its windows, each
/// `{utilization, resets_at}`, beside `extra_usage`, windows in dollars and `limits`. The server
/// names its windows and adds new ones, so `utilization` is a keyed object whose keys are window
/// names, and each window keeps its own name.
pub(super) const USAGE: &[Field] = &[
    Field::column("fetchedAtMs", "core_quota_sample.fetched_at"),
    Field::column("accountUuid", "core_quota_sample.account"),
    Field::keyed("utilization"),
    Field::column(
        "utilization.*.utilization",
        "core_quota_sample.used_basis_points",
    ),
    Field::column("utilization.*.resets_at", "core_quota_sample.resets_at"),
    // `extra_usage`'s.
    Field::column(
        "utilization.*.used_credits",
        "core_quota_sample.claude_code_extra_usage_used_cents",
    ),
    Field::dropped(
        "utilization.*.decimal_places",
        "the scale of `used_credits` and `monthly_limit`, which the cents columns are read at",
    ),
    Field::column(
        "utilization.*.is_enabled",
        "core_quota_sample.claude_code_extra_usage_is_enabled",
    ),
    Field::column(
        "utilization.*.disabled_reason",
        "core_quota_sample.claude_code_extra_usage_disabled_reason",
    ),
    Field::column(
        "utilization.*.spend_limit_reached",
        "core_quota_sample.claude_code_extra_usage_is_spend_limit_reached",
    ),
    Field::column(
        "utilization.*.user_disabled",
        "core_quota_sample.claude_code_extra_usage_is_user_disabled",
    ),
    Field::column(
        "utilization.*.monthly_limit",
        "core_quota_sample.claude_code_extra_usage_monthly_limit_cents",
    ),
    Field::column(
        "utilization.*.currency",
        "core_quota_sample.claude_code_extra_usage_currency",
    ),
    // A window in dollars.
    Field::gap("utilization.*.label", "core_quota_sample.window"),
    Field::gap(
        "utilization.*.limit_dollars",
        "core_quota_sample.limit_minor",
    ),
    Field::gap("utilization.*.used_dollars", "core_quota_sample.used_minor"),
    Field::gap(
        "utilization.*.remaining_dollars",
        "core_quota_sample.limit_minor, used_minor",
    ),
    Field::gap("utilization.*.periods", "core_quota_sample rows per period"),
    // `limits`, an array of per-model limits.
    Field::gap("utilization.*[]", "core_quota_sample rows per entry"),
    // Server fields Claude Code passes through unchanged (2.1.312 and 2.1.325 alike). A window
    // given as a bare value is declared by its own name: declaring `utilization.*` itself would
    // cover every field a window adds.
    Field::dropped("utilization.member_dashboard_available", UI),
    Field::gap(
        "utilization.*.can_purchase_credits",
        "core_quota_sample attribute: whether the account can buy credits",
    ),
    Field::gap(
        "utilization.*.can_toggle",
        "core_quota_sample attribute: whether the person can turn the window on or off",
    ),
    Field::gap(
        "utilization.*.credits_ever_enabled",
        "core_quota_sample attribute: whether credits were ever on",
    ),
    Field::gap(
        "utilization.*.disclaimer",
        "core_quota_sample attribute: the server's note on the window",
    ),
    Field::gap(
        "utilization.*.enabled",
        "core_quota_sample attribute: whether the window is on",
    ),
    Field::gap(
        "utilization.*.percent",
        "core_quota_sample.used_basis_points",
    ),
    Field::gap(
        "utilization.*.severity",
        "core_quota_sample attribute: the server's warning level",
    ),
    Field::gap(
        "utilization.*.used.amount_minor",
        "core_quota_sample.used_minor",
    ),
    Field::gap(
        "utilization.*.used.currency",
        "core_quota_sample attribute: the currency of `used_minor`",
    ),
    Field::gap(
        "utilization.*.used.exponent",
        "core_quota_sample attribute: the scale of `used_minor`",
    ),
    // What 2.1.346 adds: `spend`'s credits spent, `extra_usage`'s state, each window's exact
    // figure, `seven_day_breakdown`'s shares by product, and the levels `meter` warns at.
    Field::gap("utilization.*.spent", "core_quota_sample.used_minor"),
    Field::gap(
        "utilization.*.credits_can_pay",
        "core_quota_sample attribute: whether credits can pay past the limit",
    ),
    Field::gap(
        "utilization.*.utilization_precise",
        "core_quota_sample.used_basis_points, unrounded",
    ),
    Field::gap("utilization.*.rows", "core_quota_sample rows per product"),
    Field::gap(
        "utilization.*.as_of",
        "core_quota_sample attribute: when the server counted the shares",
    ),
    Field::gap(
        "utilization.*.window_started_at",
        "core_quota_sample attribute: when the window started",
    ),
    Field::dropped("utilization.*.show_from", UI),
    Field::dropped("utilization.*.warning", UI),
    Field::dropped("utilization.*.critical", UI),
];
