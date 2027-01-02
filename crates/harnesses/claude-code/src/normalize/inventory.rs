//! What each Claude Code stream's records can be (2.1.312 and 2.1.325, and the named additions
//! of later versions), and which normalizer maps or counts each kind. A kind with data a column
//! could hold that no normalizer maps yet is declared unmapped, so it counts as a miss.

mod fields;

use std::borrow::Cow;
use std::sync::{Arc, LazyLock};

use scry_pipeline::{
    FlagCheck, KindDeclaration, RawLog, RawRecord, RawSignal, RuleName, SetupFlag, SkipRule,
    SkippedRecord, StreamInventory, metric_kind,
};
use scry_schema::{
    ClaudeCodeSpanKind, HarnessVersion, HookId, NativeId, NormalizerId, RawTable, RecordKind,
    StreamName,
};
use serde::Deserialize;

use crate::normalize::conversation::{
    self, NOT_RENDERED, READ_HOOKS, REDACTED_PROMPT, ReadEvent, ReadMetric, RenderedAttachment,
};
use crate::normalize::tools;

/// The conversation module's transcript normalizer.
pub(crate) const CONVERSATION_TRANSCRIPT: &str = "claude-code.conversation.transcript";
/// The conversation module's OTel normalizer.
pub(crate) const CONVERSATION_OTEL: &str = "claude-code.conversation.otel";
/// The conversation module's hook normalizer.
pub(crate) const CONVERSATION_HOOK: &str = "claude-code.conversation.hook";
/// The conversation module's OTel metrics normalizer.
pub(crate) const CONVERSATION_METRIC: &str = "claude-code.conversation.metric";
/// The conversation module's usage-cache normalizer.
pub(crate) const CONVERSATION_QUOTA: &str = "claude-code.conversation.quota";
/// The tools module's transcript normalizer.
pub(crate) const TOOLS_TRANSCRIPT: &str = "claude-code.tools.transcript";
/// The tools module's OTel normalizer.
pub(crate) const TOOLS_OTEL: &str = "claude-code.tools.otel";
/// The tools module's hook normalizer.
pub(crate) const TOOLS_HOOK: &str = "claude-code.tools.hook";

/// The source of the transcript kinds no normalizer maps yet, unless one names its own.
const UNMAPPED_KIND_SOURCE: &str = "Claude Code 2.1.312 writes this kind to its transcripts";

/// Session state Claude Code re-appends when it rewrites a session's metadata: no column holds it.
const SESSION_STATE: SkipRule = SkipRule {
    name: RuleName::new("session_state"),
    source: "Claude Code 2.1.312 re-appends the session's state (mode, latches, settings), whose \
             last line wins; 2.1.325 adds `repl-mode`, whose last line wins too, and \
             `resume-head-vouch`, a resume index's checksum (`sessionId` and `sum`), which a \
             resume ignores",
    record: SkippedRecord::SkippedKind,
};
/// The account signed in when Claude Code wrote the session's state. It isn't the account a call
/// bills when an API key or cloud provider runs the call, so each call's OTel events, which name
/// the account or install the call ran on, are the account's source.
const SIGNED_IN_ACCOUNT: SkipRule = SkipRule {
    name: RuleName::new("signed_in_account"),
    source: "Claude Code 2.1.325 re-appends a `session-owner` line, with the signed-in account's \
             `accountUuid` and `organizationUuid`, beside the session's other state, and appends \
             one when the owner changes",
    record: SkippedRecord::SkippedKind,
};
/// File snapshots the editor's undo keeps.
const FILE_HISTORY: SkipRule = SkipRule {
    name: RuleName::new("file_history"),
    source: "Claude Code 2.1.312 writes `file-history-snapshot` and `file-history-delta` lines \
             for its undo",
    record: SkippedRecord::SkippedKind,
};
/// Live progress of a running tool, hook or subagent, whose facts the result lines carry.
const LIVE_PROGRESS: SkipRule = SkipRule {
    name: RuleName::new("live_progress"),
    source: "Claude Code 2.1.312 writes `progress` lines (`agent_progress`, `hook_progress`, \
             `bash_progress`) while a subagent, hook or tool runs",
    record: SkippedRecord::SkippedKind,
};
/// The person's queued text, which reappears as a `user` line or a `queued_command` attachment.
const QUEUED_TEXT: SkipRule = SkipRule {
    name: RuleName::new("queued_text"),
    source: "Claude Code 2.1.312 writes `queue-operation` lines for the person's queued text",
    record: SkippedRecord::SkippedKind,
};
/// The context a resumed or forked session carries over from another session's lines.
const CARRIED_CONTEXT: SkipRule = SkipRule {
    name: RuleName::new("carried_context"),
    source: "Claude Code 2.1.312 writes `content-replacement`, `fork-context-ref` and `summary` \
             lines for carried context; fork lineage comes from `forkedFrom`",
    record: SkippedRecord::SkippedKind,
};
/// The time a terminal session worked on a turn: from its start to its end, less the person's
/// answers to dialogs, each of which has a row.
const TURN_WORKING_TIME: SkipRule = SkipRule {
    name: RuleName::new("turn_working_time"),
    source: "Claude Code 2.1.358, run offline: `system` `turn_duration` with `durationMs` and \
             `messageCount`, after the turn's `stop_hook_summary`; a turn that waited 4.4 s at a \
             permission dialog says 224 ms",
    record: SkippedRecord::SkippedKind,
};
/// A notice shown in the terminal, with no column to hold it.
const TERMINAL_NOTICE: SkipRule = SkipRule {
    name: RuleName::new("terminal_notice"),
    source: "Claude Code 2.1.312 writes this `system` line for a notice it shows in the terminal",
    record: SkippedRecord::SkippedKind,
};
/// A refusal with no fallback, which the refused call's `stop_reason` already records.
const REFUSAL_RECORDED: SkipRule = SkipRule {
    name: RuleName::new("refusal_recorded"),
    source: "Claude Code 2.1.312 writes `model_refusal_no_fallback` for a refusal with no \
             fallback",
    record: SkippedRecord::SkippedKind,
};
/// What a hook run returned beside the line that records the run: a message for the person,
/// which the model never gets and no column holds.
const HOOK_OUTPUT: SkipRule = SkipRule {
    name: RuleName::new("hook_output"),
    source: "Claude Code 2.1.312 writes `hook_system_message` from a run's `systemMessage`, \
             beside the run's own `hook_success` or `hook_blocking_error`, and sends the model \
             nothing for it",
    record: SkippedRecord::SkippedKind,
};
/// A permission hook's decision, which the call's `tool_decision` event carries too.
const HOOK_DECISION_COPY: SkipRule = SkipRule {
    name: RuleName::new("hook_decision_copy"),
    source: "Claude Code 2.1.312 writes `hook_permission_decision` from the decision it sends as \
             the call's `tool_decision` event, with its `decision`, `source` and `tool_use_id`",
    record: SkippedRecord::SkippedKind,
};
/// A call a `PreToolUse` hook deferred to the SDK host, which the `assistant` line records with
/// its arguments; no column holds a deferral.
const DEFERRED_TOOL: SkipRule = SkipRule {
    name: RuleName::new("deferred_tool"),
    source: "Claude Code 2.1.312 writes `hook_deferred_tool` on a `PreToolUse` \
             `permissionDecision` of `defer` in print mode, naming the call's `toolUseID`, \
             `toolName` and `toolInput`",
    record: SkippedRecord::SkippedKind,
};
/// An OTel event that copies what a transcript line records.
pub(crate) const TRANSCRIPT_COPY: SkipRule = SkipRule {
    name: RuleName::new("transcript_copy"),
    source: "code.claude.com/docs/en/monitoring-usage: events mirrored by transcript lines",
    record: SkippedRecord::Copy,
};
/// The `api_retries_exhausted` event Claude Code sends right after the `api_error` event of a
/// request it retried, with the same error, which that event writes or skips.
pub(crate) const RETRIES_EXHAUSTED_COPY: SkipRule = SkipRule {
    name: RuleName::new("retries_exhausted_copy"),
    source: "Claude Code 2.1.312 sends `api_retries_exhausted` right after the `api_error` of a \
             request it tried more than once, with the same `model` and `error`; 2.1.325 sends \
             both with the same keys",
    record: SkippedRecord::SkippedKind,
};
/// The OTel event that opens a hook event's run, whose `hook_execution_complete` repeats it.
const HOOK_START_COPY: SkipRule = SkipRule {
    name: RuleName::new("hook_start_copy"),
    source: "Claude Code 2.1.312 sends `hook_execution_start` with `hook_event`, `hook_name`, \
             `num_hooks`, `managed_only`, `hook_source`, `safe_mode` and `hook_definitions`, and \
             `hook_execution_complete` with the same keys, its counts and `total_duration_ms`",
    record: SkippedRecord::SkippedKind,
};
/// The line that journals a tool call which changes something as it starts, whose `tool_use`
/// block writes the same call. A process killed before it flushes that block, within about
/// 100 ms, leaves the call's hook as its only other record.
const CALL_START_COPY: SkipRule = SkipRule {
    name: RuleName::new("call_start_copy"),
    source: "Claude Code 2.1.357, run offline: `{\"type\":\"call-started\",sessionId,timestamp,\
             toolUseId,name,input,promptUuid,lastRowUuid}`, whose `toolUseId`, `name` and `input` \
             an `assistant` line's `tool_use` block repeats; the call's `PreToolUse` hook and \
             `tool_result` event time it",
    record: SkippedRecord::SkippedKind,
};
/// The line that journals a call the person declined, whose `tool_use` block and `tool_result`
/// write the same call and refusal.
const DECLINED_CALL_COPY: SkipRule = SkipRule {
    name: RuleName::new("declined_call_copy"),
    source: "Claude Code 2.1.358, run offline: `{\"type\":\"declined-call\",sessionId,call:{id,name,\
             input,at,message,fromHost,madeElsewhere,markers}}`, whose `id`, `name` and `input` an \
             `assistant` line's `tool_use` block repeats and whose `message` its `tool_result` does",
    record: SkippedRecord::SkippedKind,
};
/// A record that reports configuration or inventory, with no column to hold it.
const CONFIGURATION: SkipRule = SkipRule {
    name: RuleName::new("configuration"),
    source: "code.claude.com/docs/en/monitoring-usage: configuration and inventory events; \
             Claude Code 2.1.346 also writes `api-request-route` and `plugin_skipped`",
    record: SkippedRecord::SkippedKind,
};

