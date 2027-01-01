//! What each Codex stream's records can be, per Codex 0.180.0: each record kind's accounting
//! normalizer, the rule that skips it, or the gap that leaves it unmapped. Source paths are under
//! `codex-rs/` at `rust-v0.165.0`; each cite was re-checked at `rust-v0.169.0` and still holds
//! unless it is marked with another version. The record kinds of the rollout, hooks and OTel log
//! events were diffed again at `rust-v0.180.0`, and the rollout's back to `rust-v0.2.0`.

mod fields;
mod metrics;

use std::borrow::Cow;
use std::sync::{Arc, LazyLock};

use scry_pipeline::{
    FlagCheck, KindDeclaration, RawRecord, RawSignal, RuleName, SetupFlag, SkipRule, SkippedRecord,
    StreamInventory, is_tracing_default_name,
};
use scry_schema::{MetricPoint, NormalizerId, RawTable, RecordKind, StreamName};
use serde::Deserialize;
use serde::de::IgnoredAny;

use crate::capture;
use crate::normalize::conversation::{
    self, FACET_HOOK, READ_HOOKS, REDACTED_PROMPT, ReadEvent, ReadSpan,
};
use crate::normalize::tools;

/// The conversation module's rollout normalizer.
pub(crate) const CONVERSATION_ROLLOUT: &str = "codex.conversation.rollout";
/// The conversation module's OTel normalizer, of log events and spans.
pub(crate) const CONVERSATION_OTEL: &str = "codex.conversation.otel";
/// The conversation module's hook normalizer.
pub(crate) const CONVERSATION_HOOK: &str = "codex.conversation.hook";
/// The conversation module's quota poll normalizer.
pub(crate) const CONVERSATION_QUOTA: &str = "codex.conversation.quota";
/// The tools module's rollout normalizer.
pub(crate) const TOOLS_ROLLOUT: &str = "codex.tools.rollout";
/// The tools module's OTel normalizer, of permission decisions and tool results.
pub(crate) const TOOLS_OTEL: &str = "codex.tools.otel";
/// The tools module's hook normalizer.
pub(crate) const TOOLS_HOOK: &str = "codex.tools.hook";
/// The tools module's code-mode cell normalizer, of OTel spans.
pub(crate) const TOOLS_CELL: &str = "codex.tools.cell";

/// The rollout's lines, by `type`, a response item's or event's `payload.type`, and a completed
/// turn item's `payload.item.type` (`event_msg/item_completed/CommandExecution`).
pub(crate) static ROLLOUT_KINDS: LazyLock<Arc<StreamInventory>> = LazyLock::new(|| {
    let conversation = normalizer_id(CONVERSATION_ROLLOUT);
    let tools = normalizer_id(TOOLS_ROLLOUT);
    let unmapped = |source| KindDeclaration::Unmapped { source };
    let conversation_reads = conversation::ReadKind::ALL.map(|kind| {
        let fields = fields::conversation_rollout(kind);
        (
            kind.as_str(),
            KindDeclaration::read(conversation.clone(), [], fields),
        )
    });
    // The conversation module also maps a function call output Codex injected as a message: a
    // client's untrusted context, which Codex 0.169.0 writes as a standalone output by default
    // (0.169.0: context-fragments/src/additional_context.rs:34-46), or an approved plan's chunk
    // (0.169.0: core/src/session/approved_plan.rs:88-98).
    let tools_reads = tools::ReadKind::ALL.map(|kind| {
        let fields = fields::tools_rollout(kind);
        let also_read_by =
            matches!(kind, tools::ReadKind::FunctionCallOutput).then(|| conversation.clone());
        (
            kind.as_str(),
            KindDeclaration::read(tools.clone(), also_read_by, fields),
        )
    });
    Arc::new(StreamInventory::new(
        RawTable::Logs,
        stream(crate::ROLLOUT),
        rollout_kind,
        conversation.clone(),
        declared(conversation_reads.into_iter().chain(tools_reads).chain([
            // `RolloutItem` (history/src/lib.rs:215-230).
            // protocol/src/protocol.rs:3454-3494
            ("turn_context", KindDeclaration::Skip(TURN_SETTINGS)),
            // history/src/lib.rs:289-310
            ("compacted", KindDeclaration::Skip(FILE_CONTEXT)),
            // protocol/src/protocol.rs:3433-3437
            ("world_state", KindDeclaration::Skip(OPAQUE_STATE)),
            // history/src/rollout_payload.rs:45-47
            (
                "inter_agent_communication_metadata",
                KindDeclaration::Skip(TRIGGER_ONLY),
            ),
            (
                "inter_agent_communication",
                unmapped("protocol/src/protocol.rs:913-929: an agent's message to another"),
            ),
            // 0.169.0: history/src/retained_context.rs:166-183, whose `accepted_file_audio` copies
            // no other record
            ("retained_context", KindDeclaration::Skip(OPAQUE_STATE)),
            // protocol/src/security_risk.rs:13-25
            ("security_risk_score", KindDeclaration::Skip(NO_COLUMN)),
            // protocol/src/realtime.rs:8-13
            ("realtime_item", KindDeclaration::Skip(NO_COLUMN)),
            // 0.169.0: history/src/rollout_payload.rs:42-44, 137-141, the dynamic tools offered
            (
                "dynamic_tools_updated",
                KindDeclaration::Skip(TOOL_DECLARATIONS),
            ),
            // `ResponseItem` (protocol/src/models.rs:1052-1324).
            (
                "response_item/local_shell_call",
                unmapped("protocol/src/models.rs:1108-1123: a tool call"),
            ),
            (
                "response_item/tool_search_call",
                unmapped("protocol/src/models.rs:1150-1172: a tool call"),
            ),
            (
                "response_item/tool_search_output",
                unmapped("protocol/src/models.rs:1232-1252: a tool call's end and result"),
            ),
            (
                "response_item/web_search_call",
                unmapped("protocol/src/models.rs:1253-1278: a hosted tool call and its status"),
            ),
            (
                "response_item/image_generation_call",
                unmapped("protocol/src/models.rs:1279-1295: a hosted tool call and its status"),
            ),
            // protocol/src/models.rs:1296-1305
            ("response_item/compaction", KindDeclaration::Skip(ENCRYPTED)),
            // protocol/src/models.rs:1311-1322
            (
                "response_item/context_compaction",
                KindDeclaration::Skip(ENCRYPTED),
            ),
            // protocol/src/models.rs:1053-1061
            (
                "response_item/additional_tools",
                KindDeclaration::Skip(TOOL_DECLARATIONS),
            ),
            // protocol/src/models.rs:1306-1309
            (
                "response_item/configuration_update",
                KindDeclaration::Skip(TURN_SETTINGS),
            ),
            // `EventMsg` (protocol/src/protocol.rs:1469-1695); persisted ones only (policy.rs).
            // protocol/src/protocol.rs:2351-2388
            (
                "event_msg/thread_settings_applied",
                KindDeclaration::Skip(FILE_CONTEXT),
            ),
            // protocol/src/protocol.rs:4277-4283
            (
                "event_msg/thread_goal_updated",
                KindDeclaration::Skip(NO_COLUMN),
            ),
            (
                "event_msg/image_generation_end",
                unmapped("protocol/src/protocol.rs:2947-2961: an image generation's failure"),
            ),
            (
                "event_msg/raw_response_completed",
                KindDeclaration::Skip(REVIEWER_USAGE),
            ),
            // protocol/src/protocol.rs:2931-2939
            ("event_msg/web_search_end", KindDeclaration::Skip(COPY)),
            // protocol/src/protocol.rs:2670-2800
            ("event_msg/user_message", KindDeclaration::Skip(COPY)),
            // protocol/src/protocol.rs:2670-2800
            ("event_msg/agent_message", KindDeclaration::Skip(COPY)),
            // protocol/src/protocol.rs:2670-2800
            ("event_msg/agent_reasoning", KindDeclaration::Skip(COPY)),
            // protocol/src/protocol.rs:2670-2800
            (
                "event_msg/agent_reasoning_raw_content",
                KindDeclaration::Skip(COPY),
            ),
            // protocol/src/protocol.rs:2292
            ("event_msg/context_compacted", KindDeclaration::Skip(COPY)),
            // protocol/src/protocol.rs:2143-2160
            ("event_msg/entered_review_mode", KindDeclaration::Skip(COPY)),
            // protocol/src/protocol.rs:2143-2160
            ("event_msg/exited_review_mode", KindDeclaration::Skip(COPY)),
            // `TurnItem` of an `item_completed` (protocol/src/items.rs:48-79).
            // core/src/event_mapping.rs:243-253
            (
                "event_msg/item_completed/WebSearch",
                KindDeclaration::Skip(COPY),
            ),
            // core/src/event_mapping.rs:254-270
            (
                "event_msg/item_completed/ImageGeneration",
                KindDeclaration::Skip(COPY),
            ),
            // core/src/event_mapping.rs:196-242
            (
                "event_msg/item_completed/UserMessage",
                KindDeclaration::Skip(COPY),
            ),
            // core/src/event_mapping.rs:196-242
            (
                "event_msg/item_completed/AgentMessage",
                KindDeclaration::Skip(COPY),
            ),
            // core/src/event_mapping.rs:196-242
            (
                "event_msg/item_completed/Reasoning",
                KindDeclaration::Skip(COPY),
            ),
            // core/src/event_mapping.rs:196-242
            (
                "event_msg/item_completed/HookPrompt",
                KindDeclaration::Skip(COPY),
            ),
            // core/src/session/turn.rs:2095-2150
            ("event_msg/item_completed/Plan", KindDeclaration::Skip(COPY)),
            // protocol/src/items.rs:516-518
            (
                "event_msg/item_completed/ContextCompaction",
                KindDeclaration::Skip(NO_COLUMN),
            ),
            // protocol/src/items.rs:175-189
            (
                "event_msg/item_completed/EnteredReviewMode",
                KindDeclaration::Skip(NO_COLUMN),
            ),
            // protocol/src/items.rs:175-189
            (
                "event_msg/item_completed/ExitedReviewMode",
                KindDeclaration::Skip(NO_COLUMN),
            ),
            // protocol/src/items.rs:92-99
            (
                "event_msg/item_completed/FunctionCallOutput",
                KindDeclaration::Skip(COPY),
            ),
            // Every line of a rollout from before 0.32.0.
            (UNTYPED, KindDeclaration::Skip(UNTIMED_LINE)),
            ("message", KindDeclaration::Skip(UNTIMED_LINE)),
            ("reasoning", KindDeclaration::Skip(UNTIMED_LINE)),
            ("local_shell_call", KindDeclaration::Skip(UNTIMED_LINE)),
            ("function_call", KindDeclaration::Skip(UNTIMED_LINE)),
            ("function_call_output", KindDeclaration::Skip(UNTIMED_LINE)),
            ("custom_tool_call", KindDeclaration::Skip(UNTIMED_LINE)),
            (
                "custom_tool_call_output",
                KindDeclaration::Skip(UNTIMED_LINE),
            ),
            // What only older versions kept.
            // 0.120.0: protocol/src/models.rs:332-334, the commit an undo goes back to
            (
                "response_item/ghost_snapshot",
                KindDeclaration::Skip(NO_COLUMN),
            ),
            // 0.63.0: protocol/src/models.rs:135-137, since renamed `compaction`
            (
                "response_item/compaction_summary",
                KindDeclaration::Skip(ENCRYPTED),
            ),
            // 0.120.0: protocol/src/protocol.rs:3115-3119
            ("event_msg/undo_completed", KindDeclaration::Skip(NO_COLUMN)),
            // 0.120.0: protocol/src/protocol.rs:3461-3466
            (
                "event_msg/thread_name_updated",
                KindDeclaration::Skip(NO_COLUMN),
            ),
            // 0.142.0: protocol/src/items.rs:145-149, an `Extension` item since 0.145.0
            (
                "event_msg/item_completed/Sleep",
                KindDeclaration::Skip(NO_COLUMN),
            ),
            ("event_msg/error", KindDeclaration::Skip(EXTENDED_HISTORY)),
            (
                "event_msg/guardian_assessment",
                KindDeclaration::Skip(EXTENDED_HISTORY),
            ),
            (
                "event_msg/exec_command_end",
                KindDeclaration::Skip(EXTENDED_HISTORY),
            ),
            (
                "event_msg/view_image_tool_call",
                KindDeclaration::Skip(EXTENDED_HISTORY),
            ),
            (
                "event_msg/collab_agent_spawn_end",
                KindDeclaration::Skip(EXTENDED_HISTORY),
            ),
            (
                "event_msg/collab_agent_interaction_end",
                KindDeclaration::Skip(EXTENDED_HISTORY),
            ),
            (
                "event_msg/collab_waiting_end",
                KindDeclaration::Skip(EXTENDED_HISTORY),
            ),
            (
                "event_msg/collab_close_end",
                KindDeclaration::Skip(EXTENDED_HISTORY),
            ),
            (
                "event_msg/collab_resume_end",
                KindDeclaration::Skip(EXTENDED_HISTORY),
            ),
            (
                "event_msg/dynamic_tool_call_request",
                KindDeclaration::Skip(EXTENDED_HISTORY),
            ),
            (
                "event_msg/dynamic_tool_call_response",
                KindDeclaration::Skip(EXTENDED_HISTORY),
            ),
        ])),
    ))
});

/// OTel log events, by `event.name` (closed: every event the `codex_otel` target exports).
pub(crate) static OTEL_LOG_KINDS: LazyLock<Arc<StreamInventory>> = LazyLock::new(|| {
    let conversation = normalizer_id(CONVERSATION_OTEL);
    let unmapped = |source| KindDeclaration::Unmapped { source };
    let conversation_reads = ReadEvent::ALL.map(|event| {
        let declaration = KindDeclaration::read(
            conversation.clone(),
            [],
            fields::conversation_otel_log(event),
        );
        (event.as_str(), declaration)
    });
    let tools = normalizer_id(TOOLS_OTEL);
    let tools_reads = tools::ReadEvent::ALL.map(|event| {
        let declaration = KindDeclaration::read(tools.clone(), [], fields::tools_otel_log(event));
        (event.as_str(), declaration)
    });
    let inventory = StreamInventory::new(
        RawTable::Logs,
        stream(crate::OTEL),
        log_kind,
        conversation.clone(),
        declared(conversation_reads.into_iter().chain(tools_reads).chain([
            // One HTTP attempt of any request, naming no call or turn
            // (codex-api/src/telemetry.rs:68-95; otel/src/events/session_telemetry.rs:752-815). A
            // failed try's `PostModelRequest` hook and the turn's end record the failures scry
            // counts.
            ("codex.api_request", KindDeclaration::Skip(NO_COLUMN)),
            // A skill Codex found the turn used, by its name (otel/src/skill_invocation.rs:30-58;
            // core/src/skills.rs:127-135, 212-223): no tool call or column holds it.
            ("codex.skill_invocation", KindDeclaration::Skip(NO_COLUMN)),
            (
                "codex.exec_server.process_start",
                unmapped("exec-server/src/process_telemetry.rs:31-73: a command's process"),
            ),
            (
                "codex.exec_server.process_spawn_failed",
                unmapped("exec-server/src/process_telemetry.rs:31-73: a command's process"),
            ),
            (
                "codex.exec_server.process_sandbox_denied",
                unmapped("exec-server/src/process_telemetry.rs:31-73: a command's process"),
            ),
            (
                "codex.exec_server.process_exit",
                unmapped("exec-server/src/process_telemetry.rs:31-73: a command's exit code"),
            ),
            // otel/src/events/session_telemetry.rs:820-870
            ("codex.websocket_connect", KindDeclaration::Skip(NO_COLUMN)),
            // otel/src/events/session_telemetry.rs:871-905
            ("codex.websocket_request", KindDeclaration::Skip(NO_COLUMN)),
            // core/src/turn_timing.rs:139-144, 368-374
            ("codex.turn_ttft", KindDeclaration::Skip(COPY)),
            // otel/src/events/session_telemetry.rs:356-382
            ("codex.startup_phase", KindDeclaration::Skip(NO_COLUMN)),
            // otel/src/events/session_telemetry.rs:1226-1250
            ("codex.sandbox_outcome", KindDeclaration::Skip(NO_COLUMN)),
            // otel/src/agent_response.rs:96-109
            ("codex.agent_response", KindDeclaration::Skip(COPY)),
            // core/src/agent_communication.rs:21, 60-95
            ("codex.agent_communication", KindDeclaration::Skip(COPY)),
            // otel/src/guardian_assessment.rs:44-70
            ("codex.guardian_assessment", KindDeclaration::Skip(COPY)),
            // 0.177.3: core/src/tools/registry.rs:960, ext/guardian-reviewer/src/review.rs:293
            // and ext/guardian-v2/src/async_scorer/probe_shadow.rs:45 compare probes with
            // reviews. The tool decision comes from codex.tool_decision.
            (
                "codex.guardian_probe_comparison",
                KindDeclaration::Skip(OPERATIONAL),
            ),
            // otel/src/events/session_telemetry.rs:907-935
            ("codex.auth_recovery", KindDeclaration::Skip(OPERATIONAL)),
            // otel/src/events/session_telemetry.rs:452-510
            (
                "codex.plugin_install_elicitation_sent",
                KindDeclaration::Skip(OPERATIONAL),
            ),
            // otel/src/events/session_telemetry.rs:452-510
            (
                "codex.plugin_install_suggestion",
                KindDeclaration::Skip(OPERATIONAL),
            ),
            // 0.177.3: plugin-archive-verification/src/archive_verification.rs:298-307
            (
                "codex.plugins.archive_verification",
                KindDeclaration::Skip(OPERATIONAL),
            ),
            // 0.180.0: plugin-archive-verification/src/archive_verification.rs:276-296
            (
                "codex.plugins.archive_download_failed",
                KindDeclaration::Skip(OPERATIONAL),
            ),
            // exec-server/src/client/network_policy_audit.rs:50-75
            (
                "codex.network_proxy.policy_decision",
                KindDeclaration::Skip(OPERATIONAL),
            ),
            // http-client/src/client_builder.rs:343-347
            (
                "codex.http_client.custom_ca_fallback",
                KindDeclaration::Skip(OPERATIONAL),
            ),
            // codex-api/src/files.rs:268-335
            (
                "codex.openai_file_blob_upload_recovered",
                KindDeclaration::Skip(OPERATIONAL),
            ),
            // codex-api/src/files.rs:268-335
            (
                "codex.openai_file_blob_upload_retry",
                KindDeclaration::Skip(OPERATIONAL),
            ),
            // codex-api/src/files.rs:268-335
            (
                "codex.openai_file_blob_upload_failed",
                KindDeclaration::Skip(OPERATIONAL),
            ),
            // 0.169.0: exec-server/src/telemetry.rs:90-99, a recovery window that ran out
            (
                "codex.exec_server.recovery_retention_expired",
                KindDeclaration::Skip(OPERATIONAL),
            ),
            // exec-server/src/relay.rs:575-585, 993-1000; otel/src/metrics/client.rs:308
            (UNNAMED, KindDeclaration::Skip(OPERATIONAL)),
        ])),
    );
    let user_prompt = "codex.user_prompt"
        .parse()
        .expect("a declared kind is valid");
    Arc::new(inventory.with_flags([(user_prompt, REDACTED_PROMPTS)]))
});

/// A `codex.user_prompt` whose prompt Codex redacted because `log_user_prompt` is off, as it is
/// by default (otel/src/events/session_telemetry.rs:1173-1184; core/src/config/otel.rs:13).
const REDACTED_PROMPTS: FlagCheck = FlagCheck {
    flag: SetupFlag::RedactedPrompts,
    is_flagged: |record| {
        matches!(&record.signal, RawSignal::Log(log)
            if log.attributes.get("prompt").map(String::as_str) == Some(REDACTED_PROMPT))
    },
};