/// The transcript's kinds: a line's `type`, then `/subtype` for a `system` line and
/// `/attachment.type` for an attachment.
pub(crate) static TRANSCRIPT_KINDS: LazyLock<Arc<StreamInventory>> = LazyLock::new(|| {
    let conversation = id(CONVERSATION_TRANSCRIPT);
    let tools = id(TOOLS_TRANSCRIPT);
    let gap = KindDeclaration::Unmapped {
        source: UNMAPPED_KIND_SOURCE,
    };
    let data_flow = KindDeclaration::Unmapped {
        source: "Claude Code 2.1.325 can write `data-flow-records`, `data-flow-incomplete` and \
                 `derived-from` lines",
    };
    // Entities: the conversation module counts each kind its `ReadKind` names and each
    // `RenderedAttachment` kind the tools module doesn't read; the tools module counts each other
    // kind it reads.
    let conversation_kinds = conversation::ReadKind::ALL.map(conversation::ReadKind::as_str);
    let tools_kinds = tools::ReadKind::ALL.map(tools::ReadKind::as_str);
    let conversation_reads = conversation::ReadKind::ALL.map(|read| {
        let name = read.as_str();
        let also = tools_kinds.contains(&name).then(|| tools.clone());
        let fields = fields::conversation_transcript(read);
        (
            kind(name),
            KindDeclaration::read(conversation.clone(), also, fields),
        )
    });
    // A hook run's attachment the model also got as text: the tools module maps every one to its
    // run, so it counts them, and the conversation module writes the text's message.
    let tools_reads = tools::ReadKind::ALL
        .into_iter()
        .filter(|read| !conversation_kinds.contains(&read.as_str()))
        .map(|read| {
            let name = read.as_str();
            let also = RenderedAttachment::parse(name).map(|_| conversation.clone());
            let fields = fields::tools_transcript(read);
            (
                kind(name),
                KindDeclaration::read(tools.clone(), also, fields),
            )
        });
    let rendered_reads = RenderedAttachment::ALL
        .into_iter()
        .filter(|read| !tools_kinds.contains(&read.as_str()))
        .map(|read| {
            let fields = fields::rendered_attachment(read);
            (
                kind(read.as_str()),
                KindDeclaration::read(conversation.clone(), [], fields),
            )
        });
    let mut kinds: Vec<_> = conversation_reads
        .into_iter()
        .chain(tools_reads)
        .chain(rendered_reads)
        .collect();
    kinds.extend([
        // Data a column could hold that no normalizer maps yet: a fallback, session links and
        // ends, and hook runs.
        (kind("system/model_consent_fallback"), gap.clone()),
        (kind("continued-in"), gap.clone()),
        (kind("ended-by-model"), gap.clone()),
        (kind("attachment/async_hook_response_batch"), gap),
        // 2.1.325's data-flow lines: the sessions a session's data came from and its flow records.
        (kind("data-flow-records"), data_flow.clone()),
        (kind("data-flow-incomplete"), data_flow.clone()),
        (kind("derived-from"), data_flow),
        // 2.1.325's text a person spoke on a voice call, an `isMeta` system line.
        (
            system("voice_call_talk"),
            KindDeclaration::Unmapped {
                source: "Claude Code 2.1.325 writes a `system` line of subtype `voice_call_talk`, \
                         with `level` `info`, `isMeta` true, `msgV` 1, `content` and `blocks`",
            },
        ),
        // Kinds that carry nothing a column holds.
        (
            kind("system/model_refusal_no_fallback"),
            KindDeclaration::Skip(REFUSAL_RECORDED),
        ),
        (
            kind("file-history-snapshot"),
            KindDeclaration::Skip(FILE_HISTORY),
        ),
        (
            kind("file-history-delta"),
            KindDeclaration::Skip(FILE_HISTORY),
        ),
        (kind("progress"), KindDeclaration::Skip(LIVE_PROGRESS)),
        (kind("queue-operation"), KindDeclaration::Skip(QUEUED_TEXT)),
        (
            kind("content-replacement"),
            KindDeclaration::Skip(CARRIED_CONTEXT),
        ),
        (
            kind("fork-context-ref"),
            KindDeclaration::Skip(CARRIED_CONTEXT),
        ),
        (kind("summary"), KindDeclaration::Skip(CARRIED_CONTEXT)),
        (
            kind("system/turn_duration"),
            KindDeclaration::Skip(TURN_WORKING_TIME),
        ),
        (kind("call-started"), KindDeclaration::Skip(CALL_START_COPY)),
        (
            kind("declined-call"),
            KindDeclaration::Skip(DECLINED_CALL_COPY),
        ),
        // The session route has no request id or time to tie it to a call.
        (
            kind("api-request-route"),
            KindDeclaration::Skip(CONFIGURATION),
        ),
        (
            kind("session-owner"),
            KindDeclaration::Skip(SIGNED_IN_ACCOUNT),
        ),
    ]);
    kinds.extend([
        (
            attachment("hook_system_message"),
            KindDeclaration::Skip(HOOK_OUTPUT),
        ),
        (
            attachment("hook_permission_decision"),
            KindDeclaration::Skip(HOOK_DECISION_COPY),
        ),
        (
            attachment("hook_deferred_tool"),
            KindDeclaration::Skip(DEFERRED_TOOL),
        ),
    ]);
    kinds.extend(
        [
            "local_command",
            "away_summary",
            "memory_saved",
            "agents_killed",
            "permission_retry",
            "bridge_status",
            "cloud_session_status",
            "scheduled_task_fire",
        ]
        .map(|subtype| (system(subtype), KindDeclaration::Skip(TERMINAL_NOTICE))),
    );
    kinds.extend(
        [
            "last-prompt",
            "tag",
            "mode",
            "permission-mode",
            "isolation-latch",
            "dev-mods",
            "memory-mode",
            "atis-latch",
            "tools-used",
            "history-suppression",
            "attribution-snapshot",
            "bridge-session",
            "observer-ref",
            "agent-color",
            "agent-setting",
            "artifact-comment-monitor",
            "artifact-autoreact-ledger",
            "repl-mode",
            "resume-head-vouch",
        ]
        .map(|name| (kind(name), KindDeclaration::Skip(SESSION_STATE))),
    );
    // Attachments whose lines carry no text for the model (2.1.312 and 2.1.325).
    let not_rendered = [
        "poll_events",
        "project_doc_reads",
        "advisor_stripped",
        "already_read_file",
        "batching_reminder_sent",
        "command_permissions",
        "credential_org",
        "deferred_tools_record",
        "edited_image_file",
        "goal_status",
        "goals",
        "projects_thread_ask",
        "prompt_render_point",
        "prompt_snapshot",
        "secondary_reminder_sent",
        "session_cron_carry",
        "structured_output",
        "teammate_shutdown_batch",
        "thinking_drop",
        "thinking_stripped",
        "tool_host_result_lines",
        "withheld_memory",
        "message_pdf_reads",
        "tool_results_cut",
        "attention_budget",
        "context_efficiency",
        "audio_transcript",
        "autocheckpointing",
        "background_task_status",
        "companion_intro",
        "compaction_reminder",
        "context_tip",
        "current_session_memory",
        "echo_activities",
        "fold_nudge",
        "pen_mode_enter",
        "pen_mode_exit",
        "task_progress",
        "thinking_reminder",
        "todo",
        "ultramemory",
        "ultrawork_request",
        "verify_plan_reminder",
        "document",
        "image",
    ];
    kinds.extend(not_rendered.map(|attachment_type| {
        (
            attachment(attachment_type),
            KindDeclaration::Skip(NOT_RENDERED),
        )
    }));
    Arc::new(StreamInventory::new(
        RawTable::Logs,
        stream(crate::TRANSCRIPT),
        transcript_kind,
        conversation,
        kinds,
    ))
});

/// The OTel log events' kinds: their event name.
pub(crate) static OTEL_KINDS: LazyLock<Arc<StreamInventory>> = LazyLock::new(|| {
    let conversation = id(CONVERSATION_OTEL);
    let tools = id(TOOLS_OTEL);
    let mut kinds: Vec<_> = ReadEvent::ALL
        .map(|event| {
            let declaration =
                KindDeclaration::read(conversation.clone(), [], fields::conversation_otel(event));
            (kind(event.as_str()), declaration)
        })
        .into();
    kinds.extend(tools::ReadEvent::ALL.map(|event| {
        let declaration = KindDeclaration::read(tools.clone(), [], fields::tools_otel(event));
        (kind(event.as_str()), declaration)
    }));
    kinds.extend([
        (
            kind("api_retries_exhausted"),
            KindDeclaration::Skip(RETRIES_EXHAUSTED_COPY),
        ),
        (
            kind("hook_execution_start"),
            KindDeclaration::Skip(HOOK_START_COPY),
        ),
    ]);
    kinds.extend(
        [
            "api_refusal",
            "api_request_body",
            "api_response_body",
            "assistant_response",
            "subagent_completed",
        ]
        .map(|event| (kind(event), KindDeclaration::Skip(TRANSCRIPT_COPY))),
    );
    kinds.extend(
        [
            "permission_mode_changed",
            "skill_activated",
            "at_mention",
            "mcp_server_connection",
            "plugin_installed",
            "plugin_loaded",
            "plugin_skipped",
            "hook_registered",
            "hook_plugin_metrics",
            "auth",
            "internal_error",
            "retention_sweep",
            "managed_settings_resolved",
            "feedback_survey",
            "system_prompt",
            // A tool's definition (`tool_name`, `tool_hash` and `tool`), sent beside
            // `system_prompt` under detailed beta tracing (2.1.325).
            "tool",
            "safety_event",
        ]
        .map(|event| (kind(event), KindDeclaration::Skip(CONFIGURATION))),
    );
    Arc::new(
        StreamInventory::new(
            RawTable::Logs,
            stream(crate::OTEL),
            otel_kind,
            conversation,
            kinds,
        )
        .with_flags([
            (kind("tool_result"), REDACTED_TOOL_DETAILS),
            (kind("user_prompt"), REDACTED_PROMPTS),
        ]),
    )
});

/// A `tool_result` without `tool_input`: with `OTEL_LOG_TOOL_DETAILS` set, every result
/// carries it, so its absence shows the setting off.
const REDACTED_TOOL_DETAILS: FlagCheck = FlagCheck {
    flag: SetupFlag::RedactedToolDetails,
    is_flagged: |record| attribute(record, "tool_input").is_none(),
};

/// A `user_prompt` whose prompt Claude Code redacted because `OTEL_LOG_USER_PROMPTS` is off. It
/// also writes `<REDACTED>` for a prompt it dropped with the setting on, which has length 0.
const REDACTED_PROMPTS: FlagCheck = FlagCheck {
    flag: SetupFlag::RedactedPrompts,
    // 2.1.325 also redacts a machine-origin prompt (a task's notification, a peer's or an
    // observer's) with prompts on while `OTEL_LOG_ASSISTANT_RESPONSES` is off. The event names
    // no origin, so such a prompt flags too; scry's capture plan turns that setting on, so only
    // a setup that turns it off by hand sees it.
    is_flagged: |record| {
        attribute(record, "prompt") == Some(REDACTED_PROMPT)
            && attribute(record, "prompt_length") != Some("0")
    },
};

/// An OTel event's attribute `key`; `None` when it has none or the record is no log event.
fn attribute<'r>(record: &'r RawRecord, key: &str) -> Option<&'r str> {
    let RawSignal::Log(log) = &record.signal else {
        return None;
    };
    log.attributes.get(key).map(String::as_str)
}