/// OTel spans, by name: the sampling-try spans, the code-mode cell spans, and every other span
/// as one phase span (Codex's `#[instrument]` and `*_span!` sites, e.g. core/src/session/turn.rs
/// `run_turn`).
pub(crate) static OTEL_SPAN_KINDS: LazyLock<Arc<StreamInventory>> = LazyLock::new(|| {
    let conversation = normalizer_id(CONVERSATION_OTEL);
    let cell = normalizer_id(TOOLS_CELL);
    let conversation_reads = ReadSpan::ALL.map(|span| {
        let declaration = KindDeclaration::read(conversation.clone(), [], fields::span(span));
        (span.as_str(), declaration)
    });
    Arc::new(StreamInventory::new(
        RawTable::Traces,
        stream(crate::OTEL),
        span_kind,
        conversation.clone(),
        declared(conversation_reads.into_iter().chain([
            (
                EXECUTE,
                KindDeclaration::read(cell.clone(), [], fields::code_mode_handler()),
            ),
            (
                WAIT,
                KindDeclaration::read(cell.clone(), [], fields::code_mode_handler()),
            ),
            (NESTED, KindDeclaration::read(cell, [], fields::nested())),
            // Its error class comes from the result the call's `McpToolCall` item records
            // (core/src/mcp_tool_call.rs:616, 654-662; mcp_tool_call/telemetry.rs:131-224), and
            // its call's `codex.tool_result` writes the call's OTel facet.
            ("mcp.tools.call", KindDeclaration::Skip(COPY)),
            // core/src/unified_exec/process_manager.rs:507-535
            (
                "unified_exec.exec_command",
                KindDeclaration::Skip(PROCESS_LIFECYCLE),
            ),
            // core/src/unified_exec/process_manager.rs:882-909
            (
                "unified_exec.write_stdin",
                KindDeclaration::Skip(PROCESS_LIFECYCLE),
            ),
            // core/src/unified_exec/process_manager.rs:1477
            (
                "unified_exec.open_session",
                KindDeclaration::Skip(PROCESS_LIFECYCLE),
            ),
            // core/src/unified_exec/process_manager.rs:1608
            (
                "unified_exec.collect_output",
                KindDeclaration::Skip(PROCESS_LIFECYCLE),
            ),
            // core/src/session/turn.rs:1550-1555, 3423-3428; session.rs:810
            (PHASE, KindDeclaration::Skip(PHASE_TIMING)),
        ])),
    ))
});

/// Hook payloads, by `hook_event_name`: every event scry's hook config installs. The
/// conversation module counts the hooks it maps (the tries and session ends), and the tools module
/// every other, whose payload writes a tool hook, a wait, a session event or nothing; the
/// conversation module also maps `SessionStart`, the tools module's, to the session's hook facet,
/// so a start from a source Codex doesn't send counts as unmapped and keeps its folder.
pub(crate) static HOOK_KINDS: LazyLock<Arc<StreamInventory>> = LazyLock::new(|| {
    let conversation = normalizer_id(CONVERSATION_HOOK);
    let tools = normalizer_id(TOOLS_HOOK);
    let kinds = capture::HOOK_EVENTS.map(|event| {
        let declaration = if READ_HOOKS.contains(&event) {
            KindDeclaration::read(conversation.clone(), [], fields::HOOK.into())
        } else if event == FACET_HOOK {
            KindDeclaration::read(tools.clone(), [conversation.clone()], fields::facet_hook())
        } else {
            KindDeclaration::read(tools.clone(), [], fields::HOOK.into())
        };
        (event, declaration)
    });
    Arc::new(StreamInventory::new(
        RawTable::Logs,
        stream(crate::HOOK),
        hook_kind,
        tools,
        declared(kinds),
    ))
});

/// OTel metric points in the sum table: Codex's counters (`metrics::SUMS`) by metric name, and
/// [`SESSIONLESS`] for the rest.
pub(crate) static METRIC_SUM_KINDS: LazyLock<Arc<StreamInventory>> =
    LazyLock::new(|| metric_inventory(RawTable::MetricsSum, metrics::SUMS));

/// OTel metric points in the histogram table: Codex's histograms, durations and timers
/// (`metrics::HISTOGRAMS`) by metric name, and [`SESSIONLESS`] for the rest.
pub(crate) static METRIC_HISTOGRAM_KINDS: LazyLock<Arc<StreamInventory>> =
    LazyLock::new(|| metric_inventory(RawTable::MetricsHistogram, metrics::HISTOGRAMS));

/// OTel metric points in the exponential histogram table: each a copy of the histogram Codex
/// records beside it, under a versioned name (`codex.turn.v2.token_usage` of
/// `codex.turn.token_usage`), so no metric has a rule of its own.
pub(crate) static METRIC_EXPONENTIAL_HISTOGRAM_KINDS: LazyLock<Arc<StreamInventory>> =
    LazyLock::new(|| {
        Arc::new(StreamInventory::new(
            RawTable::MetricsExponentialHistogram,
            stream(crate::OTEL),
            point_kind,
            normalizer_id(CONVERSATION_OTEL),
            declared([(
                VERSIONED_HISTOGRAM,
                KindDeclaration::Skip(metrics::HISTOGRAM_COPY),
            )]),
        ))
    });

/// OTel metric points in the gauge table: Codex's gauges (`metrics::GAUGES`) by metric name, and
/// [`SESSIONLESS`] for the rest.
pub(crate) static METRIC_GAUGE_KINDS: LazyLock<Arc<StreamInventory>> =
    LazyLock::new(|| metric_inventory(RawTable::MetricsGauge, metrics::GAUGES));

/// The inventory of the OTel stream's points in `table`: `metrics`, each skipped under its rule,
/// and every other point that names no session. No normalizer reads one, so the conversation
/// module's OTel normalizer, which owns the stream's events and spans, counts them.
fn metric_inventory(table: RawTable, metrics: &[(&str, SkipRule)]) -> Arc<StreamInventory> {
    Arc::new(StreamInventory::new(
        table,
        stream(crate::OTEL),
        point_kind,
        normalizer_id(CONVERSATION_OTEL),
        declared(
            metrics
                .iter()
                .copied()
                .chain([(SESSIONLESS, metrics::NO_SESSION)])
                .map(|(name, rule)| (name, KindDeclaration::Skip(rule))),
        ),
    ))
}

/// The quota poll's `account/rateLimits/read` answers.
pub(crate) static QUOTA_KINDS: LazyLock<Arc<StreamInventory>> = LazyLock::new(|| {
    let conversation = normalizer_id(CONVERSATION_QUOTA);
    Arc::new(StreamInventory::new(
        RawTable::Logs,
        stream(crate::QUOTA),
        |_| RATE_LIMITS_READ.parse().ok(),
        conversation.clone(),
        declared([(
            RATE_LIMITS_READ,
            KindDeclaration::read(conversation, [], fields::QUOTA.into()),
        )]),
    ))
});

/// A line copied from the parent thread's history, which the parent's own rollout records.
pub(crate) const COPIED_HISTORY: SkipRule = SkipRule {
    name: RuleName::new("copied_history"),
    source: "core/src/session/mod.rs:1764-1805",
    record: SkippedRecord::Copy,
};

/// The settings a turn runs with, such as its model and reasoning configuration.
const TURN_SETTINGS: SkipRule = SkipRule {
    name: RuleName::new("turn_settings"),
    source: "protocol/src/protocol.rs:3454-3494",
    record: SkippedRecord::SkippedKind,
};
/// State the agent reads into the file context it stamps on the lines after it.
pub(crate) const FILE_CONTEXT: SkipRule = SkipRule {
    name: RuleName::new("file_context"),
    source: "history/src/lib.rs:289-310",
    record: SkippedRecord::SkippedKind,
};
/// State Codex keeps for itself, in no shape a column holds.
const OPAQUE_STATE: SkipRule = SkipRule {
    name: RuleName::new("opaque_state"),
    source: "protocol/src/protocol.rs:3433-3437",
    record: SkippedRecord::SkippedKind,
};
/// Metadata that only marks what triggered another line, which carries the facts.
const TRIGGER_ONLY: SkipRule = SkipRule {
    name: RuleName::new("trigger_only"),
    source: "history/src/rollout_payload.rs:45-47",
    record: SkippedRecord::SkippedKind,
};
/// A copy of what another record of the session already records: a rollout line or OTel event
/// another record repeats, or a metric whose fact the rollout or a mapped event holds
/// (`metrics::SUMS`, `HISTOGRAMS`).
pub(crate) const COPY: SkipRule = SkipRule {
    name: RuleName::new("copy"),
    source: "protocol/src/protocol.rs:2670-2800",
    record: SkippedRecord::SkippedKind,
};
/// A Guardian reviewer's response usage in the thread it reviews. The reviewer's own rollout records
/// the same usage as its `token_usage_record` (0.180.0: core/src/session/mod.rs:6556-6569).
// shortcut: two reviewers have no rollout. One runs its review beside another, and only Codex's OTel
// logs count its usage; the other is a `guardianv2` classifier, off by default and under development.
// To count them here, map this record unless a `token_usage_record` names its response.
const REVIEWER_USAGE: SkipRule = SkipRule {
    name: RuleName::new("reviewer_usage"),
    source: "0.180.0: core/src/guardian_review.rs:30-55",
    record: SkippedRecord::SkippedKind,
};
/// Data no column holds.
const NO_COLUMN: SkipRule = SkipRule {
    name: RuleName::new("no_column"),
    source: "protocol/src/security_risk.rs:13-25",
    record: SkippedRecord::SkippedKind,
};
/// An event that versions around 0.120.0 kept only in a thread whose client asked for its extended
/// history. The call it belongs to, its output and its turn are recorded without it, as they are
/// in every other thread.
const EXTENDED_HISTORY: SkipRule = SkipRule {
    name: RuleName::new("extended_history"),
    source: "0.120.0: rollout/src/policy.rs:120-133",
    record: SkippedRecord::SkippedKind,
};
/// A line of a rollout from before 0.32.0, which holds the bare item with neither its write time
/// nor any usage, so no row could say when its step ran.
const UNTIMED_LINE: SkipRule = SkipRule {
    name: RuleName::new("untimed_line"),
    source: "0.31.0: core/src/rollout/recorder.rs:273-324",
    record: SkippedRecord::SkippedKind,
};
/// Encrypted content scry can't read.
const ENCRYPTED: SkipRule = SkipRule {
    name: RuleName::new("encrypted"),
    source: "protocol/src/models.rs:1296-1305",
    record: SkippedRecord::SkippedKind,
};
/// The tools offered to the model, which no column holds.
const TOOL_DECLARATIONS: SkipRule = SkipRule {
    name: RuleName::new("tool_declarations"),
    source: "protocol/src/models.rs:1053-1061",
    record: SkippedRecord::SkippedKind,
};
/// A subagent's activity after its start, the child's own, whose link to its parent comes from
/// the child session's `session_meta`; the start maps to its spawn call, unless a code-mode cell
/// ran that call (`inner_spawn_unlinked`).
pub(crate) const CHILD_OWNS_LINK: SkipRule = SkipRule {
    name: RuleName::new("child_owns_link"),
    source: "protocol/src/protocol.rs:4544",
    record: SkippedRecord::NothingToWrite,
};
/// Codex's own operational diagnostics: sign-in recovery, plugins, the proxy, uploads, and its
/// own plumbing metrics.
const OPERATIONAL: SkipRule = SkipRule {
    name: RuleName::new("operational"),
    source: "otel/src/events/session_telemetry.rs:907-935",
    record: SkippedRecord::SkippedKind,
};
/// A command process's lifecycle, whose call the tool call's own records describe.
const PROCESS_LIFECYCLE: SkipRule = SkipRule {
    name: RuleName::new("process_lifecycle"),
    source: "core/src/unified_exec/process_manager.rs:507-535",
    record: SkippedRecord::SkippedKind,
};
/// A phase or performance span, timing part of a turn.
pub(crate) const PHASE_TIMING: SkipRule = SkipRule {
    name: RuleName::new("phase_timing"),
    source: "core/src/session/turn.rs:1550-1555, 3423-3428; session.rs:810",
    record: SkippedRecord::SkippedKind,
};