/// Cursor can run the same capture command. Its tool calls and sessions aren't Claude Code's.
const CURSOR_HOOK: SkipRule = SkipRule {
    name: RuleName::new("cursor_hook"),
    source: "cursor.com/docs/agent/hooks: these events name Cursor sessions, not Claude Code \
             sessions (`cursor_version` 1.0.0, `conversation_id`, `generation_id`, `session_id`, \
             `workspace_roots`)",
    record: SkippedRecord::SkippedKind,
};
const CURSOR_EVENTS: [&str; 6] = [
    "sessionStart",
    "beforeSubmitPrompt",
    "preToolUse",
    "postToolUse",
    "stop",
    "sessionEnd",
];

/// The hook payloads' kinds: the hook events `scry hook claude-code` runs on
/// (`capture/plan.rs` `HOOK_EVENTS`) and the status line's record. The conversation module reads the hooks it maps (the ends),
/// and the tools module every other, whose payload times a tool call, starts a permission wait or
/// writes nothing. Recognized Cursor payloads are counted separately and skipped.
pub(crate) static HOOK_KINDS: LazyLock<Arc<StreamInventory>> = LazyLock::new(|| {
    let conversation = id(CONVERSATION_HOOK);
    let tools = id(TOOLS_HOOK);
    let events = crate::capture::HOOK_EVENTS
        .into_iter()
        .chain([crate::status_line::STATUS_LINE]);
    let kinds = events.map(|hook| {
        let reader = if READ_HOOKS.contains(&hook) {
            &conversation
        } else {
            &tools
        };
        (
            kind(hook),
            KindDeclaration::read(reader.clone(), [], fields::hook(hook)),
        )
    });
    Arc::new(StreamInventory::new(
        RawTable::Logs,
        stream(crate::HOOK),
        hook_kind,
        tools.clone(),
        kinds.chain(
            CURSOR_EVENTS
                .map(|event| (cursor_hook_kind(event), KindDeclaration::Skip(CURSOR_HOOK))),
        ),
    ))
});

/// The OTel spans' kinds: their span name. Claude Code exports them with enhanced telemetry,
/// which scry's plan turns on. The conversation module maps each span it reads to its
/// `core_claude_code_span` row.
///
/// A span name declared nowhere here counts as unmapped.
pub(crate) static SPAN_KINDS: LazyLock<Arc<StreamInventory>> = LazyLock::new(|| {
    let conversation = id(CONVERSATION_OTEL);
    let reader = conversation.clone();
    let read = ClaudeCodeSpanKind::ALL.iter().map(move |&span| {
        let declaration = KindDeclaration::read(reader.clone(), [], fields::claude_code_span(span));
        (kind(span.as_str()), declaration)
    });
    let skipped = [
        (
            kind("claude_code.tool.execution"),
            KindDeclaration::Skip(TOOL_RESULT_COPY),
        ),
        (
            kind("claude_code.hook"),
            KindDeclaration::Skip(HOOK_COMPLETE_COPY),
        ),
    ];
    Arc::new(StreamInventory::new(
        RawTable::Traces,
        stream(crate::OTEL),
        span_kind,
        conversation,
        read.chain(skipped),
    ))
});

/// The span of a tool call's execution, whose `tool_result` event carries its duration, outcome
/// and error class.
const TOOL_RESULT_COPY: SkipRule = SkipRule {
    name: RuleName::new("tool_result_copy"),
    source: "Claude Code 2.1.312 starts `claude_code.tool.execution` around the tool's run and \
             ends it with `duration_ms`, `success`, `error.type`, `error` and `error_class`; it \
             then sends `tool_result` for the same run, with `tool_use_id`, `success` and \
             `duration_ms`",
    record: SkippedRecord::SkippedKind,
};
/// The span of a hook event's run, sent only under detailed beta tracing, whose
/// `hook_execution_complete` event carries the same counts.
const HOOK_COMPLETE_COPY: SkipRule = SkipRule {
    name: RuleName::new("hook_complete_copy"),
    source: "Claude Code 2.1.312 starts `claude_code.hook` only under \
             `ENABLE_BETA_TRACING_DETAILED` with a `BETA_TRACING_ENDPOINT`, and ends it with the \
             counts of successes, blocks, non-blocking errors and cancels right after it sends \
             `hook_execution_complete` with the same counts and `total_duration_ms`",
    record: SkippedRecord::SkippedKind,
};

/// The OTel metrics' kinds: their metric name. Every metric of 2.1.325 is a counter, so only the
/// sum table holds its points. The conversation module maps the two no other surface records to
/// `core_session_metric` rows; every other is a copy of what its owning surface records.
pub(crate) static METRIC_KINDS: LazyLock<Arc<StreamInventory>> = LazyLock::new(|| {
    let conversation = id(CONVERSATION_METRIC);
    let read = ReadMetric::ALL.map(|metric| {
        let fields = fields::conversation_metric(metric);
        (
            kind(metric.as_str()),
            KindDeclaration::read(conversation.clone(), [], fields),
        )
    });
    let copies = [
        ("claude_code.session.count", SESSION_COUNT_COPY),
        ("claude_code.token.usage", TOKEN_USAGE_COPY),
        ("claude_code.cost.usage", COST_USAGE_COPY),
        ("claude_code.commit.count", COMMIT_COUNT_COPY),
        ("claude_code.pull_request.count", PULL_REQUEST_COUNT_COPY),
        ("claude_code.code_edit_tool.decision", EDIT_DECISION_COPY),
    ]
    .map(|(name, rule)| (kind(name), KindDeclaration::Skip(rule)));
    Arc::new(StreamInventory::new(
        RawTable::MetricsSum,
        stream(crate::OTEL),
        metric_kind,
        conversation,
        read.into_iter().chain(copies),
    ))
});

/// A process start, whose session the transcript's lines write to `core_session`, a resume
/// with its `relation`.
const SESSION_COUNT_COPY: SkipRule = SkipRule {
    name: RuleName::new("session_count_copy"),
    source: "Claude Code 2.1.312 and 2.1.325 count one, with its `start_type`, per process start; \
             the transcript's lines write the session",
    record: SkippedRecord::SkippedKind,
};
/// A request's token buckets, which its transcript `assistant` lines write to `core_llm_call`,
/// with the cache writes split by lifetime.
const TOKEN_USAGE_COPY: SkipRule = SkipRule {
    name: RuleName::new("token_usage_copy"),
    source: "Claude Code 2.1.312 and 2.1.325 add each request's four buckets beside its cost; the \
             transcript's `assistant` lines' `usage` writes the call's buckets",
    record: SkippedRecord::SkippedKind,
};
/// A request's price, which its `api_request` event's `cost_usd` writes to
/// `core_llm_call_otel`.
const COST_USAGE_COPY: SkipRule = SkipRule {
    name: RuleName::new("cost_usage_copy"),
    source: "Claude Code 2.1.312 adds each request's price as it streams, which the request's \
             `api_request` event sends as `cost_usd`",
    record: SkippedRecord::SkippedKind,
};
/// A `git commit` shell call that exited 0, which `core_tool_call_shell` parses and
/// `core_tool_call_end` ends.
const COMMIT_COUNT_COPY: SkipRule = SkipRule {
    name: RuleName::new("commit_count_copy"),
    source: "Claude Code 2.1.312 counts a Bash `git commit` that exits 0; the call's transcript \
             lines write its shell parse and exit",
    record: SkippedRecord::SkippedKind,
};
/// A pull request created by a shell call, which the transcript's `pr-link` line writes to
/// `core_artifact`.
const PULL_REQUEST_COUNT_COPY: SkipRule = SkipRule {
    name: RuleName::new("pull_request_count_copy"),
    source: "Claude Code 2.1.312 and 2.1.325 count one after `gh pr create`, `glab mr create` or \
             a `POST …/pulls` exits 0; the transcript's `pr-link` line writes the pull request",
    record: SkippedRecord::SkippedKind,
};
/// A permission decision on a file edit, which the `tool_decision` event sent beside it writes to
/// `core_tool_call_decision`.
const EDIT_DECISION_COPY: SkipRule = SkipRule {
    name: RuleName::new("edit_decision_copy"),
    source: "Claude Code 2.1.312 and 2.1.325 count a decision on Edit, Write or NotebookEdit \
             whenever they send its `tool_decision` event",
    record: SkippedRecord::SkippedKind,
};

/// The usage cache's one kind.
pub(crate) static QUOTA_KINDS: LazyLock<Arc<StreamInventory>> = LazyLock::new(|| {
    let quota = id(CONVERSATION_QUOTA);
    Arc::new(StreamInventory::new(
        RawTable::Logs,
        stream(crate::QUOTA),
        quota_kind,
        quota.clone(),
        [(
            kind(USAGE),
            KindDeclaration::read(quota, [], fields::USAGE.into()),
        )],
    ))
});

/// The kind of every usage-cache record.
const USAGE: &str = "usage";

/// The id `normalizer` spells, one of the ids above.
pub(crate) fn id(normalizer: &str) -> NormalizerId {
    normalizer.parse().expect("a valid normalizer id")
}

fn stream(name: &str) -> StreamName {
    name.parse().expect("a valid stream name")
}

fn kind(name: &str) -> RecordKind {
    name.parse().expect("a declared kind is valid")
}

fn system(subtype: &str) -> RecordKind {
    kind(&format!("system/{subtype}"))
}

fn attachment(name: &str) -> RecordKind {
    kind(&format!("attachment/{name}"))
}

/// The fields a transcript line's kind is read from.
#[derive(Deserialize)]
struct LineKind<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    #[serde(default, borrow)]
    subtype: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    attachment: Option<AttachmentKind<'a>>,
}

#[derive(Deserialize)]
struct AttachmentKind<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
}

/// A transcript line's kind, as [`TRANSCRIPT_KINDS`] names it; `None` when the line doesn't
/// parse.
pub(crate) fn transcript_kind(record: &RawRecord) -> Option<RecordKind> {
    let RawSignal::Log(log) = &record.signal else {
        return None;
    };
    let line = serde_json::from_str::<LineKind<'_>>(&log.body).ok()?;
    let name = match (line.kind.as_ref(), line.subtype, line.attachment) {
        ("system", Some(subtype), _) => format!("system/{subtype}"),
        ("attachment", _, Some(attachment)) => format!("attachment/{}", attachment.kind),
        (other, _, _) => other.to_owned(),
    };
    name.parse().ok()
}

fn span_kind(record: &RawRecord) -> Option<RecordKind> {
    let RawSignal::Span(span) = &record.signal else {
        return None;
    };
    span.name.parse().ok()
}

fn otel_kind(record: &RawRecord) -> Option<RecordKind> {
    let RawSignal::Log(log) = &record.signal else {
        return None;
    };
    event_name(log).parse().ok()
}

/// An OTel event's name: `event.name`, else the record's name without its `claude_code.`
/// prefix.
pub(crate) fn event_name(log: &RawLog) -> &str {
    log.attributes.get("event.name").map_or_else(
        || {
            let name = log.event_name.as_str();
            name.strip_prefix("claude_code.").unwrap_or(name)
        },
        String::as_str,
    )
}

/// The fields a hook payload's kind is read from.
#[derive(Deserialize)]
struct HookKind<'a> {
    #[serde(borrow)]
    hook_event_name: Cow<'a, str>,
}

/// Only the common envelope distinguishes a Cursor event from an unknown Claude Code hook.
/// Keep this envelope and the checks in `hook_kind` in sync with
/// `deploy/data-health/metrics/c2-logs-named.sql`, which reads hooks before normalization.
#[derive(Deserialize)]
struct CursorHook {
    #[serde(rename = "cursor_version")]
    _version: HarnessVersion,
    #[serde(rename = "conversation_id")]
    _conversation: NativeId,
    #[serde(rename = "generation_id")]
    _generation: NativeId,
    #[serde(rename = "session_id")]
    _session: NativeId,
    workspace_roots: Vec<String>,
    prompt_id: Option<serde::de::IgnoredAny>,
}

const CURSOR_PREFIX: &str = "cursor/";

fn cursor_hook_kind(event: &str) -> RecordKind {
    kind(&format!("{CURSOR_PREFIX}{event}"))
}

fn hook_kind(record: &RawRecord) -> Option<RecordKind> {
    let RawSignal::Log(log) = &record.signal else {
        return None;
    };
    let hook = serde_json::from_str::<HookKind<'_>>(&log.body).ok()?;
    let event = hook.hook_event_name.as_ref();
    // A literal event name must never select the foreign hook rule on its own.
    if event.starts_with(CURSOR_PREFIX) || event.starts_with("hook/") {
        return format!("hook/{event}").parse().ok();
    }
    if CURSOR_EVENTS.contains(&event)
        && let Ok(cursor) = serde_json::from_str::<CursorHook>(&log.body)
        && cursor.prompt_id.is_none()
        && !cursor.workspace_roots.is_empty()
        && cursor.workspace_roots.iter().all(|root| !root.is_empty())
    {
        log.attributes
            .get(scry_pipeline::envelope::HOOK_ID)?
            .parse::<HookId>()
            .ok()?;
        return Some(cursor_hook_kind(event));
    }
    event.parse().ok()
}