/// The kind of a span that isn't one of the declared spans: a phase or performance span.
const PHASE: &str = "phase_span";
/// The kind of a metric point that isn't one of the declared metrics and names no session.
const SESSIONLESS: &str = "sessionless_metric";
/// The kind of an exponential histogram's point.
const VERSIONED_HISTOGRAM: &str = "versioned_histogram";
/// The kind of a log event that names none: a diagnostic `tracing` event.
const UNNAMED: &str = "unnamed_event";
/// The quota poll's one kind of record.
const RATE_LIMITS_READ: &str = "account/rateLimits/read";
/// The `exec` call's span.
pub(crate) const EXECUTE: &str = "code_mode.handler.execute";
/// The `wait` call's span.
pub(crate) const WAIT: &str = "code_mode.handler.wait";
/// The span event of an inner command a cell dispatched; the span carrying it takes its kind.
pub(crate) const NESTED: &str = "codex.code_mode.nested_tool_dispatched";

/// `kinds` with each kind's text as a kind.
fn declared<'a>(
    kinds: impl IntoIterator<Item = (&'a str, KindDeclaration)>,
) -> impl Iterator<Item = (RecordKind, KindDeclaration)> {
    kinds
        .into_iter()
        .map(|(kind, declaration)| (kind.parse().expect("a declared kind is valid"), declaration))
}

/// The normalizer `id`, one of the ids above.
pub(crate) fn normalizer_id(id: &str) -> NormalizerId {
    id.parse().expect("a valid normalizer id")
}

fn stream(name: &str) -> StreamName {
    name.parse().expect("a valid stream name")
}

/// A rollout line's `type`, and its payload's.
#[derive(Deserialize)]
struct Typed<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
}

/// A rollout line's `payload`.
#[derive(Deserialize)]
struct Nested<P> {
    payload: P,
}

/// A completed turn item's event: the item.
#[derive(Deserialize)]
struct Completed<'a> {
    #[serde(borrow)]
    item: Typed<'a>,
}

/// A line with no `type`, as only a rollout from before 0.32.0 holds: its first, which is the
/// thread's bare `SessionMeta`, or a `record_type` marker.
#[derive(Deserialize)]
struct Untyped {
    #[serde(rename = "id", alias = "record_type")]
    _id: IgnoredAny,
}

/// The kind of an [`Untyped`] line.
const UNTYPED: &str = "untyped";

pub(crate) fn rollout_kind(record: &RawRecord) -> Option<RecordKind> {
    let RawSignal::Log(log) = &record.signal else {
        return None;
    };
    let Ok(Typed { kind }) = serde_json::from_str(&log.body) else {
        serde_json::from_str::<Untyped>(&log.body).ok()?;
        return UNTYPED.parse().ok();
    };
    if !matches!(kind.as_ref(), "response_item" | "event_msg") {
        return kind.parse().ok();
    }
    // Only a completed turn item's kind reads past the payload's `type`, so no other payload
    // needs its fields in any shape.
    let Nested {
        payload: Typed { kind: payload },
    } = serde_json::from_str(&log.body).ok()?;
    let kind = match (kind.as_ref(), payload.as_ref()) {
        ("event_msg", "item_completed") => {
            let Nested {
                payload: Completed { item },
            } = serde_json::from_str(&log.body).ok()?;
            format!("event_msg/item_completed/{}", item.kind)
        }
        (kind, payload) => format!("{kind}/{payload}"),
    };
    kind.parse().ok()
}

/// A log's `event.name`, else its `EventName`; a `tracing` event that names neither (an empty
/// `EventName`, or its default `event <file>:<line>`) is the one unnamed kind.
fn log_kind(record: &RawRecord) -> Option<RecordKind> {
    let RawSignal::Log(log) = &record.signal else {
        return None;
    };
    let name = capture::event_name(log);
    let is_unnamed = !log.attributes.contains_key("event.name")
        && (name.is_empty() || is_tracing_default_name(name));
    if is_unnamed { UNNAMED } else { name }.parse().ok()
}

fn span_kind(record: &RawRecord) -> Option<RecordKind> {
    let RawSignal::Span(span) = &record.signal else {
        return None;
    };
    // A span carrying a cell's dispatch event is exported under its tool's name, so the event
    // names the kind. The two kinds no span is named for are never read from a span's name.
    let name = if span.events.iter().any(|event| event.name == NESTED) {
        NESTED
    } else if ![NESTED, PHASE].contains(&span.name.as_str())
        && span
            .name
            .parse()
            .is_ok_and(|kind| OTEL_SPAN_KINDS.declaration(&kind).is_some())
    {
        span.name.as_str()
    } else {
        PHASE
    };
    name.parse().ok()
}

/// A point's metric name when its instrument's list declares it, or when the point names a session,
/// so a new metric scry could read counts as unmapped; any other point is sessionless. An
/// exponential histogram copies a histogram's point, which is judged so itself.
fn point_kind(record: &RawRecord) -> Option<RecordKind> {
    let RawSignal::Metric(metric) = &record.signal else {
        return None;
    };
    let inventory = match metric.point {
        MetricPoint::Sum { .. } => &METRIC_SUM_KINDS,
        MetricPoint::Histogram { .. } => &METRIC_HISTOGRAM_KINDS,
        MetricPoint::ExponentialHistogram { .. } => return VERSIONED_HISTOGRAM.parse().ok(),
        MetricPoint::Gauge => &METRIC_GAUGE_KINDS,
    };
    let name: RecordKind = metric.name.parse().ok()?;
    if inventory.declaration(&name).is_some()
        || metric.attributes.keys().any(|key| names_a_session(key))
    {
        Some(name)
    } else {
        SESSIONLESS.parse().ok()
    }
}

/// Whether the attribute `key` holds the id of a session or of a turn in one, as `conversation.id`,
/// `thread_id` and `parentThreadId` do and `session_source` and `return_id` don't.
fn names_a_session(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    let Some(named) = lower.strip_suffix("id") else {
        return false;
    };
    let named = named.trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
    ["conversation", "session", "thread", "turn"]
        .iter()
        .filter_map(|unit| named.strip_suffix(unit))
        // The unit is a word of its own: first, after a separator, or capitalized.
        .any(|before| {
            !before.ends_with(|c: char| c.is_ascii_alphanumeric())
                || key.as_bytes()[before.len()].is_ascii_uppercase()
        })
}