fn quota_kind(record: &RawRecord) -> Option<RecordKind> {
    matches!(record.signal, RawSignal::Log(_)).then(|| kind(USAGE))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use scry_pipeline::{Normalized, RawSpanEvent, RecordOutcome, envelope, test_util};
    use scry_schema::{CoreRow, CoreTable, HarnessKind};

    use serde_json::{Value, json};

    use super::*;
    use crate::fixture::{Fixture, log_record, merge};
    use crate::normalize::conversation::records::{
        harness_normalizers, hook, is_declared_gap, otlp, outcome, point, received, record, span,
        transcript,
    };

    /// Every record of the fixture: its transcripts, the OTLP logs and the hook payloads.
    fn fixture_records() -> Vec<RawRecord> {
        let fixture = Fixture::new();
        let mut records = transcript(&fixture.main.lines);
        records.extend(transcript(&fixture.subagent.lines));
        records.extend(transcript(&fixture.fork.lines));
        records.extend(otlp(&fixture.otlp_logs));
        records.extend(
            fixture
                .hooks
                .iter()
                .zip(1..)
                .map(|(payload, run)| hook(&payload.body, &format!("h-{run}"), received())),
        );
        records
    }

    #[test]
    fn every_fixture_record_is_of_a_declared_kind() {
        for record in fixture_records() {
            let inventory = test_util::inventory_of(&harness_normalizers(), &record);
            let kind = inventory.kind_of(&record);
            let declaration = kind.as_ref().and_then(|kind| inventory.declaration(kind));
            assert!(declaration.is_some(), "{} {kind:?}", record.stream);
        }
    }

    #[test]
    fn a_fixture_otel_event_keeps_the_resource_it_was_exported_under() {
        let records = otlp(&Fixture::new().otlp_logs);
        let resources: BTreeSet<Vec<&str>> = records
            .iter()
            .map(|record| record.resource.keys().map(String::as_str).collect())
            .collect();
        assert_eq!(
            resources,
            BTreeSet::from([vec!["service.name", "service.version"]])
        );
    }

    /// A record of each read kind the fixture sessions don't write, built as 2.1.325 writes it,
    /// so the field check reads every read kind.
    fn unfixtured_records() -> Vec<RawRecord> {
        let system = |subtype: &str, fields: Value| {
            let mut line = json!({
                "type": "system", "subtype": subtype, "uuid": "f-1", "parentUuid": "u-1",
                "isSidechain": false, "sessionId": "s-1", "cwd": "/work/demo", "entrypoint": "cli",
                "version": "2.1.325", "gitBranch": "main", "userType": "external",
                "timestamp": "2026-11-02T17:00:02.000Z", "level": "warning", "content": "",
                "originalModel": "claude-opus-5-5", "fallbackModel": "claude-sonnet-5-5",
            });
            merge(&mut line, fields);
            record(crate::TRANSCRIPT, &line.to_string(), 0)
        };
        let usage = json!({
            "fetchedAtMs": 1_793_638_800_000_i64,
            "accountUuid": "00000000-0000-4000-8000-000000000001",
            "utilization": {
                "five_hour": { "utilization": 42, "resets_at": "2026-11-02T20:00:00Z" },
                "extra_usage": { "is_enabled": true, "used_credits": 1234, "decimal_places": 2 },
                "credits": {
                    "can_purchase_credits": true, "can_toggle": true,
                    "credits_ever_enabled": false, "disclaimer": "Credits renew monthly.",
                    "enabled": true, "percent": 12, "severity": "info",
                    "used": { "amount_minor": 1200, "currency": "USD", "exponent": 2 },
                },
            },
        });
        let mut records = vec![
            system("model_fallback", json!({ "trigger": "overloaded" })),
            system(
                "model_refusal_fallback",
                json!({
                    "scope": "session", "apiRefusalExplanation": "Synthetic.",
                    "apiRefusalCyberVerification": "required", "sawCyberRefusal": true,
                    "provisional": true, "refusedUserMessageUuid": "u-0",
                    "retractedMessageUuids": ["a-0"],
                }),
            ),
            log_record(crate::QUOTA, &usage.to_string(), &[], received()),
        ];
        records.extend(unfixtured_conversation_lines());
        records.push(unfixtured_mid_turn_prompt());
        records.extend(unfixtured_events());
        records.extend(unfixtured_hooks());
        records.extend(unfixtured_attachments());
        records.push(unfixtured_llm_request());
        records.extend(unfixtured_spans());
        records.extend(unfixtured_metrics());
        records.extend(unfixtured_2_1_357_records());
        records.extend(unfixtured_2_1_358_lines());
        records
    }

    /// The fields 2.1.358 adds to transcript lines, as it wrote them in offline runs.
    fn unfixtured_2_1_358_lines() -> Vec<RawRecord> {
        let line = |fields: Value| {
            let mut line = json!({
                "uuid": "n-2", "sessionId": "s-1", "session_id": "s-0",
                "timestamp": "2026-12-24T13:15:00.000Z", "version": "2.1.358",
            });
            merge(&mut line, fields);
            record(crate::TRANSCRIPT, &line.to_string(), 0)
        };
        vec![
            line(json!({
                "type": "user", "isMeta": true, "rowSource": "hook", "hookText": true,
                "hookTextLead": "The text below is the output of a hook, not a message from the user.",
                "hookFeedback": { "event": "Stop", "text_at": 20 }, "promptStopEndsTurn": true,
                "message": { "role": "user", "content": "Stop hook feedback:\nCheck again." },
            })),
            line(json!({
                "type": "user", "toolDenialByPerson": true, "feedbackTyped": true,
                "toolInputInvalid": true, "executedInput": { "sources": ["settings-hook"] },
                "toolRefusal": { "advice": "IMPORTANT: ", "only_names_call": true },
                "message": { "role": "user", "content": [
                    { "type": "tool_result", "tool_use_id": "toolu_1", "content": "No.", "is_error": true },
                ] },
            })),
            line(json!({
                "type": "user", "planContent": "# Plan", "planFeedback": "and test", "refusalRetry": true,
                "textAuthors": [{ "author": "pressed", "block": 0, "from": 0, "to": 6, "sum": "a3f2" }],
                "spokenOnCall": { "lineUuids": ["l-1"] },
                "message": { "role": "user", "content": "# Plan and test" },
            })),
            line(json!({
                "type": "assistant",
                "message": { "id": "msg_2", "role": "assistant", "content": [{ "type": "text", "text": "Done." }] },
            })),
            line(json!({
                "type": "system", "subtype": "informational", "preventContinuation": true,
                "content": "UserPromptSubmit operation blocked by hook:\nNo.\n\nOriginal prompt: Go.",
                "promptHookNotice": { "kind": "blocked", "event": "UserPromptSubmit", "reasonAt": 44 },
                "promptSubmitEnding": {
                    "ending": { "kind": "blocked_by_hook", "reason": "No." }, "promptKept": false,
                },
            })),
            line(json!({ "type": "system", "subtype": "stop_hook_summary", "hookCount": 0 })),
            line(json!({
                "type": "attachment", "isSidechain": false,
                "attachment": {
                    "type": "max_turns_reached", "maxTurns": 1, "turnCount": 2, "exitCommitted": false,
                },
            })),
            line(json!({
                "type": "attachment",
                "attachment": { "type": "hook_success", "hookEvent": "PostToolBatch", "accountMemoryBatch": false },
            })),
            record(
                crate::TRANSCRIPT,
                &json!({
                    "type": "worktree-state", "sessionId": "s-1",
                    "worktreeSession": { "originalCwd": "/work/demo", "extensionRoot": "/work/demo" },
                })
                .to_string(),
                0,
            ),
        ]
    }

    /// The fields 2.1.346 to 2.1.357 add, each on a record of its kind, in the form those
    /// versions write.
    fn unfixtured_2_1_357_records() -> Vec<RawRecord> {
        let mut records = unfixtured_2_1_357_lines();
        records.extend(unfixtured_2_1_357_telemetry());
        records.extend(unfixtured_2_1_357_payloads());
        records
    }

    /// The transcript lines of [`unfixtured_2_1_357_records`].
    fn unfixtured_2_1_357_lines() -> Vec<RawRecord> {
        let line = |fields: Value| {
            let mut line = json!({
                "uuid": "n-1", "sessionId": "s-1", "timestamp": "2026-12-23T17:00:02.000Z",
                "version": "2.1.357", "toolLimits": { "tools": ["Read"], "disallowedTools": ["Edit"] },
            });
            merge(&mut line, fields);
            record(crate::TRANSCRIPT, &line.to_string(), 0)
        };
        vec![
            line(json!({
                "type": "assistant", "requestId": "req_1", "effort": "high", "perTurnEffort": "high",
                "serverClassifierRequest": "c-1", "staysIfReplyIsCut": true,
                "namesPlanFile": "in_default_directory", "failedResponseHadNoToolCall": true,
                "apiErrorType": "invalid_request_error",
                "message": {
                    "model": "claude-opus-5-5", "stop_reason": "end_turn",
                    "usage": { "output_tokens": 40, "output_tokens_details": { "thinking_tokens": 12 } },
                },
            })),
            line(json!({
                "type": "user", "promptId": "p-1", "turnPromptId": "p-1", "sentAtMs": 1_797_970_000_000_i64,
                "rowSource": "local", "brief": "asked", "ownNote": true, "interruptedByCancel": true,
                "toolCallEnded": "stopped_during_run", "toolResultScreened": false,
                "toolResultWriteKind": "create",
                "toolResultFileRefusal": { "reason": "not_read", "bytes": 12, "matches": 2 },
                "message": { "role": "user", "content": "Go on." },
            })),
            line(json!({
                "type": "attachment", "placement": "where_stored",
                "attachment": { "type": "queued_command", "prompt": "Go on.", "rowSource": "recorded" },
            })),
            line(json!({
                "type": "system", "subtype": "stop_hook_summary", "hookErrors": ["exit 1"],
                "failedHookErrorIndexes": [0],
            })),
            record(
                crate::TRANSCRIPT,
                &json!({
                    "type": "api-request", "id": "apireq_1", "sessionId": "s-1", "echoWireToolInputs": true,
                    "thread": { "type": "continue", "previous_message_id": "msg_1" },
                })
                .to_string(),
                0,
            ),
        ]
    }

    /// The events, spans and metric point of [`unfixtured_2_1_357_records`].
    fn unfixtured_2_1_357_telemetry() -> Vec<RawRecord> {
        let event = |attributes: &[(&str, &str)]| {
            let session = [
                ("session.id", "s-1"),
                ("canonical_model", "claude-opus-5-5"),
            ];
            let attributes: Vec<_> = session.iter().chain(attributes).copied().collect();
            log_record(crate::OTEL, "", &attributes, received())
        };
        let request_span = [
            ("session.id", "s-1"),
            ("request_id", "req_1"),
            ("gen_ai.response.id", "msg_1"),
            ("canonical_model", "claude-opus-5-5"),
            ("cost_usd", "0.05"),
            ("cache_outcome", "cold"),
            ("cache_miss_cause", "ttl_expired_5m"),
            ("cache_ttl", "5m"),
            ("effort", "high"),
            ("error.type", "invalid_request_error"),
            ("gen_ai.conversation.compacted", "true"),
            ("gen_ai.operation.name", "chat"),
            ("gen_ai.request.max_tokens", "128000"),
            ("gen_ai.request.reasoning.level", "high"),
            ("gen_ai.request.stream", "true"),
            ("gen_ai.response.model", "claude-opus-5-5"),
            ("gen_ai.response.time_to_first_chunk", "1.2"),
            ("gen_ai.tool.definitions", "[]"),
            ("gen_ai.usage.input_tokens", "130"),
            ("gen_ai.usage.output_tokens", "40"),
            ("gen_ai.usage.cache_read.input_tokens", "100"),
            ("gen_ai.usage.cache_write.input_tokens", "20"),
            ("gen_ai.usage.reasoning.output_tokens", "12"),
            ("server.address", "api.example.com"),
            ("server.port", "443"),
        ];
        vec![
            event(&[
                ("event.name", "api_request"),
                ("request_id", "req_1"),
                ("request_status", "cancelled"),
                ("effort", "high"),
                ("cache_outcome", "cold"),
                ("cache_miss_cause", "ttl_expired_5m"),
                ("cache_ttl", "5m"),
                ("context_window_size", "1000000"),
            ]),
            event(&[("event.name", "api_error"), ("model", "claude-opus-5-5")]),
            event(&[
                ("event.name", "tool_decision"),
                ("model", "claude-opus-5-5"),
            ]),
            span(ClaudeCodeSpanKind::LlmRequest.as_str(), &request_span),
            span(
                ClaudeCodeSpanKind::Tool.as_str(),
                &[("session.id", "s-1"), ("gen_ai.tool.type", "function")],
            ),
            span(
                ClaudeCodeSpanKind::PermissionCheck.as_str(),
                &[
                    ("session.id", "s-1"),
                    ("tool_use_id", "toolu_1"),
                    ("gen_ai.tool.call.id", "toolu_1"),
                    ("tool_name", "Bash"),
                    ("tool_name_safe", "Bash"),
                ],
            ),
            span(
                ClaudeCodeSpanKind::Interaction.as_str(),
                &[
                    ("session.id", "s-1"),
                    ("error.type", "invalid_request_error"),
                ],
            ),
            point(
                "claude_code.lines_of_code.count",
                3.0,
                &[
                    ("type", "added"),
                    ("model", "claude-opus-5-5"),
                    ("canonical_model", "claude-opus-5-5"),
                ],
            ),
        ]
    }

    /// The hook payloads and quota answer of [`unfixtured_2_1_357_records`].
    fn unfixtured_2_1_357_payloads() -> Vec<RawRecord> {
        let model = json!({
            "session_id": "s-1", "model": "claude-opus-5-5",
            "context_window": { "context_window_size": 1_000_000 },
        });
        let payload = |event: &str, fields: Value| {
            let mut body = model.clone();
            merge(&mut body, json!({ "hook_event_name": event }));
            merge(&mut body, fields);
            hook(&body.to_string(), "h-2.1.357", received())
        };
        let usage = json!({
            "fetchedAtMs": 1_797_970_000_000_i64,
            "utilization": {
                "member_dashboard_available": false,
                "five_hour": { "utilization": 30, "utilization_precise": 29.6 },
                "extra_usage": { "credits_can_pay": "unknown" },
                "spend": { "spent": { "credits": { "amount_minor": 1200, "exponent": 2 } } },
                "meter": { "show_from": 70, "warning": 75, "critical": 90 },
                "seven_day_breakdown": {
                    "as_of": "2026-12-23T17:00:00Z", "window_started_at": "2026-12-20T17:00:00Z",
                    "rows": [{ "key": "chat", "display_name": "Chats", "percent": 100, "percent_of_limit": 4 }],
                },
            },
        });
        vec![
            payload("PreToolUse", json!({ "tool_use_id": "toolu_1" })),
            payload("PostToolUse", json!({ "tool_use_id": "toolu_1" })),
            payload("Stop", json!({})),
            payload("SubagentStop", json!({ "agent_id": "a-1" })),
            payload(
                "StopFailure",
                json!({ "error": "unknown", "last_assistant_message": "API Error: 400." }),
            ),
            hook(
                &json!({
                    "session_id": "s-1", "hook_event_name": "UserPromptSubmit", "prompt": "Look.",
                    "attachments": [
                        { "type": "image", "media_type": "image/png", "file_path": "/work/demo/a.png" },
                        { "type": "document", "media_type": "text/plain" },
                    ],
                })
                .to_string(),
                "h-2.1.357",
                received(),
            ),
            log_record(crate::QUOTA, &usage.to_string(), &[], received()),
        ]
    }

    #[test]
    fn a_tool_calls_start_line_is_skipped_as_a_copy_of_its_tool_use_block() {
        let line = json!({
            "type": "call-started", "sessionId": "s-1", "timestamp": "2026-12-23T17:00:02.000Z",
            "toolUseId": "toolu_1", "name": "Bash", "input": { "command": "make" },
            "promptUuid": "u-1", "lastRowUuid": "u-1",
        });
        assert_eq!(
            outcome(&record(crate::TRANSCRIPT, &line.to_string(), 0)),
            RecordOutcome::Skipped(CALL_START_COPY)
        );
    }

    #[test]
    fn a_declined_calls_line_is_skipped_as_a_copy_of_its_tool_use_block_and_result() {
        let line = json!({
            "type": "declined-call", "sessionId": "s-1",
            "call": {
                "id": "toolu_1", "name": "Bash", "input": { "command": "make" },
                "at": "2026-12-24T13:15:42.982Z", "fromHost": false, "madeElsewhere": false,
                "message": "The user doesn't want to proceed with this tool use.", "markers": [],
            },
        });
        assert_eq!(
            outcome(&record(crate::TRANSCRIPT, &line.to_string(), 0)),
            RecordOutcome::Skipped(DECLINED_CALL_COPY)
        );
    }

    /// A `user_prompt` event with the attributes 2.1.325 adds, which the fixture's prompts don't
    /// carry.
    fn unfixtured_mid_turn_prompt() -> RawRecord {
        // A queued prompt delivered inside a turn, with the provider and, under an OAuth login,
        // the plan.
        let mid_turn_prompt = [
            ("event.name", "user_prompt"),
            ("session.id", "s-1"),
            ("event.timestamp", "2026-11-02T17:00:03.000Z"),
            ("event.sequence", "8"),
            ("prompt", "Also rename its test."),
            ("prompt_length", "21"),
            ("message.uuid", "q-0"),
            ("delivery.mode", "mid_turn"),
            ("anthropic.provider", "firstParty"),
            ("anthropic.custom_base_url", "false"),
            ("anthropic.plan", "max"),
            ("anthropic.seat_type", "premium"),
        ];
        log_record(crate::OTEL, "", &mid_turn_prompt, received())
    }

    /// An `assistant` and a `user` line with the keys 2.1.325 adds, which the fixture sessions'
    /// lines don't carry.
    fn unfixtured_conversation_lines() -> Vec<RawRecord> {
        let conversation_line = |fields: Value| {
            let mut line = json!({
                "uuid": "c-1", "parentUuid": "u-1", "isSidechain": false, "sessionId": "s-1",
                "cwd": "/work/demo", "entrypoint": "cli", "version": "2.1.325",
                "gitBranch": "main", "userType": "external",
                "timestamp": "2026-11-02T17:00:02.000Z",
            });
            merge(&mut line, fields);
            record(crate::TRANSCRIPT, &line.to_string(), 0)
        };
        vec![
            conversation_line(json!({
                "type": "assistant", "requestId": "req_1",
                "requestHookChanged": { "record": "apireq_1", "what": ["body"] },
                "requestNotRecorded": true, "madeBy": "model", "promptCacheRequested": "5m",
                "toolInputStreamMs": 40, "serverClassifierContextWithheld": true,
                "message": {
                    "id": "msg_1", "type": "message", "role": "assistant",
                    "model": "claude-opus-5-5", "content": [{ "type": "text", "text": "Done." }],
                    "stop_reason": "end_turn", "usage": { "input_tokens": 3, "output_tokens": 1 },
                },
            })),
            conversation_line(json!({
                "type": "user", "toolDenialKind": "permission-rule", "toolDenialAfterRun": true,
                "toolDenialBeforeRun": true,
                "toolDenialFromHost": true, "holdsPersonsWords": true,
                "mcpCallNotReadOnly": true, "connectorFileLines": 12,
                "toolResultTypedCommand": "/review",
                "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "toolu_1", "content": "Blocked.", "is_error": true }] },
            })),
        ]
    }

    /// A point of each read metric, as 2.1.325 sends it.
    fn unfixtured_metrics() -> Vec<RawRecord> {
        vec![
            point("claude_code.active_time.total", 3.0, &[("type", "cli")]),
            point(
                "claude_code.lines_of_code.count",
                3.0,
                &[("type", "added"), ("model", "claude-opus-5-5")],
            ),
        ]
    }

    /// A line of each attachment type that can hold text for the model and that only the
    /// conversation module reads, with the text, as 2.1.312 stores it; the fixture holds the hook
    /// runs' lines.
    fn unfixtured_attachments() -> Vec<RawRecord> {
        RenderedAttachment::ALL
            .map(RenderedAttachment::as_str)
            .into_iter()
            .filter(|name| tools::ReadKind::parse(name).is_none())
            .map(|name| {
                let attachment_type = name.strip_prefix("attachment/").expect("an attachment kind");
                let line = json!({
                    "type": "attachment", "uuid": "a-1", "parentUuid": "u-1", "isSidechain": false,
                    "sessionId": "s-1", "cwd": "/work/demo", "entrypoint": "cli",
                    "version": "2.1.325", "gitBranch": "main", "userType": "external",
                    "timestamp": "2026-11-02T17:00:02.000Z",
                    "attachment": { "type": attachment_type },
                    "rendered": [{ "content": "<system-reminder>\nSynthetic.\n</system-reminder>" }],
                    "renderedRole": "system",
                });
                record(crate::TRANSCRIPT, &line.to_string(), 0)
            })
            .collect()
    }

    #[test]
    fn a_line_with_text_for_the_model_is_one_injected_message() {
        let normalizers = harness_normalizers();
        for record in unfixtured_attachments() {
            let injected: Vec<_> = test_util::rows(&normalizers, &record)
                .into_iter()
                .filter_map(|row| match row {
                    CoreRow::Message(message) => Some(message.is_injected),
                    _ => None,
                })
                .collect();
            let kind = TRANSCRIPT_KINDS.kind_of(&record);
            assert_eq!(
                (outcome(&record), injected),
                (RecordOutcome::Mapped, vec![Some(true)]),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn a_line_with_no_text_for_the_model_is_skipped_as_not_rendered() {
        let cases = [
            "poll_events",
            "already_read_file",
            "withheld_memory",
            "edited_image_file",
            "goals",
            "attention_budget",
            "task_progress",
            "audio_transcript",
            "document",
        ];
        for attachment_type in cases {
            let line = json!({
                "type": "attachment", "uuid": "a-1", "sessionId": "s-1",
                "timestamp": "2026-11-02T17:00:02.000Z",
                "attachment": { "type": attachment_type },
            });
            assert_eq!(
                outcome(&record(crate::TRANSCRIPT, &line.to_string(), 0)),
                RecordOutcome::Skipped(NOT_RENDERED),
                "{attachment_type}"
            );
        }
    }

    #[test]
    fn a_session_owner_line_is_skipped_as_the_signed_in_account() {
        // As 2.1.325 re-appends it, with no time.
        let line = json!({
            "type": "session-owner", "accountUuid": "00000000-0000-4000-8000-000000000001",
            "organizationUuid": "00000000-0000-4000-8000-000000000002", "sessionId": "s-1",
        });
        assert_eq!(
            outcome(&record(crate::TRANSCRIPT, &line.to_string(), 0)),
            RecordOutcome::Skipped(SIGNED_IN_ACCOUNT)
        );
    }

    #[test]
    fn a_session_route_and_a_skipped_plugin_count_as_configuration() {
        let route = json!({
            "type": "api-request-route", "sessionId": "s-1",
            "provider": "anthropic", "credential": "login",
        });
        let plugin = [
            ("event.name", "plugin_skipped"),
            ("session.id", "s-1"),
            ("plugin.name", "demo"),
            ("reason", "disabled"),
        ];
        assert_eq!(
            outcome(&record(crate::TRANSCRIPT, &route.to_string(), 0)),
            RecordOutcome::Skipped(CONFIGURATION)
        );
        assert_eq!(
            counted_event(&plugin),
            (RecordOutcome::Skipped(CONFIGURATION), None)
        );
    }

    fn cursor_payload(event: &str) -> Value {
        json!({
            "hook_event_name": event, "cursor_version": "1.0.0", "workspace_roots": ["/work/demo"],
            "conversation_id": "c-1", "generation_id": "g-1", "session_id": "s-1",
        })
    }

    #[test]
    fn cursor_hooks_count_once_by_event_without_writing_claude_code_rows() {
        let normalizers = harness_normalizers();
        assert_eq!(
            BTreeSet::from(CURSOR_EVENTS),
            BTreeSet::from([
                "sessionStart",
                "beforeSubmitPrompt",
                "preToolUse",
                "postToolUse",
                "stop",
                "sessionEnd",
            ])
        );
        for event in CURSOR_EVENTS {
            let raw = hook(&cursor_payload(event).to_string(), "h-1", received());
            let counted = test_util::counted(&normalizers, &raw);
            assert_eq!(counted.kind, Some(kind(&format!("cursor/{event}"))));
            assert_eq!(counted.outcome, RecordOutcome::Skipped(CURSOR_HOOK));
            assert_eq!(test_util::rows(&normalizers, &raw), Vec::<CoreRow>::new());
        }
    }

    #[test]
    fn literal_hook_names_cannot_collide_with_a_cursor_event_or_each_other() {
        for event in ["cursor/sessionStart", "hook/cursor/sessionStart"] {
            let raw = hook(&cursor_payload(event).to_string(), "h-1", received());
            assert_eq!(hook_kind(&raw), Some(kind(&format!("hook/{event}"))));
            assert_eq!(outcome(&raw), RecordOutcome::Unmapped);
        }
    }

    #[test]
    fn a_new_hook_or_an_ambiguous_cursor_payload_still_counts_as_a_miss() {
        let mut mixed = cursor_payload("stop");
        mixed["prompt_id"] = json!("p-1");
        let mut broken = cursor_payload("postToolUse");
        broken["generation_id"] = json!("");
        let mut no_roots = cursor_payload("beforeSubmitPrompt");
        no_roots["workspace_roots"] = json!([]);
        for body in [
            json!({"hook_event_name": "NewHook", "session_id": "s-1"}),
            json!({"hook_event_name": "preToolUse", "cursor_version": "1.0.0"}),
            json!({"hook_event_name": "cursor/sessionStart"}),
            cursor_payload("newEvent"),
            mixed,
            broken,
            no_roots,
        ] {
            let raw = hook(&body.to_string(), "h-1", received());
            assert_eq!(outcome(&raw), RecordOutcome::Unmapped, "{body}");
        }
        let missing_id = hook(&cursor_payload("sessionEnd").to_string(), "", received());
        assert_eq!(outcome(&missing_id), RecordOutcome::Malformed);
    }

    /// A `claude_code.llm_request` span as 2.1.312 writes it: the standard keys, its own, and an
    /// event per attempt.
    fn unfixtured_llm_request() -> RawRecord {
        let mut record = span(
            ClaudeCodeSpanKind::LlmRequest.as_str(),
            &[
                ("user.id", "install-1"),
                ("session.id", "s-1"),
                ("organization.id", "00000000-0000-4000-8000-000000000002"),
                ("user.email", "someone@example.com"),
                ("user.account_uuid", "00000000-0000-4000-8000-000000000001"),
                ("user.account_id", "user_01"),
                ("terminal.type", "xterm-256color"),
                ("gen_ai.provider.name", "anthropic"),
                ("span.type", "llm_request"),
                // Claude Code 2.1.346 reports structured output on the request span.
                ("gen_ai.output.type", "json"),
                ("model", "claude-opus-5-5"),
                ("gen_ai.system", "anthropic"),
                ("gen_ai.request.model", "claude-opus-5-5"),
                ("llm_request.context", "interaction"),
                ("speed", "normal"),
                ("gen_ai.conversation.id", "s-1"),
                ("query_source", "repl_main_thread"),
                ("query_source_safe", "repl_main_thread"),
                ("duration_ms", "812"),
                ("input_tokens", "10"),
                ("output_tokens", "5"),
                ("cache_read_tokens", "100"),
                ("cache_creation_tokens", "0"),
                ("success", "true"),
                ("status_code", "200"),
                ("attempt", "1"),
                ("response.has_tool_call", "false"),
                ("request_id", "req_1"),
                ("gen_ai.response.id", "req_1"),
                ("client_request_id", "client-1"),
                ("ttft_ms", "300"),
                ("first_content_ms", "320"),
                ("effort", "high"),
                ("stop_reason", "end_turn"),
                ("gen_ai.response.finish_reasons", r#"["end_turn"]"#),
            ],
        );
        if let RawSignal::Span(span) = &mut record.signal {
            span.events = Box::new([RawSpanEvent {
                timestamp: received(),
                name: "gen_ai.request.attempt".to_owned(),
                attributes: [("attempt", "1"), ("client_request_id", "client-1")]
                    .into_iter()
                    .map(|(key, value)| (key.to_owned(), value.to_owned()))
                    .collect(),
            }]);
        }
        record
    }

    /// A span of each other read kind, as 2.1.312 writes it with `OTEL_LOG_TOOL_DETAILS` on: the
    /// standard keys, the conversation and the agent beside each span's own.
    fn unfixtured_spans() -> Vec<RawRecord> {
        let span_with = |name: &str, own: &[(&str, &str)]| {
            let common = [
                ("user.id", "install-1"),
                ("session.id", "s-1"),
                ("organization.id", "00000000-0000-4000-8000-000000000002"),
                ("user.email", "someone@example.com"),
                ("user.account_uuid", "00000000-0000-4000-8000-000000000001"),
                ("user.account_id", "user_01"),
                ("terminal.type", "xterm-256color"),
                ("gen_ai.provider.name", "anthropic"),
                ("gen_ai.conversation.id", "a-1"),
            ];
            let attributes: Vec<(&str, &str)> =
                common.into_iter().chain(own.iter().copied()).collect();
            span(name, &attributes)
        };
        // The call's keys and its arguments' facts; `duration_ms` comes when the span ends.
        let mut tool = span_with(
            "claude_code.tool",
            &[
                ("span.type", "tool"),
                ("agent_id", "a-1"),
                ("parent_agent_id", "s-1"),
                ("tool_name", "Bash"),
                ("tool_name_safe", "Bash"),
                ("gen_ai.operation.name", "execute_tool"),
                ("gen_ai.tool.name", "Bash"),
                ("full_command", "git status"),
                ("bash_command_class", "vcs"),
                ("bash_argv0", "git"),
                ("tool_use_id", "toolu_1"),
                ("gen_ai.tool.call.id", "toolu_1"),
                ("duration_ms", "40"),
            ],
        );
        // 2.1.325 adds a `tool.output` event per content key under `OTEL_LOG_TOOL_CONTENT`, each
        // with its `_truncated` and `_original_length`.
        if let RawSignal::Span(span) = &mut tool.signal {
            let output = |attributes: &[(&str, &str)]| RawSpanEvent {
                timestamp: received(),
                name: "tool.output".to_owned(),
                attributes: attributes
                    .iter()
                    .map(|&(key, value)| (key.to_owned(), value.to_owned()))
                    .collect(),
            };
            span.events = Box::new([
                output(&[
                    ("bash_command", "git status"),
                    ("bash_command_truncated", "true"),
                    ("bash_command_original_length", "70000"),
                    ("output", "clean"),
                    ("output_truncated", "true"),
                    ("output_original_length", "70000"),
                ]),
                output(&[
                    ("file_path", "/work/demo/lib.rs"),
                    ("file_path_truncated", "true"),
                    ("file_path_original_length", "70000"),
                    ("content", "fn main() {}"),
                    ("content_truncated", "true"),
                    ("content_original_length", "70000"),
                    ("diff", "+fn main() {}"),
                    ("diff_truncated", "true"),
                    ("diff_original_length", "70000"),
                ]),
            ]);
        }
        vec![
            tool,
            span_with(
                "claude_code.tool.blocked_on_user",
                &[
                    ("span.type", "tool.blocked_on_user"),
                    ("decision", "accept"),
                    ("source", "config"),
                    ("duration_ms", "7"),
                ],
            ),
            span_with(
                "claude_code.interaction",
                &[
                    ("span.type", "interaction"),
                    ("gen_ai.operation.name", "invoke_agent"),
                    ("user_prompt", "<REDACTED>"),
                    ("user_prompt_length", "0"),
                    ("interaction.sequence", "1"),
                    ("parent.source", "none"),
                    ("queued_sends", "0"),
                    ("interaction.duration_ms", "9000"),
                ],
            ),
        ]
    }

    /// An event of each read OTel kind the fixture sessions don't export, built as 2.1.312
    /// writes it: its own keys and the standard ones, for an account logged in with OAuth, under
    /// a resource that names the service and the OS.
    fn unfixtured_events() -> Vec<RawRecord> {
        let event = |attributes: &[(&str, &str)]| {
            let common = [
                ("user.id", "install-1"),
                ("session.id", "s-1"),
                ("organization.id", "00000000-0000-4000-8000-000000000002"),
                ("user.email", "someone@example.com"),
                ("user.account_uuid", "00000000-0000-4000-8000-000000000001"),
                ("user.account_id", "user_01"),
                ("terminal.type", "xterm-256color"),
                ("event.timestamp", "2026-11-02T17:00:03.000Z"),
                ("event.sequence", "7"),
                ("prompt.id", "p-1"),
            ];
            let attributes: Vec<(&str, &str)> = common
                .into_iter()
                .chain(attributes.iter().copied())
                .collect();
            let mut record = log_record(crate::OTEL, "", &attributes, received());
            record.resource = [
                ("service.name", "claude-code"),
                ("service.version", "2.1.325"),
                ("os.type", "linux"),
                ("os.version", "6.8.0"),
                ("host.arch", "amd64"),
            ]
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect();
            record
        };
        vec![
            event(&[
                ("event.name", "api_error"),
                ("model", "claude-opus-5-5"),
                ("error", "overloaded_error"),
                ("status_code", "529"),
                ("duration_ms", "812"),
                ("attempt", "1"),
                ("request_id", "req_1"),
                ("client_request_id", "client-1"),
                ("speed", "normal"),
                ("query_source", "repl_main_thread"),
            ]),
            event(&[
                ("event.name", "compaction"),
                ("trigger", "auto"),
                ("success", "true"),
                ("duration_ms", "9000"),
                ("pre_tokens", "180000"),
                ("post_tokens", "20000"),
            ]),
            // A failure, with `OTEL_LOG_TOOL_DETAILS` on: `error` and the input come too.
            event(&[
                ("event.name", "tool_result"),
                ("tool_name", "Bash"),
                ("tool_use_id", "toolu_2"),
                ("success", "false"),
                ("duration_ms", "40"),
                ("error_type", "ShellError"),
                ("error", "Exit code 1"),
                ("tool_parameters", r#"{"bash_command":"false"}"#),
                ("tool_input", r#"{"command":"false"}"#),
                ("tool_input_size_bytes", "19"),
                ("mcp_server_scope", "user"),
                ("request_id", "req_1"),
            ]),
            event(&[
                ("event.name", "hook_execution_complete"),
                ("agent_id", "a-1"),
                ("hook_event", "PostToolUse"),
                ("hook_name", "PostToolUse:Bash"),
                ("num_hooks", "5"),
                ("num_success", "4"),
                ("num_blocking", "0"),
                ("num_non_blocking_error", "1"),
                ("num_cancelled", "0"),
                ("total_duration_ms", "518"),
                ("stdout_chars", "120"),
                ("additional_context_chars", "0"),
                ("system_message_chars", "0"),
                ("initial_user_message_chars", "0"),
                ("num_outputs_persisted", "0"),
                ("managed_only", "false"),
                ("hook_source", "merged"),
                ("safe_mode", "false"),
                (
                    "hook_definitions",
                    r#"[{"type":"command","command":"./check.sh"}]"#,
                ),
            ]),
            event(&[
                ("event.name", "tool_decision"),
                ("decision", "accept"),
                ("source", "config"),
                ("tool_name", "Bash"),
                ("tool_use_id", "toolu_1"),
                ("tool_parameters", r#"{"bash_command":"ls"}"#),
                ("permission_mode", "default"),
                ("request_id", "req_1"),
            ]),
        ]
    }

    /// A payload of each captured hook the fixture session doesn't run.
    fn unfixtured_hooks() -> Vec<RawRecord> {
        let hook_payload = |event: &str, fields: Value| {
            let mut body = json!({
                "session_id": "s-1", "transcript_path": "/config/claude/projects/demo/s-1.jsonl",
                "cwd": "/work/demo", "permission_mode": "default", "hook_event_name": event,
                "prompt_id": "p-1",
            });
            merge(&mut body, fields);
            hook(&body.to_string(), "h-extra", received())
        };
        let tool = json!({
            "tool_name": "Bash", "tool_input": { "command": "ls" }, "tool_use_id": "toolu_1",
        });
        let mut failure = tool.clone();
        merge(
            &mut failure,
            json!({ "error": "exit 1", "is_interrupt": false }),
        );
        vec![
            hook_payload(
                "PermissionRequest",
                json!({ "tool_name": "Bash", "tool_input": { "command": "ls" }, "permission_suggestions": [] }),
            ),
            hook_payload("PermissionDenied", tool),
            hook_payload("PostToolUseFailure", failure),
            hook_payload(
                "PreCompact",
                json!({ "trigger": "auto", "custom_instructions": "" }),
            ),
            hook_payload(
                "PostCompact",
                json!({ "trigger": "auto", "compact_summary": "Renamed the helper." }),
            ),
            hook_payload(
                "StopFailure",
                json!({ "error": "rate_limit", "error_details": "429" }),
            ),
            // 2.1.325 adds `source` for a prompt a poll delivered.
            hook_payload(
                "UserPromptSubmit",
                json!({ "prompt": "Go on.", "source": "poll_event" }),
            ),
            hook(
                &json!({
                    "hook_event_name": "StatusLine", "session_id": "s-1", "account_uuid": "a-1",
                    "rate_limits": {
                        "five_hour": { "used_percentage": 42.9, "resets_at": 1_793_650_000 },
                        "spend_limit": {
                            "used_percentage": 1, "resets_at": 1_794_000_000, "used_usd": 1,
                            "limit_usd": 100, "period": "monthly",
                        },
                    },
                })
                .to_string(),
                "h-extra",
                received(),
            ),
        ]
    }

    #[test]
    fn a_new_field_of_an_iteration_or_a_usage_window_is_undeclared() {
        let line = json!({
            "type": "assistant", "uuid": "u-1", "sessionId": "s-1",
            "timestamp": "2026-11-02T17:00:01.000Z",
            "message": { "usage": { "iterations": [
                { "type": "compaction", "input_tokens": 3, "brand_new": 1 },
            ] } },
        });
        let usage = json!({
            "fetchedAtMs": 1_793_638_800_000_i64,
            "utilization": { "five_hour": { "utilization": 42, "brand_new": 1 } },
        });
        let cases = [
            (
                &*TRANSCRIPT_KINDS,
                record(crate::TRANSCRIPT, &line.to_string(), 0),
                "message.usage.iterations[].brand_new",
            ),
            (
                &*QUOTA_KINDS,
                log_record(crate::QUOTA, &usage.to_string(), &[], received()),
                "utilization.*.brand_new",
            ),
        ];
        for (inventory, record, path) in cases {
            assert_eq!(test_util::undeclared_fields(inventory, &record), [path]);
        }
    }

    #[test]
    fn every_field_each_queued_command_writer_sets_is_declared() {
        let queued_command = |attachment: Value| {
            let mut fields =
                json!({ "type": "queued_command", "prompt": "Go on.", "source_uuid": "q-0" });
            merge(&mut fields, attachment);
            let line = json!({
                "type": "attachment", "uuid": "q-1", "parentUuid": "u-1", "isSidechain": false,
                "sessionId": "s-1", "cwd": "/work/demo", "entrypoint": "cli",
                "version": "2.1.325", "gitBranch": "main", "userType": "external",
                "timestamp": "2026-11-02T17:00:02.000Z", "attachment": fields,
            });
            record(crate::TRANSCRIPT, &line.to_string(), 0)
        };
        let writers = [
            // A queued prompt, with `toolsUsedDelta`, `reminderId` and the marks of a batch
            // (2.1.312).
            json!({
                "delivery_id": "d-1", "imagePasteIds": [1], "fileAttachments": [],
                "inlinedImagePaths": ["/work/demo/a.png"], "commandMode": "prompt",
                "origin": { "kind": "peer" }, "promptRewritten": true, "runId": "r-1",
                "timestamp": "2026-11-02T17:00:01.000Z", "isMeta": false,
                "toolsUsedDelta": ["Bash"], "usage": { "totalTokens": 1, "toolUses": 1, "durationMs": 1 },
                "taskDelivery": { "taskId": "b7f2" }, "verifiedSlackHumanTurn": true,
                "projectsUserTurn": true, "emailSenderTurn": "someone@example.com",
                "inputSource": "sdk", "sendMessageToolAbsent": true,
                "hearthRelayRows": [{ "text": "Go on." }], "hearthRelayThreadTs": "1.2",
                "hearthRelayMessageIds": ["m-1"], "humanTurn": true, "besideToolResults": true,
                "reminderId": "0f1e2d3c4b5a6978", "batchedRelayPrompts": ["Go on."],
                "renderedByBatchHead": true,
            }),
            // A peer's message from the inbox (2.1.312).
            json!({
                "origin": { "kind": "peer" }, "isMeta": true, "sendMessageToolAbsent": true,
                "reminderId": "0f1e2d3c4b5a6978", "toolsUsedDelta": ["Bash"],
            }),
            // A person's turn forwarded to an agent (2.1.312).
            json!({
                "origin": { "kind": "unclassified" }, "timestamp": "2026-11-02T17:00:01.000Z",
                "isMeta": true, "forwardedIntent": { "lineage": "u-0", "source": "owner" },
                "reminderId": "0f1e2d3c4b5a6978",
            }),
            // The keys 2.1.325 adds.
            json!({
                "inlinedImageNames": ["a.png"], "imageFileUuids": ["f-1"],
                "savedFiles": ["/work/demo/a.png"], "widgetViews": [{ "id": "w-1" }],
                "widgetViewsMore": 1, "fromConnector": true, "typedByPerson": true,
                "textNotTyped": false, "hostsOwnTurn": true,
            }),
            // A handback 2.1.325 carries over a compaction.
            json!({ "carriedByCompaction": true, "origin": { "kind": "peer" }, "isMeta": true }),
        ];
        for attachment in writers {
            let record = queued_command(attachment);
            assert_eq!(
                test_util::undeclared_fields(&TRANSCRIPT_KINDS, &record),
                Vec::<String>::new()
            );
        }
    }

    #[test]
    fn every_field_of_a_record_of_each_read_kind_is_declared() {
        let mut records = fixture_records();
        records.extend(unfixtured_records());
        // A sender can name its person on its OTel resource, which the agent passes through.
        for record in &mut records {
            if record.stream.as_str() == crate::OTEL {
                record
                    .resource
                    .insert(envelope::PERSON.to_owned(), "person-1".to_owned());
            }
        }
        test_util::check_fields(&harness_normalizers(), &records);
    }

    /// How the loop counts `record`, an OTel event with `attributes`, and the flag it counts.
    fn counted_event(attributes: &[(&str, &str)]) -> (RecordOutcome, Option<SetupFlag>) {
        let record = crate::fixture::log_record(crate::OTEL, "", attributes, received());
        let counted = test_util::counted(&harness_normalizers(), &record);
        (counted.outcome, counted.flagged_by)
    }

    #[test]
    fn a_tool_result_without_its_input_flags_redacted_tool_details() {
        let event = [
            ("event.name", "tool_result"),
            ("session.id", "s-1"),
            ("tool_use_id", "toolu_1"),
            ("tool_name", "Bash"),
        ];
        assert_eq!(
            counted_event(&event),
            (RecordOutcome::Mapped, Some(SetupFlag::RedactedToolDetails))
        );
        let detailed = [event[0], event[1], event[2], event[3], ("tool_input", "{}")];
        assert_eq!(counted_event(&detailed), (RecordOutcome::Mapped, None));
    }

    #[test]
    fn a_redacted_prompt_with_a_length_flags_redacted_prompts_and_maps_like_one_with_text() {
        let cases = [
            (
                "<REDACTED>",
                "12",
                RecordOutcome::Mapped,
                Some(SetupFlag::RedactedPrompts),
            ),
            // Claude Code writes `<REDACTED>` for a prompt it dropped, setting on or off.
            (
                "<REDACTED>",
                "0",
                RecordOutcome::Skipped(conversation::DROPPED_PROMPT),
                None,
            ),
            ("Rename the helper.", "18", RecordOutcome::Mapped, None),
        ];
        for (prompt, length, outcome, flagged_by) in cases {
            assert_eq!(
                counted_event(&conversation::tests::prompt_attributes(prompt, length)),
                (outcome, flagged_by),
                "{prompt} {length}"
            );
        }
    }

    #[test]
    fn each_fixture_hook_record_and_tool_result_counts_under_its_rule() {
        use RecordOutcome::{KnownCopy, Mapped, Skipped};

        // Each distinct outcome of the fixture's records of `kind`, in the order they first come.
        let counted_as = |kind: &str| -> Vec<RecordOutcome> {
            let mut outcomes = Vec::new();
            for record in fixture_records() {
                let inventory = test_util::inventory_of(&harness_normalizers(), &record);
                let outcome = outcome(&record);
                if inventory
                    .kind_of(&record)
                    .is_some_and(|of| of.as_str() == kind)
                    && !outcomes.contains(&outcome)
                {
                    outcomes.push(outcome);
                }
            }
            outcomes
        };
        let fork_copy = conversation::FORK_COPY;
        // A fork copies the main session's attachments from its compaction on.
        let cases: [(&str, &[RecordOutcome]); 13] = [
            (
                "attachment/hook_blocking_error",
                &[Mapped, Skipped(fork_copy)],
            ),
            (
                "attachment/hook_error_during_execution",
                &[Mapped, Skipped(fork_copy)],
            ),
            (
                "attachment/hook_additional_context",
                &[Mapped, KnownCopy(fork_copy)],
            ),
            ("attachment/hook_system_message", &[Skipped(HOOK_OUTPUT)]),
            (
                "attachment/hook_stopped_continuation",
                &[Mapped, KnownCopy(fork_copy)],
            ),
            ("attachment/session_context", &[Skipped(NOT_RENDERED)]),
            (
                "attachment/hook_permission_decision",
                &[Skipped(HOOK_DECISION_COPY)],
            ),
            ("attachment/hook_deferred_tool", &[Skipped(DEFERRED_TOOL)]),
            ("attachment/queued_command", &[Mapped, KnownCopy(fork_copy)]),
            ("system/stop_hook_summary", &[Mapped]),
            ("tool_result", &[Mapped]),
            ("hook_execution_start", &[Skipped(HOOK_START_COPY)]),
            ("hook_execution_complete", &[Mapped]),
        ];
        for (kind, expected) in cases {
            assert_eq!(counted_as(kind), expected, "{kind}");
        }
    }

    #[test]
    fn a_table_names_exactly_the_normalizers_that_read_its_stream() {
        test_util::check_inventories(&harness_normalizers());
    }

    #[test]
    fn each_normalizer_maps_exactly_the_kinds_routed_to_it() {
        test_util::check_read_kinds(&harness_normalizers(), &fixture_records());
    }

    #[test]
    fn no_fixture_record_counts_as_a_duplicate() {
        test_util::check_no_duplicates(&harness_normalizers(), &fixture_records());
    }

    #[test]
    fn each_fixture_failure_carries_the_fingerprint_of_its_own_columns() {
        test_util::check_fingerprints(
            &harness_normalizers(),
            &fixture_records(),
            &HarnessKind::ClaudeCode,
        );
    }

    #[test]
    fn a_span_2_1_312_never_starts_counts_as_unmapped_under_its_name() {
        for name in ["claude_code.mcp.rpc", "claude_code.brand_new"] {
            let counted: Vec<_> = harness_normalizers()
                .iter()
                .filter_map(|normalizer| {
                    Normalized::new(normalizer.as_ref(), &span(name, &[])).counted
                })
                .map(|counted| (counted.kind.map(|kind| kind.to_string()), counted.outcome))
                .collect();
            assert_eq!(
                counted,
                [(Some(name.to_owned()), RecordOutcome::Unmapped)],
                "{name}"
            );
        }
    }

    #[test]
    fn a_record_any_normalizer_maps_is_counted_mapped() {
        let normalizers = harness_normalizers();
        for record in fixture_records() {
            let is_mapped_by_any = !test_util::rows(&normalizers, &record).is_empty();
            let counted = outcome(&record);
            assert_eq!(
                is_mapped_by_any,
                matches!(counted, RecordOutcome::Mapped | RecordOutcome::KnownCopy(_)),
                "{}: {counted:?}",
                record.stream
            );
        }
    }

    /// An assistant line of call `req_1` holding `content`, with `input_tokens` of input; with none,
    /// it is a copy, each of whose counts Claude Code writes as zero.
    fn assistant(uuid: &str, model: &str, content: &str, input_tokens: u64) -> String {
        let output_tokens = if input_tokens == 0 { 0 } else { 5 };
        format!(
            r#"{{"type":"assistant","uuid":"{uuid}","sessionId":"s-1","timestamp":"2026-11-02T17:00:01.000Z","requestId":"req_1","message":{{"id":"msg_1","model":"{model}","role":"assistant","content":{content},"stop_reason":"tool_use","usage":{{"input_tokens":{input_tokens},"output_tokens":{output_tokens},"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}}}}"#
        )
    }

    const TOOL_USE: &str =
        r#"[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"ls"}}]"#;
    const TEXT: &str = r#"[{"type":"text","text":"Done."}]"#;

    #[test]
    fn a_line_both_transcript_readers_take_is_counted_mapped_only_when_one_maps() {
        let normalizers = harness_normalizers();
        let cases = [
            // A re-appended zero-usage copy writes nothing in either module, tool calls included.
            (assistant("u-1", "claude-opus-5-5", TOOL_USE, 0), false),
            (assistant("u-1", "claude-opus-5-5", TEXT, 0), false),
            (assistant("u-1", "claude-opus-5-5", TOOL_USE, 3), true),
            // Claude Code's own line reports no call, so its usage marks no copy.
            (assistant("u-1", "<synthetic>", TOOL_USE, 0), true),
        ];
        for (body, is_mapped) in &cases {
            let raw = record(crate::TRANSCRIPT, body, 0);
            let is_mapped_by_any = !test_util::rows(&normalizers, &raw).is_empty();
            let counted = outcome(&raw);
            assert_eq!(
                (is_mapped_by_any, counted == RecordOutcome::Mapped),
                (*is_mapped, *is_mapped),
                "{body}: {counted:?}"
            );
        }
    }

    #[test]
    fn a_transcript_line_writes_tool_rows_only_when_it_is_counted_mapped() {
        let normalizers = harness_normalizers();
        let tool_calls = |body: &str| {
            let raw = record(crate::TRANSCRIPT, body, 0);
            let calls = test_util::rows(&normalizers, &raw)
                .iter()
                .filter(|row| row.table() == CoreTable::ToolCall)
                .count();
            (calls, outcome(&raw))
        };
        let original = assistant("u-1", "claude-opus-5-5", TOOL_USE, 3);
        let copy = assistant("u-1", "claude-opus-5-5", TOOL_USE, 0);
        let without_uuid = original.replacen(r#""uuid":"u-1","#, "", 1);
        let text_input = original.replacen(r#""input_tokens":3"#, r#""input_tokens":"3""#, 1);
        assert_eq!(tool_calls(&original), (1, RecordOutcome::Mapped));
        assert_eq!(
            tool_calls(&copy),
            (
                0,
                RecordOutcome::Skipped(crate::normalize::conversation::ZERO_USAGE_COPY)
            )
        );
        for malformed in [without_uuid, text_input] {
            assert_eq!(
                tool_calls(&malformed),
                (0, RecordOutcome::Malformed),
                "{malformed}"
            );
        }
    }

    #[test]
    fn no_fixture_record_is_unmapped_or_malformed_but_a_declared_gap() {
        for record in fixture_records() {
            let counted = outcome(&record);
            assert!(
                matches!(
                    counted,
                    RecordOutcome::Mapped | RecordOutcome::KnownCopy(_) | RecordOutcome::Skipped(_)
                ) || is_declared_gap(&record),
                "{}: {counted:?}",
                record.stream
            );
        }
    }
}