fn hook_kind(record: &RawRecord) -> Option<RecordKind> {
    #[derive(Deserialize)]
    struct Hook<'a> {
        #[serde(borrow)]
        hook_event_name: Cow<'a, str>,
    }
    let RawSignal::Log(log) = &record.signal else {
        return None;
    };
    let Hook { hook_event_name } = serde_json::from_str(&log.body).ok()?;
    hook_event_name.parse().ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeSet;

    use scry_pipeline::{
        FieldFate, Harness as _, MapOutcome, MappedRows, Normalized, RawMetric, RecordOutcome,
        RowContext, envelope, test_util,
    };
    use scry_schema::{CoreRow, CoreTable, HarnessKind, PointValue, Temporality};

    use super::*;
    use crate::normalize::tools::tests::span;
    use crate::normalize::tools::tests::{CAPTURE_HOOK_PAYLOAD, at, log};

    /// How the normalize loop counts `record` across every Codex normalizer: exactly one counts
    /// it.
    pub(crate) fn outcome(record: &RawRecord) -> RecordOutcome {
        test_util::outcome(&crate::Codex::default().normalizers(), record)
    }

    #[test]
    fn a_redacted_prompt_flags_redacted_prompts_and_maps_like_one_with_text() {
        for (text, flagged_by) in [
            ("[REDACTED]", Some(SetupFlag::RedactedPrompts)),
            ("Hi.", None),
        ] {
            let record = crate::normalize::conversation::tests::user_prompt(text, "3");
            let counted = test_util::counted(&crate::Codex::default().normalizers(), &record);
            assert_eq!(
                (counted.outcome, counted.flagged_by),
                (RecordOutcome::Mapped, flagged_by),
                "{text}"
            );
        }
    }

    #[test]
    fn every_hook_field_that_names_its_thread_is_declared_its_rows_session() {
        // The fields `capture::ids` reads a hook's thread from.
        for path in ["agent_id", "transcript_path", "session_id"] {
            let fate = fields::HOOK
                .iter()
                .find(|field| field.path == path)
                .map(|field| field.fate);
            assert_eq!(
                fate,
                Some(FieldFate::Column("core_wait.session_id")),
                "{path}"
            );
        }
    }

    /// Every hook carries its session's `cwd`, and only the hook that writes the session's hook
    /// facet stores it.
    #[test]
    fn only_the_facet_hook_declares_its_cwd_stored() {
        for (kind, declaration) in HOOK_KINDS.kinds() {
            let KindDeclaration::Read { fields, .. } = declaration else {
                panic!("{kind}: every hook kind is read");
            };
            let cwd = fields
                .iter()
                .find(|field| field.path == "cwd")
                .map(|field| field.fate);
            assert_eq!(
                cwd == Some(FieldFate::Column("core_session_hook.cwd")),
                kind.as_str() == FACET_HOOK,
                "{kind}"
            );
        }
    }

    #[test]
    fn the_hook_inventory_declares_the_raw_tool_name_and_input_dropped() {
        for (kind, declaration) in HOOK_KINDS.kinds() {
            let KindDeclaration::Read { fields, .. } = declaration else {
                panic!("{kind}: every hook kind is read");
            };
            for path in ["tool_name", "tool_input"] {
                assert!(
                    fields
                        .iter()
                        .any(|field| field.path == path
                            && matches!(field.fate, FieldFate::Dropped(_))),
                    "{kind}: {path}"
                );
            }
        }
    }

    #[test]
    fn every_normalizer_a_table_names_reads_that_stream_and_every_reader_is_named() {
        test_util::check_inventories(&crate::Codex::default().normalizers());
    }

    /// Every record the fixture generator writes: rollout lines, OTel log events and spans, and
    /// hook payloads; and the span of an inner command a cell dispatched and a startup
    /// `SessionStart`, which it doesn't.
    fn fixture_records() -> Vec<RawRecord> {
        let mut records = crate::normalize::conversation::tests::fixture_records();
        // The conversation fixture holds the generator's rollouts already, with their offsets.
        records.extend(
            crate::normalize::tools::tests::fixture_records()
                .into_iter()
                .filter(|record| record.stream.as_str() != crate::ROLLOUT),
        );
        let dispatched = [
            ("event.name", NESTED),
            ("conversation.id", "thread-1"),
            ("turn_id", "turn-1"),
            ("cell.id", "1"),
            ("runtime_tool_call_id", "tool-1"),
            ("call_id", "exec-1"),
            ("level", "INFO"),
            ("target", "codex_otel.trace_safe"),
        ];
        let received = [
            ("event.name", "codex.tool_call_received"),
            ("conversation.id", "thread-1"),
            ("call_id", "exec-1"),
            ("tool_name", "exec_command"),
        ];
        records.push(span(
            "code_mode.broker.invoke_tool",
            &[
                ("conversation.id", "thread-1"),
                ("cell.id", "1"),
                ("runtime_tool_call_id", "tool-1"),
                ("tool_name", "exec_command"),
                ("busy_ns", "1000"),
            ],
            &[
                ("codex.tool_call_received", &received),
                (NESTED, &dispatched),
                (
                    "codex.code_mode.nested_tool_dispatch_interrupted",
                    &[
                        (
                            "event.name",
                            "codex.code_mode.nested_tool_dispatch_interrupted",
                        ),
                        ("conversation.id", "thread-1"),
                        ("call_id", "exec-1"),
                        ("outcome", "cancelled"),
                        ("level", "INFO"),
                        ("target", "codex_otel.trace_safe"),
                        ("code.file.path", "core/src/tools/code_mode/telemetry.rs"),
                        ("code.line.number", "152"),
                    ],
                ),
            ],
        ));
        // A start the tools normalizer skips, which only the conversation normalizer maps.
        records.push(log(
            crate::HOOK,
            at(1),
            "",
            r#"{"hook_event_name":"SessionStart","session_id":"thread-1","transcript_path":null,"cwd":"/work","source":"startup"}"#,
            &[],
            &[(envelope::HOOK_ID, "hook-1")],
        ));
        records
    }

    /// The resource Codex 0.169.0 exports its spans under (otel/src/provider.rs:364-392), with the
    /// SDK's own keys; its logs' adds `host.name`.
    const RESOURCE: [(&str, &str); 6] = [
        ("service.name", "codex_cli_rs"),
        ("service.version", "0.169.0"),
        ("env", "dev"),
        ("telemetry.sdk.name", "opentelemetry"),
        ("telemetry.sdk.language", "rust"),
        ("telemetry.sdk.version", "0.31.0"),
    ];

    /// A record of each read kind the fixture generator doesn't write, and records with the
    /// fields its records leave out, built as Codex 0.169.0 writes them, or 0.172.0 for the
    /// fields it adds, so the field check reads every read kind and field.
    fn unfixtured_records() -> Vec<RawRecord> {
        let mut records = unfixtured_items();
        records.extend(unfixtured_hooks());
        records.extend(unfixtured_events());
        records.extend(unfixtured_spans());
        records.push(log(
            crate::QUOTA,
            at(9),
            "",
            r#"{"id":2,"result":{"ordinaryUsageAllowed":true,"rateLimits":{"limitId":"codex","primary":{"usedPercent":12,"windowDurationMins":300,"resetsAt":946684800},"secondary":{"usedPercent":3,"windowDurationMins":10080,"resetsAt":947289600},"credits":{"hasCredits":true,"unlimited":false,"balance":null},"planType":"pro"}}}"#,
            &[],
            &[(crate::QUOTA_ACCOUNT.as_str(), "acct-1")],
        ));
        records
    }

    /// A span of each read kind the fixture generator doesn't write, and spans of kinds it writes
    /// with the fields its spans leave out.
    fn unfixtured_spans() -> Vec<RawRecord> {
        // A `name` handler span, declared in `core/src/tools/code_mode/<module>.rs` at `line`
        // (execute_handler.rs:201-212, wait_handler.rs:82-93), with what `tracing-opentelemetry`
        // 0.32.1 adds to every span (layer.rs:1144-1177, 1465-1466).
        let handler = |name: &str, module: &str, line: &str| {
            let file = format!("core/src/tools/code_mode/{module}.rs");
            let target = format!("codex_core::tools::code_mode::{module}");
            let mut handler = span(
                name,
                &[
                    ("conversation.id", "thread-1"),
                    ("turn_id", "turn-1"),
                    ("call_id", "call-1"),
                    ("cell.id", "1"),
                    ("outcome", "completed"),
                    ("code.file.path", file.as_str()),
                    ("code.module.name", target.as_str()),
                    ("code.line.number", line),
                    ("thread.id", "7"),
                    ("thread.name", "tokio-runtime-worker"),
                    ("target", target.as_str()),
                    ("busy_ns", "1000"),
                    ("idle_ns", "2000"),
                ],
                &[],
            );
            handler.resource = RESOURCE
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
                .collect();
            handler
        };
        let execute = handler(EXECUTE, "execute_handler", "201");
        let wait = handler(WAIT, "wait_handler", "82");
        // A sampling span with the trace copy of a log event `tracing` names by its line
        // (otel/src/events/session_telemetry.rs:785-814) and the event a mailbox preemption emits
        // (core/src/session/turn.rs:3029-3036), each with what `tracing-opentelemetry` adds.
        let api_request = [
            ("event.name", "codex.api_request"),
            ("event.timestamp", "2026-10-01T00:00:01.000Z"),
            ("conversation.id", "thread-1"),
            ("app.version", "0.169.0"),
            ("auth_mode", "Chatgpt"),
            ("originator", "codex_cli_rs"),
            ("terminal.type", "xterm-256color"),
            ("model", "gpt-5.5"),
            ("slug", "gpt-5.5"),
            ("duration_ms", "800"),
            ("http.response.status_code", "200"),
            ("attempt", "1"),
            ("endpoint", "/responses"),
            ("level", "INFO"),
            ("target", "codex_otel.trace_safe"),
            ("code.file.path", "otel/src/events/session_telemetry.rs"),
            ("code.line.number", "785"),
        ];
        let preemption = [
            ("event.name", "codex.mailbox_preemption"),
            ("conversation.id", "thread-1"),
            ("turn.id", "turn-1"),
            ("level", "INFO"),
            ("target", "codex_otel.trace_safe"),
        ];
        let mut sampling = span(
            "try_run_sampling_request",
            &[
                ("turn_id", "turn-1"),
                ("model", "gpt-5.5"),
                ("busy_ns", "1000"),
            ],
            &[
                (
                    "event otel/src/events/session_telemetry.rs:785",
                    &api_request,
                ),
                ("codex.mailbox_preemption", &preemption),
            ],
        );
        sampling.resource.clone_from(&execute.resource);
        // The wait for a stream event Codex 0.169.0 records on each `handle_responses` span
        // (core/src/session/turn.rs:3090, 3101-3104), and the tool a dispatched inner command
        // names (core/src/tools/code_mode/mod.rs:365-378), which the generator's spans leave out.
        let wait_ms = [("codex.response.receive_wait_ms", "12.5")];
        let handle_responses = span("handle_responses", &wait_ms, &[]);
        let dispatched = [
            ("event.name", "codex.code_mode.nested_tool_dispatched"),
            ("tool_name", "exec_command"),
            ("tool_namespace", "functions"),
            ("tool_source", "code_mode"),
            ("conversation.id", "thread-1"),
            ("turn_id", "turn-1"),
            ("cell.id", "1"),
            ("runtime_tool_call_id", "runtime-1"),
            ("call_id", "exec-1"),
            ("level", "INFO"),
            ("target", "codex_otel.trace_safe"),
        ];
        let broker = span(
            "code_mode.broker.invoke_tool",
            &[
                ("conversation.id", "thread-1"),
                ("cell.id", "1"),
                ("runtime_tool_call_id", "runtime-1"),
                ("tool_name", "exec_command"),
            ],
            &[("codex.code_mode.nested_tool_dispatched", &dispatched)],
        );
        vec![execute, wait, sampling, handle_responses, broker]
    }

    /// A log event of each read kind the fixture generator doesn't write, each with
    /// `log_event!`'s keys (otel/src/events/shared.rs:14-31).
    fn unfixtured_events() -> Vec<RawRecord> {
        let resource: Vec<(&str, &str)> = RESOURCE
            .into_iter()
            .chain([("host.name", "host-1")])
            .collect();
        let event = |attributes: &[(&str, &str)]| {
            let common = [
                ("event.timestamp", "2026-10-01T00:00:09.000Z"),
                ("conversation.id", "thread-1"),
                ("app.version", "0.169.0"),
                ("auth_mode", "Chatgpt"),
                ("originator", "codex_cli_rs"),
                ("user.account_id", "acct-1"),
                ("user.email", "someone@example.com"),
                ("terminal.type", "xterm-256color"),
                ("model", "gpt-5.5"),
                ("slug", "gpt-5.5"),
            ];
            let attributes: Vec<(&str, &str)> = common
                .into_iter()
                .chain(attributes.iter().copied())
                .collect();
            log(crate::OTEL, at(9), "", "", &resource, &attributes)
        };
        vec![
            // otel/src/events/session_telemetry.rs:679-715
            event(&[
                ("event.name", "codex.conversation_starts"),
                ("provider_name", "OpenAI"),
                ("auth.env_openai_api_key_present", "false"),
                ("auth.env_codex_api_key_present", "false"),
                ("auth.env_codex_api_key_enabled", "false"),
                ("auth.env_provider_key_name", "OPENAI_API_KEY"),
                ("auth.env_provider_key_present", "false"),
                ("auth.env_refresh_token_url_override_present", "false"),
                ("reasoning_effort", "high"),
                ("reasoning_summary", "auto"),
                ("context_window", "272000"),
                ("auto_compact_token_limit", "244800"),
                ("approval_policy", "on-request"),
                ("sandbox_policy", "workspace-write"),
                ("mcp_servers", "linear"),
                ("config.legacy_multi_agent_disabled_sources", "none"),
            ]),
            // otel/src/events/session_telemetry.rs:442-450
            event(&[
                ("event.name", "codex.turn_cost"),
                ("turn.id", "turn-1"),
                ("usage.estimated_usd", "0.01"),
                ("turn.interrupted", "false"),
                ("speed", "priority"),
                ("reasoning_effort", "high"),
            ]),
            // otel/src/events/session_telemetry.rs:1195-1221
            event(&[
                ("event.name", "codex.tool_decision"),
                ("tool_name", "exec_command"),
                ("tool_namespace", "functions"),
                ("call_id", "exec-1"),
                ("decision", "approved"),
                ("source", "User"),
            ]),
        ]
    }

    /// A rollout line of each read item kind the generator's rollouts don't hold
    /// (protocol/src/items.rs), a rollback, and lines with the fields Codex 0.169.0 writes only
    /// when they hold a fact.
    fn unfixtured_items() -> Vec<RawRecord> {
        let line = |body: &str| log(crate::ROLLOUT, at(5), "", body, &[], &[]);
        let item = |fields: &str| {
            let body = format!(
                r#"{{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","ordinal":12,"payload":{{"type":"item_completed","thread_id":"thread-1","turn_id":"turn-1","started_at_ms":1759276804000,"completed_at_ms":1759276805000,"item":{{"id":"exec-4","status":"completed",{fields}}}}}}}"#
            );
            log(crate::ROLLOUT, at(5), "", &body, &[], &[])
        };
        vec![
            item(
                r#""type":"FileChange","changes":{"notes.txt":{"type":"add","content":"x"}},"stdout":"","stderr":"","auto_approved":true"#,
            ),
            item(
                r#""type":"McpToolCall","server":"linear","environmentId":"env-1","tool":"get_issue","arguments":{},"result":{},"duration":{"secs":1,"nanos":0},"connectorId":"c1","pluginId":"p1","appName":"Linear","actionName":"get","linkId":"l1","readOnlyHint":true,"mcpAppResourceUri":"ui://x","mcpAppUi":{"resourceUri":"ui://x"}"#,
            ),
            item(
                r#""type":"DynamicToolCall","tool":"lookup","namespace":"docs","arguments":{},"content_items":[],"success":true"#,
            ),
            item(
                r#""type":"CollabAgentToolCall","tool":"spawn_agent","sender_thread_id":"thread-1","receiver_thread_ids":["thread-2"],"prompt":"Look.","model":"gpt-5.5","reasoning_effort":"high""#,
            ),
            item(r#""type":"ImageView","path":"/work/shot.png""#),
            line(
                r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"token_usage_record","payload":{"thread_id":"thread-1","turn_id":"turn-1","response_id":"resp-1","model":"gpt-5.5","usage":{"input_tokens":3,"output_tokens":2}}}"#,
            ),
            // A multi-agent v2 spawn's start, which names the spawn call and its child
            // (core/src/tools/handlers/multi_agents_v2/spawn.rs:162-172), and a Legacy thread's
            // copy of it (protocol/src/legacy_events.rs:436-447).
            log(
                crate::ROLLOUT,
                at(5),
                "",
                r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","ordinal":12,"payload":{"type":"item_completed","thread_id":"thread-1","turn_id":"turn-1","started_at_ms":1759276805000,"completed_at_ms":1759276805000,"item":{"type":"SubAgentActivity","model":"gpt-5.5","reasoning_effort":"high","id":"call_10","kind":"started","agent_thread_id":"thread-2","agent_path":"/root/look"}}}"#,
                &[],
                &[],
            ),
            log(
                crate::ROLLOUT,
                at(5),
                "",
                r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","ordinal":12,"payload":{"type":"sub_agent_activity","model":"gpt-5.5","reasoning_effort":"high","event_id":"call_11","occurred_at_ms":1759276805000,"agent_thread_id":"thread-3","agent_path":"/root/read","kind":"started"}}"#,
                &[("codex.turn_id", "turn-1")],
                &[],
            ),
            // A Legacy thread's end lines, which it keeps instead of the items
            // (protocol/src/protocol.rs:2853-2888, 3887-3913).
            log(
                crate::ROLLOUT,
                at(5),
                "",
                r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","ordinal":12,"payload":{"type":"mcp_tool_call_end","call_id":"call_7","turn_id":"turn-1","invocation":{"server":"linear","tool":"get_issue","arguments":{}},"connector_id":"c1","mcp_app_resource_uri":"ui://x","mcp_app_ui":{"resourceUri":"ui://x"},"link_id":"l1","app_name":"Linear","action_name":"get","plugin_id":"p1","read_only_hint":true,"duration":{"secs":1,"nanos":0},"result":{"Ok":{"content":[],"isError":true}}}}"#,
                &[],
                &[],
            ),
            log(
                crate::ROLLOUT,
                at(5),
                "",
                r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","ordinal":12,"payload":{"type":"patch_apply_end","call_id":"call_8","turn_id":"turn-1","stdout":"","stderr":"","success":true,"changes":{"notes.txt":{"type":"add","content":"x"}},"status":"completed"}}"#,
                &[],
                &[],
            ),
            item(r#""type":"Extension","kind":"web.search","query":"q""#),
            log(
                crate::ROLLOUT,
                at(5),
                "",
                r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","ordinal":12,"payload":{"type":"thread_rolled_back","num_turns":1}}"#,
                &[],
                &[],
            ),
            // A thread listed only to its creator (0.169.0: protocol/src/protocol.rs:3486-3488), a
            // turn rejected for an uploaded audio file (2355-2359), and a context count that
            // includes earlier turns' reasoning (2583-2586).
            line(
                r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"session_meta","payload":{"id":"thread-1","cli_version":"0.169.0","account_scoped":true}}"#,
            ),
            line(
                r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","ordinal":12,"payload":{"type":"task_complete","turn_id":"turn-1","error":{"message":"Rejected.","codex_error_info":"other","rejected_audio_file_ids":["file-1"]}}}"#,
            ),
            line(
                r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","ordinal":12,"payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":10,"cached_input_tokens":0,"output_tokens":2,"reasoning_output_tokens":0,"total_tokens":12},"last_token_usage":{"input_tokens":10,"cached_input_tokens":0,"output_tokens":2,"reasoning_output_tokens":0,"total_tokens":12},"model_context_window":272000,"last_usage_includes_reasoning":true},"rate_limits":null}}"#,
            ),
            // A call in a namespace and its output, with the metadata Codex passes through
            // (protocol/src/models.rs:1124-1149, 1173-1191) and its own history metadata
            // (history/src/lib.rs:64-137), which the generator's calls don't carry.
            log(
                crate::ROLLOUT,
                at(5),
                "",
                r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"response_item","ordinal":13,"payload":{"type":"function_call","id":"fc_9","name":"exec_command","namespace":"functions","arguments":"{\"cmd\":\"ls\"}","call_id":"call_9","status":"completed","internal_chat_message_metadata_passthrough":{"turn_id":"turn-1"}},"metadata":{"client_authored":false,"user_input_order":1,"compaction_output":true}}"#,
                &[],
                &[],
            ),
            log(
                crate::ROLLOUT,
                at(6),
                "",
                r#"{"timestamp":"2026-10-01T00:00:06.000Z","type":"response_item","ordinal":14,"payload":{"type":"function_call_output","call_id":"call_9","output":"ok","internal_chat_message_metadata_passthrough":{"turn_id":"turn-1"}}}"#,
                &[],
                &[],
            ),
        ]
    }

    /// A payload of each hook scry installs that the generator doesn't run
    /// (hooks/src/schema.rs:279-640), and a 0.172.0 `PostModelRequest` for a cut compaction try,
    /// with the fields the generator's 0.169.0 payloads lack
    /// (0.172.0: hooks/src/events/model_request.rs:26-36, 73-91, 120-143).
    fn unfixtured_hooks() -> Vec<RawRecord> {
        let base = r#""session_id":"thread-1","transcript_path":"/codex-home/sessions/rollout.jsonl","cwd":"/work""#;
        let turn = r#""turn_id":"turn-1","model":"gpt-5.5","permission_mode":"default""#;
        let tool = r#""tool_name":"exec_command","tool_input":{"cmd":"ls"}"#;
        let subagent = r#""agent_id":"thread-2","agent_type":"explorer""#;
        let stop = r#""stop_hook_active":false,"last_assistant_message":"Done.""#;
        [
            (
                "PreToolUse",
                format!(
                    r#"{turn},{tool},"tool_use_id":"hook-1","parent_tool_use_id":"exec-1","workspace_cwd":"/work","tool_target_is_remote":false,"review_only":true"#
                ),
            ),
            ("PermissionRequest", format!("{turn},{tool}")),
            (
                "PostToolUse",
                format!(r#"{turn},{tool},"tool_response":{{"output":""}},"tool_use_id":"exec-1""#),
            ),
            ("PreCompact", format!(r#"{turn},"trigger":"auto""#)),
            ("PostCompact", format!(r#"{turn},"trigger":"auto""#)),
            (
                "SessionStart",
                r#""model":"gpt-5.5","permission_mode":"default","source":"startup""#.to_owned(),
            ),
            ("SessionEnd", r#""reason":"other""#.to_owned()),
            ("UserPromptSubmit", format!(r#"{turn},"prompt":"Rename it.""#)),
            ("SubagentStart", format!("{turn},{subagent}")),
            (
                "SubagentStop",
                format!(r#"{turn},{subagent},"agent_transcript_path":"/codex-home/sessions/child.jsonl",{stop}"#),
            ),
            ("Stop", format!("{turn},{stop}")),
            ("Interrupt", turn.to_owned()),
            (
                "PostModelRequest",
                r#""turn_id":"turn-1","model":"gpt-5.5","kind":"foreground_compaction","request_id":"request-1","attempt_number":1,"thread_id":"thread-1","status":"failed","error":"boom","token_usage":{"input_tokens":10,"cached_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":0,"reasoning_output_tokens":0,"total_tokens":10},"response_id":"resp-1""#.to_owned(),
            ),
        ]
        .into_iter()
        .map(|(event, fields)| {
            let body = format!(r#"{{{base},"hook_event_name":"{event}",{fields}}}"#);
            log(crate::HOOK, at(0), "", &body, &[], &[(envelope::HOOK_ID, event)])
        })
        .collect()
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
        test_util::check_fields(&crate::Codex::default().normalizers(), &records);
    }

    #[test]
    fn each_normalizer_maps_exactly_the_kinds_routed_to_it() {
        test_util::check_read_kinds(&crate::Codex::default().normalizers(), &fixture_records());
    }

    #[test]
    fn no_fixture_record_counts_as_a_duplicate() {
        test_util::check_no_duplicates(&crate::Codex::default().normalizers(), &fixture_records());
    }

    #[test]
    fn each_fixture_failure_carries_the_fingerprint_of_its_own_columns() {
        test_util::check_fingerprints(
            &crate::Codex::default().normalizers(),
            &fixture_records(),
            &HarnessKind::Codex,
        );
    }

    #[test]
    fn every_fixture_records_kind_reads_and_is_declared() {
        let normalizers = crate::Codex::default().normalizers();
        for record in fixture_records() {
            let inventory = test_util::inventory_of(&normalizers, &record);
            let kind = inventory.kind_of(&record).expect("a readable kind");
            assert!(
                inventory.declaration(&kind).is_some(),
                "{kind} isn't declared"
            );
        }
    }

    #[test]
    fn a_fixture_record_of_a_read_kind_maps_and_its_accountant_maps_it() {
        let normalizers = crate::Codex::default().normalizers();
        for record in fixture_records() {
            let inventory = test_util::inventory_of(&normalizers, &record);
            let kind = inventory.kind_of(&record).expect("a readable kind");
            let Some(KindDeclaration::Read { accounted_by, .. }) = inventory.declaration(&kind)
            else {
                continue;
            };
            let mapped_by: Vec<&NormalizerId> = normalizers
                .iter()
                .filter(|normalizer| Normalized::new(normalizer.as_ref(), &record).rows.is_some())
                .map(|normalizer| normalizer.id())
                .collect();
            // The conversation normalizer writes the hook facet from every `SessionStart`, so a
            // start the tools normalizer skips is still mapped; the outcome pairs are pinned by
            // every_session_start_writes_its_hook_facet_and_counts_by_its_source.
            assert!(
                kind.as_str() == FACET_HOOK
                    || mapped_by.is_empty()
                    || mapped_by.contains(&accounted_by),
                "{kind}: mapped by {mapped_by:?} but not by {accounted_by}"
            );
            let counted = outcome(&record);
            assert!(
                !matches!(counted, RecordOutcome::Unmapped | RecordOutcome::Malformed),
                "{kind}: {counted:?}"
            );
        }
    }

    #[test]
    fn an_http_attempt_a_skill_use_and_an_mcp_calls_span_are_skipped_by_their_rules() {
        let normalizers = crate::Codex::default().normalizers();
        let records = fixture_records();
        for (kind, rule) in [
            ("codex.api_request", NO_COLUMN),
            ("codex.skill_invocation", NO_COLUMN),
            ("mcp.tools.call", COPY),
        ] {
            let record = records
                .iter()
                .find(|record| {
                    test_util::inventory_of(&normalizers, record)
                        .kind_of(record)
                        .is_some_and(|of| of.as_str() == kind)
                })
                .expect("a fixture record of the kind");
            assert_eq!(outcome(record), RecordOutcome::Skipped(rule), "{kind}");
        }
    }

    /// A point of metric `name` on the OTel stream, of instrument `point`, with Codex's session
    /// tags and the plugin id some of its metrics add, which names no session.
    fn metric_point(name: &str, point: MetricPoint) -> RawRecord {
        let attributes = [
            ("auth_mode", "Chatgpt"),
            ("session_source", "cli"),
            ("originator", "codex_cli_rs"),
            ("service_name", "codex_cli_rs"),
            ("model", "gpt-5.5"),
            ("app.version", "0.169.0"),
            ("plugin_id", "plugin-1"),
        ];
        let signal = RawSignal::Metric(RawMetric {
            name: name.to_owned(),
            unit: String::new(),
            time: at(2),
            point,
            value: PointValue(1.0),
            attributes: crate::test_rows::pairs(&attributes),
        });
        crate::normalize::tools::tests::record(crate::OTEL, &[], signal)
    }

    /// A delta sum's point, as Codex sends a counter's.
    fn delta_sum() -> MetricPoint {
        MetricPoint::Sum {
            start: at(1),
            temporality: Temporality::Delta,
            is_monotonic: true,
        }
    }

    /// A delta histogram's point of three samples.
    fn delta_histogram() -> MetricPoint {
        MetricPoint::Histogram {
            start: at(1),
            temporality: Temporality::Delta,
            count: 3,
        }
    }

    #[test]
    fn each_metric_point_is_skipped_by_its_rule_in_its_instruments_table() {
        let tables = [
            (metrics::SUMS, delta_sum()),
            (metrics::HISTOGRAMS, delta_histogram()),
            (metrics::GAUGES, MetricPoint::Gauge),
        ];
        for (metrics, point) in tables {
            for &(name, rule) in metrics {
                let counted = outcome(&metric_point(name, point));
                assert_eq!(counted, RecordOutcome::Skipped(rule), "{name}");
            }
        }
        // The lists hold only metrics with a rule of their own, so the engine's timings have no
        // entry.
        let rules: BTreeSet<&str> = [metrics::SUMS, metrics::HISTOGRAMS, metrics::GAUGES]
            .concat()
            .iter()
            .map(|(_, rule)| rule.name.as_str())
            .collect();
        assert_eq!(rules, BTreeSet::from(["copy", "operational"]));
        assert_eq!(
            outcome(&metric_point(
                "codex.responses_api_engine_service_ttft.duration_ms",
                delta_histogram()
            )),
            RecordOutcome::Skipped(metrics::NO_SESSION)
        );
    }

    #[test]
    fn codex_0_172_0s_metrics_skip_in_the_tables_the_install_stored_them_in() {
        // Each name and table as an install stored Codex 0.172.0's points.
        let stored = [
            ("codex.auth_storage.lock_acquire", delta_sum(), OPERATIONAL),
            ("codex.exec_command.calls", delta_sum(), COPY),
            ("codex.exec_command.duration_total_ms", delta_sum(), COPY),
            (
                "codex.responses.reasoning_replay",
                delta_sum(),
                metrics::NO_SESSION,
            ),
            (
                "codex.auth_storage.lock_hold.duration",
                delta_histogram(),
                OPERATIONAL,
            ),
            (
                "codex.auth_storage.lock_wait.duration",
                delta_histogram(),
                OPERATIONAL,
            ),
            (
                "codex.responses.reasoning_items_removed",
                delta_histogram(),
                metrics::NO_SESSION,
            ),
        ];
        for (name, point, rule) in stored {
            let counted = outcome(&metric_point(name, point));
            assert_eq!(counted, RecordOutcome::Skipped(rule), "{name}");
        }
    }

    #[test]
    fn codex_0_177_3_counts_the_installed_metrics_in_their_instrument_tables() {
        let sums = [
            ("codex.cli.config_override.key", OPERATIONAL),
            ("codex.cli.config_override.launch", OPERATIONAL),
            (
                "codex.exec_command.initial_output_collection_calls",
                metrics::NO_SESSION,
            ),
            (
                "codex.exec_command.initial_output_collection_total_ms",
                metrics::NO_SESSION,
            ),
            ("codex.multi_agent.spawned", COPY),
            ("codex.multi_agent.turn.lifecycle", metrics::NO_SESSION),
            ("codex.remote_models.etag_hint", OPERATIONAL),
            ("codex.remote_models.http_get_attempt", OPERATIONAL),
            ("codex.remote_models.lookup.outcome", OPERATIONAL),
            ("codex.tui.collapse_turn_details", OPERATIONAL),
        ];
        for (name, rule) in sums {
            assert_eq!(
                outcome(&metric_point(name, delta_sum())),
                RecordOutcome::Skipped(rule),
                "{name}"
            );
        }
        assert_eq!(
            outcome(&metric_point(
                "codex.turn.pre_sampling.duration_ms",
                delta_histogram()
            )),
            RecordOutcome::Skipped(metrics::NO_SESSION)
        );
    }

    #[test]
    fn codex_0_179_0_startup_prewarm_metrics_have_no_session() {
        for (name, point) in [
            ("codex.startup_prewarm.consume", delta_sum()),
            ("codex.startup_prewarm.skipped", delta_sum()),
            ("codex.startup_prewarm.wait_ms", delta_histogram()),
        ] {
            assert_eq!(
                outcome(&metric_point(name, point)),
                RecordOutcome::Skipped(metrics::NO_SESSION),
                "{name}"
            );
        }
    }

    #[test]
    fn an_exponential_histogram_is_skipped_as_its_histograms_copy() {
        let point = MetricPoint::ExponentialHistogram {
            start: at(1),
            temporality: Temporality::Delta,
            count: 3,
        };
        for name in ["codex.turn.v2.token_usage", "codex.brand.v2.new"] {
            assert_eq!(
                outcome(&metric_point(name, point)),
                RecordOutcome::Skipped(metrics::HISTOGRAM_COPY),
                "{name}"
            );
        }
    }

    #[test]
    fn a_new_metric_counts_as_unmapped_only_when_it_names_a_session() {
        // `codex.approval.requested` is a declared sum, so no declared gauge.
        for (name, point) in [
            ("codex.brand_new", delta_sum()),
            ("codex.brand_new", delta_histogram()),
            ("codex.approval.requested", MetricPoint::Gauge),
        ] {
            let sessionless = metric_point(name, point);
            assert_eq!(
                outcome(&sessionless),
                RecordOutcome::Skipped(metrics::NO_SESSION),
                "{name}"
            );
            let with_key = |key: &str| {
                let mut keyed = sessionless.clone();
                let RawSignal::Metric(metric) = &mut keyed.signal else {
                    panic!("a metric point");
                };
                metric.attributes.insert(key.to_owned(), "t-1".to_owned());
                outcome(&keyed)
            };
            for key in ["conversation.id", "session_id", "parentThreadId", "turn.id"] {
                assert_eq!(with_key(key), RecordOutcome::Unmapped, "{name} {key}");
            }
            for key in ["return_id", "session_source"] {
                assert_eq!(
                    with_key(key),
                    RecordOutcome::Skipped(metrics::NO_SESSION),
                    "{name} {key}"
                );
            }
        }
    }

    #[test]
    fn every_span_kind_is_read_or_skipped() {
        for (kind, declaration) in OTEL_SPAN_KINDS.kinds() {
            assert!(
                !matches!(declaration, KindDeclaration::Unmapped { .. }),
                "{kind} is unmapped"
            );
        }
    }

    #[test]
    fn every_skip_rule_and_gap_cites_its_source() {
        for inventory in [
            &*ROLLOUT_KINDS,
            &*OTEL_LOG_KINDS,
            &*OTEL_SPAN_KINDS,
            &*HOOK_KINDS,
            &*QUOTA_KINDS,
            &*METRIC_SUM_KINDS,
            &*METRIC_HISTOGRAM_KINDS,
            &*METRIC_EXPONENTIAL_HISTOGRAM_KINDS,
            &*METRIC_GAUGE_KINDS,
        ] {
            for (kind, declaration) in inventory.kinds() {
                let source = match declaration {
                    KindDeclaration::Skip(rule) => rule.source,
                    KindDeclaration::Unmapped { source } => source,
                    KindDeclaration::Read { .. } => continue,
                };
                assert!(source.contains(".rs:"), "{kind} cites {source}");
            }
        }
    }

    #[test]
    fn the_tools_hook_normalizer_counts_every_hook_record() {
        let normalizers = crate::Codex::default().normalizers();
        for body in [
            "not json",
            r#"{"hook_event_name":"Stop"}"#,
            r#"{"hook_event_name":"NewEvent"}"#,
        ] {
            let record = log(crate::HOOK, at(1), "", body, &[], &[]);
            let counted_by: Vec<&NormalizerId> = normalizers
                .iter()
                .filter(|normalizer| {
                    Normalized::new(normalizer.as_ref(), &record)
                        .counted
                        .is_some()
                })
                .map(|normalizer| normalizer.id())
                .collect();
            assert_eq!(counted_by, [&normalizer_id(TOOLS_HOOK)], "{body}");
        }
    }

    /// The tools hook normalizer counts every `SessionStart` by its `source`, and the
    /// conversation one writes its session's hook facet whatever that count: a start from a
    /// source Codex doesn't send counts as unmapped and keeps its folder.
    #[test]
    fn every_session_start_writes_its_hook_facet_and_counts_by_its_source() {
        let normalizers = crate::Codex::default().normalizers();
        for (source, tools_counted, tools_tables) in [
            (
                "resume",
                RecordOutcome::Mapped,
                vec![CoreTable::SessionEvent],
            ),
            (
                "startup",
                RecordOutcome::Skipped(CAPTURE_HOOK_PAYLOAD),
                vec![],
            ),
            ("teleport", RecordOutcome::Unmapped, vec![]),
        ] {
            let body = format!(
                r#"{{"hook_event_name":"SessionStart","session_id":"thread-1","transcript_path":null,"cwd":"/work","source":"{source}"}}"#
            );
            let record = log(
                crate::HOOK,
                at(1),
                "",
                &body,
                &[],
                &[(envelope::HOOK_ID, "hook-1")],
            );
            let written: Vec<(&NormalizerId, Option<RecordOutcome>, Vec<CoreTable>)> = normalizers
                .iter()
                .map(|normalizer| {
                    let normalized = Normalized::new(normalizer.as_ref(), &record);
                    let tables: Vec<CoreTable> = normalized
                        .rows
                        .iter()
                        .flat_map(MappedRows::as_slice)
                        .map(CoreRow::table)
                        .collect();
                    let counted = normalized.counted.map(|counted| counted.outcome);
                    (normalizer.id(), counted, tables)
                })
                .filter(|(_, counted, tables)| counted.is_some() || !tables.is_empty())
                .collect();
            assert_eq!(
                written,
                [
                    (
                        &normalizer_id(CONVERSATION_HOOK),
                        None,
                        vec![CoreTable::SessionHook]
                    ),
                    (
                        &normalizer_id(TOOLS_HOOK),
                        Some(tools_counted),
                        tools_tables
                    ),
                ],
                "{source}"
            );
        }
    }

    #[test]
    fn a_record_of_a_signal_a_normalizer_doesnt_read_is_malformed() {
        let log = log(crate::OTEL, at(1), "", "", &[], &[]);
        let span = span("run_turn", &[], &[]);
        for normalizer in crate::Codex::default().normalizers() {
            let tables: Vec<RawTable> = normalizer
                .inputs()
                .iter()
                .map(|input| input.inventory.table())
                .collect();
            for record in [&log, &span] {
                if tables.contains(&record.signal.table()) {
                    continue;
                }
                assert_eq!(
                    normalizer.map(RowContext::new(record, 1)),
                    MapOutcome::Malformed,
                    "{}",
                    normalizer.id()
                );
            }
        }
    }

    #[test]
    fn only_a_tracing_events_default_name_is_unnamed() {
        let event = |event_name: &str, attributes: &[(&str, &str)]| {
            log(crate::OTEL, at(1), event_name, "", &[], attributes)
        };
        let cases = [
            (event("", &[]), Some(UNNAMED)),
            (
                event("event exec-server/src/relay.rs:575", &[]),
                Some(UNNAMED),
            ),
            (event("codex.sse_event", &[]), Some("codex.sse_event")),
            // A name Codex 0.169.0 doesn't write is a kind of its own, never a diagnostic.
            (event("new.event", &[]), Some("new.event")),
            (
                event("event without a line", &[]),
                Some("event without a line"),
            ),
            // A default name always has a file, and a line number of digits only.
            (event("event :575", &[]), Some("event :575")),
            (event("event relay.rs:", &[]), Some("event relay.rs:")),
            (event("event relay.rs:5x", &[]), Some("event relay.rs:5x")),
            (
                event("event relay.rs:575", &[("event.name", "codex.turn_cost")]),
                Some("codex.turn_cost"),
            ),
        ];
        for (record, expected) in &cases {
            assert_eq!(
                log_kind(record).as_ref().map(RecordKind::as_str),
                *expected,
                "{record:?}"
            );
        }
        assert_eq!(outcome(&event("new.event", &[])), RecordOutcome::Unmapped);
    }

    #[test]
    fn probe_comparisons_and_plugin_archives_are_operational_events() {
        for name in [
            "codex.guardian_probe_comparison",
            "codex.plugins.archive_download_failed",
            "codex.plugins.archive_verification",
        ] {
            let record = log(crate::OTEL, at(1), "", "", &[], &[("event.name", name)]);
            assert_eq!(
                outcome(&record),
                RecordOutcome::Skipped(OPERATIONAL),
                "{name}"
            );
        }
    }

    #[test]
    fn an_expired_exec_server_recovery_window_is_skipped_as_operational() {
        // As 0.169.0's `record_recovery_retention_expired` writes it.
        let attributes = [
            ("event.name", "codex.exec_server.recovery_retention_expired"),
            ("reason", "idle"),
            ("retention_limit_ms", "300000"),
        ];
        let record = log(crate::OTEL, at(1), "", "", &[], &attributes);
        assert_eq!(outcome(&record), RecordOutcome::Skipped(OPERATIONAL));
    }

    #[test]
    fn a_dynamic_tools_update_is_skipped_as_tool_declarations() {
        // As 0.169.0's `RolloutItemWire` writes it.
        let body = r#"{"timestamp":"2026-11-02T17:00:01.000Z","type":"dynamic_tools_updated","payload":{"thread_id":"t-1","tools":[]}}"#;
        let record = log(crate::ROLLOUT, at(1), "", body, &[], &[]);
        assert_eq!(outcome(&record), RecordOutcome::Skipped(TOOL_DECLARATIONS));
    }

    #[test]
    fn a_guardian_reviewers_usage_is_skipped_in_the_thread_it_reviews() {
        // As 0.180.0's `guardian_usage_item` writes it.
        let body = r#"{"timestamp":"2026-11-02T17:00:01.000Z","type":"event_msg","payload":{"type":"raw_response_completed","response_id":"resp-1","guardian":{"parent_turn_id":"turn-1","model":"codex-auto-review","incomplete_error":false},"token_usage":{"input_tokens":3,"cached_input_tokens":0,"output_tokens":2,"reasoning_output_tokens":0,"total_tokens":5},"usage_metadata":null}}"#;
        let record = log(crate::ROLLOUT, at(1), "", body, &[], &[]);
        assert_eq!(outcome(&record), RecordOutcome::Skipped(REVIEWER_USAGE));
    }

    #[test]
    fn a_new_event_kind_is_read_whatever_its_item_holds() {
        let line = |body: &str| log(crate::ROLLOUT, at(1), "", body, &[], &[]);
        let cases = [
            (
                r#"{"type":"event_msg","payload":{"type":"new_event","item":"value"}}"#,
                Some("event_msg/new_event"),
            ),
            (
                r#"{"type":"event_msg","payload":{"type":"item_completed","item":{"type":"Plan"}}}"#,
                Some("event_msg/item_completed/Plan"),
            ),
            (
                r#"{"type":"event_msg","payload":{"type":"item_completed","item":"value"}}"#,
                None,
            ),
            (
                r#"{"type":"response_item","payload":{"type":"message"}}"#,
                Some("response_item/message"),
            ),
            (
                r#"{"type":"session_meta","payload":{}}"#,
                Some("session_meta"),
            ),
            (r#"{"type":"event_msg"}"#, None),
        ];
        for (body, expected) in cases {
            assert_eq!(
                rollout_kind(&line(body)).as_ref().map(RecordKind::as_str),
                expected,
                "{body}"
            );
        }
        assert_eq!(
            outcome(&line(
                r#"{"type":"event_msg","payload":{"type":"new_event","item":"value"}}"#
            )),
            RecordOutcome::Unmapped
        );
    }

    #[test]
    fn a_span_is_a_declared_kind_or_a_phase_span() {
        let cases = [
            (span("codex.sampling", &[], &[]), "codex.sampling"),
            (span(EXECUTE, &[], &[]), EXECUTE),
            (span(WAIT, &[], &[]), WAIT),
            (span("run_turn", &[], &[]), PHASE),
            (
                span("code_mode.grpc.callback", &[], &[(NESTED, &[])]),
                NESTED,
            ),
            // The two kinds no span is named for.
            (span(NESTED, &[], &[]), PHASE),
            (span(PHASE, &[], &[]), PHASE),
        ];
        for (record, expected) in &cases {
            assert_eq!(
                span_kind(record).as_ref().map(RecordKind::as_str),
                Some(*expected),
                "{record:?}"
            );
        }
    }
}
