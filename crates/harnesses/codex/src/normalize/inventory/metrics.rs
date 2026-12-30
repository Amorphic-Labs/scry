//! The rules that skip Codex's OTel metrics. A metric whose fact the rollout or a mapped event
//! holds is a copy, one about Codex's own plumbing is operational, and any other is skipped as
//! `no_session` while its points name no session. The lists hold the first two, by instrument,
//! each name's comment citing its first emit site at `rust-v0.165.0`, re-checked at
//! `rust-v0.169.0` and still holding, or at a later version that emits it. Names removed upstream
//! stay for replay. `codex.turn.cost_microusd` alone names a session, and it is a copy of
//! `codex.turn_cost`, so none is read.

use scry_pipeline::{RuleName, SkipRule, SkippedRecord};

use super::{COPY, OPERATIONAL};

/// A metric whose points name no session, so no row could hold its fact.
pub(super) const NO_SESSION: SkipRule = SkipRule {
    name: RuleName::new("no_session"),
    source: "otel/src/metrics/tags.rs:41-61; otel/src/events/session_telemetry.rs:562-584",
    record: SkippedRecord::SkippedKind,
};

/// An exponential histogram, which Codex records with the same values and attributes as the
/// histogram it copies (0.180.0: otel/src/metrics/client/histograms.rs:22-65).
pub(super) const HISTOGRAM_COPY: SkipRule = SkipRule {
    name: RuleName::new("histogram_copy"),
    source: "0.180.0: otel/src/metrics/client/histograms.rs:22-65",
    record: SkippedRecord::SkippedKind,
};

/// The counters, which export as OTel sums.
pub(super) const SUMS: &[(&str, SkipRule)] = &[
    // core/src/tools/runtimes/apply_patch.rs:222
    ("codex.agents_md.edit", OPERATIONAL),
    // core/src/tools/sandboxing.rs:101
    ("codex.approval.requested", COPY),
    // core/src/tools/events.rs:133
    ("codex.artifact.operation.started", OPERATIONAL),
    // 0.169.0: model-provider/src/auth.rs:511
    ("codex.auth.selection", OPERATIONAL),
    // 0.172.0: rmcp-client/src/oauth/store_lock.rs:244
    ("codex.auth_storage.lock_acquire", OPERATIONAL),
    // otel/src/auth_storage.rs:126
    ("codex.auth_storage.operation", OPERATIONAL),
    // otel/src/auth_storage.rs:126
    ("codex.auth_storage.refresh_persist", OPERATIONAL),
    // 0.177.3: utils/cli/src/override_usage.rs:47-52
    ("codex.cli.config_override.key", OPERATIONAL),
    ("codex.cli.config_override.launch", OPERATIONAL),
    // cloud-config/src/metrics.rs:15
    ("codex.cloud_config_bundle.fetch_attempt", OPERATIONAL),
    // cloud-config/src/metrics.rs:36
    ("codex.cloud_config_bundle.fetch_final", OPERATIONAL),
    // cloud-config/src/metrics.rs:50
    ("codex.cloud_config_bundle.load", OPERATIONAL),
    // core/src/compact_model_fallback.rs:58
    ("codex.compaction.model_fallback", OPERATIONAL),
    // core/src/session/handlers.rs:361
    ("codex.conversation.turn.count", COPY),
    // tui/src/daemon_telemetry.rs:62
    ("codex.daemon.start", OPERATIONAL),
    // cli/src/daemon_telemetry.rs:55
    ("codex.daemon.update", OPERATIONAL),
    // rollout/src/metadata.rs:387
    ("codex.db.backfill", OPERATIONAL),
    // rollout/src/metadata.rs:305
    ("codex.db.error", OPERATIONAL),
    // 0.172.0: otel/src/events/session_telemetry.rs:1350
    ("codex.exec_command.calls", COPY),
    // 0.172.0: otel/src/events/session_telemetry.rs:1349
    ("codex.exec_command.duration_total_ms", COPY),
    // external-agent-migration/src/detect/mod.rs:69
    ("codex.external_agent_config.detect", OPERATIONAL),
    // external-agent-migration/src/service.rs:224
    ("codex.external_agent_config.import", OPERATIONAL),
    // core/src/hook_runtime.rs:956
    ("codex.hooks.run", COPY),
    // core/src/mcp_tool_call/telemetry.rs:87
    ("codex.mcp.call", COPY),
    // core/src/mcp_tool_call/telemetry.rs:106
    ("codex.mcp.call.error", COPY),
    // core/src/session/mcp_runtime.rs:173
    ("codex.mcp.executor_discovery", OPERATIONAL),
    // core/src/session/mcp_runtime.rs:195
    ("codex.mcp.executor_discovery.server", OPERATIONAL),
    // codex-mcp/src/rmcp_client.rs:1200
    ("codex.mcp.protocol_discovery", OPERATIONAL),
    // core/src/agent/registry.rs:286
    ("codex.multi_agent.nickname_pool_reset", OPERATIONAL),
    // core/src/agent/control/completion.rs:130
    ("codex.multi_agent.result_delivery", OPERATIONAL),
    // core/src/tools/handlers/multi_agents/resume_agent.rs:134
    ("codex.multi_agent.resume", COPY),
    // core/src/tools/handlers/multi_agents/spawn.rs:201
    ("codex.multi_agent.spawn", COPY),
    // otel/src/events/session_telemetry.rs:324
    ("codex.multi_agent.spawn.failure", COPY),
    // 0.177.3: otel/src/subagent.rs:56. The rollout records the spawn.
    ("codex.multi_agent.spawned", COPY),
    // 0.177.3: plugin-archive-verification/src/archive_signing_keys.rs:302
    ("codex.plugins.archive_signing_keys.fetch", OPERATIONAL),
    // 0.177.3: plugin-archive-verification/src/archive_verification.rs:290
    ("codex.plugins.archive_verification", OPERATIONAL),
    // otel/src/events/session_telemetry.rs:460
    ("codex.plugins.install_elicitation.sent", OPERATIONAL),
    // otel/src/events/session_telemetry.rs:489
    ("codex.plugins.install_suggestion", OPERATIONAL),
    // core-plugins/src/loaded_cache_metrics.rs:43
    ("codex.plugins.loaded_cache.event", OPERATIONAL),
    // core-plugins/src/loaded_cache_metrics.rs:27
    ("codex.plugins.loaded_cache.request", OPERATIONAL),
    // core-plugins/src/startup_sync.rs:486
    ("codex.plugins.startup_sync", OPERATIONAL),
    // core-plugins/src/startup_sync.rs:494
    ("codex.plugins.startup_sync.final", OPERATIONAL),
    // otel/src/metrics/process.rs:21
    ("codex.process.start", OPERATIONAL),
    // 0.177.3: models-manager/src/manager.rs:834
    ("codex.remote_models.etag_hint", OPERATIONAL),
    // 0.177.3: model-provider/src/models_endpoint.rs:474
    ("codex.remote_models.http_get_attempt", OPERATIONAL),
    // 0.177.3: otel/src/metrics/catalog_lookups.rs:12,116-138
    ("codex.remote_models.lookup.outcome", OPERATIONAL),
    // rollout/src/persistence_metrics.rs:440
    ("codex.rollout.persistence.append", OPERATIONAL),
    // rollout/src/persistence_metrics.rs:402
    ("codex.rollout.persistence.measurement_error", OPERATIONAL),
    // rollout/src/compression.rs:1168
    ("codex.rollout_compression.file", OPERATIONAL),
    // rollout/src/compression.rs:1229
    ("codex.rollout_compression.materialize", OPERATIONAL),
    // rollout/src/compression/read_metrics.rs:117
    ("codex.rollout_compression.read", OPERATIONAL),
    // rollout/src/compression.rs:571
    ("codex.rollout_compression.run", OPERATIONAL),
    // rollout/src/compression.rs:684
    ("codex.rollout_compression.scan", OPERATIONAL),
    // rollout/src/compression.rs:1260
    ("codex.rollout_compression.temp_cleanup", OPERATIONAL),
    // thread-store/src/local/rollout_migration/telemetry.rs:93
    ("codex.rollout_migration.run", OPERATIONAL),
    // thread-store/src/local/rollout_migration/telemetry.rs:69
    ("codex.rollout_migration.thread", OPERATIONAL),
    // exec-server/src/sandbox_integrity/telemetry.rs:96
    ("codex.sandbox_integrity.check", OPERATIONAL),
    // core/src/shell_snapshot.rs:241
    ("codex.shell_snapshot", OPERATIONAL),
    // core/src/tools/runtimes/unified_exec/snapshot_metrics.rs:68
    ("codex.shell_snapshot.command", OPERATIONAL),
    // 0.169.0: ext/skills/src/tools/installations.rs:192
    ("codex.skills.installations.result", COPY),
    // 0.169.0: ext/skills/src/tools/read.rs:453
    ("codex.skills.read.result", COPY),
    // ext/skills/src/shadow_selection_experiment/mod.rs:351
    ("codex.skills.shadow_selection", OPERATIONAL),
    // ext/skills/src/shadow_selection_experiment/mod.rs:197
    ("codex.skills.shadow_selection.invocation", OPERATIONAL),
    // state/src/telemetry.rs:73
    ("codex.sqlite.corruption.count", OPERATIONAL),
    // state/src/telemetry.rs:111
    ("codex.sqlite.fallback.count", OPERATIONAL),
    // state/src/telemetry.rs:94
    ("codex.sqlite.init.count", OPERATIONAL),
    // state/src/telemetry.rs:147
    ("codex.sqlite.logs.queue.dropped", OPERATIONAL),
    // state/src/telemetry.rs:139
    ("codex.sqlite.logs.write.count", OPERATIONAL),
    // state/src/telemetry.rs:164
    ("codex.sqlite.reclamation.count", OPERATIONAL),
    // 0.177.3: statsig/src/telemetry.rs:71,109
    ("codex.statsig.evaluation.count", OPERATIONAL),
    ("codex.statsig.update.count", OPERATIONAL),
    // tui/src/app/startup.rs:543
    ("codex.status_line", OPERATIONAL),
    // 0.172.0: tui/src/statusline_metrics.rs:68
    ("codex.statusline.first_prompt", OPERATIONAL),
    // 0.172.0: tui/src/app/statusline_picker.rs:180
    ("codex.statusline.picker_opened", OPERATIONAL),
    // 0.172.0: tui/src/app/status_line_settings.rs:53
    ("codex.statusline.provider_changed", OPERATIONAL),
    // 0.172.0: tui/src/chatwidget/statusline_reader.rs:206
    ("codex.statusline.provider_failed", OPERATIONAL),
    // 0.172.0: tui/src/chatwidget/statusline_reader.rs:187
    ("codex.statusline.provider_started", OPERATIONAL),
    // core/src/tasks/mod.rs:162
    ("codex.task.compact", COPY),
    // core/src/tasks/review.rs:64
    ("codex.task.review", COPY),
    // core/src/tasks/user_shell.rs:114
    ("codex.task.user_shell", COPY),
    // tui/src/app/event_dispatch.rs:571
    ("codex.thread.fork", COPY),
    // tui/src/chatwidget/slash_dispatch.rs:374
    ("codex.thread.rename", COPY),
    // tui/src/app/side.rs:743
    ("codex.thread.side", COPY),
    // core/src/session/session.rs:1425
    ("codex.thread.started", COPY),
    // thread-store/src/local/thread_history_materialization.rs:357
    ("codex.thread_history.sqlite_projection", OPERATIONAL),
    // thread-store/src/local/thread_history_materialization.rs:368
    (
        "codex.thread_history.sqlite_projection.anomaly",
        OPERATIONAL,
    ),
    // otel/src/events/session_telemetry.rs:1317
    ("codex.tool.call", COPY),
    // core/src/tools/handlers/unified_exec/exec_command.rs:551
    ("codex.tool.unified_exec", COPY),
    // core/src/client.rs:749
    ("codex.transport.fallback_to_http", OPERATIONAL),
    // 0.177.3: tui/src/lib.rs:2161
    ("codex.tui.collapse_turn_details", OPERATIONAL),
    // 0.169.0: tui/src/startup_orchestration.rs:837
    ("codex.tui.embedded_start", OPERATIONAL),
    // tui/src/lib.rs:2022
    ("codex.tui.fullscreen_transcript", OPERATIONAL),
    // tui/src/startup_orchestration.rs:778
    ("codex.tui.start", OPERATIONAL),
    // tui/src/terminal_size_telemetry.rs:57
    ("codex.tui.terminal_size", OPERATIONAL),
    // otel/src/events/session_telemetry.rs:440
    ("codex.turn.cost_microusd", COPY),
    // core/src/unified_exec/process_manager.rs:964
    ("codex.unified_exec.stdin_review.size_check", OPERATIONAL),
    // tui/src/chatwidget/realtime.rs:541
    ("codex.voice.session.connected", OPERATIONAL),
    // tui/src/chatwidget/realtime.rs:1801
    ("codex.voice.session.ended", OPERATIONAL),
    // tui/src/chatwidget/realtime/failure_metrics.rs:84
    ("codex.voice.session.failure", OPERATIONAL),
    // tui/src/chatwidget/realtime.rs:309
    ("codex.voice.session.start", OPERATIONAL),
    // sandboxing/src/windows_mxc.rs:16
    ("codex.windows_mxc.available", OPERATIONAL),
    // core/src/exec.rs:598
    (
        "codex.windows_sandbox.createprocessasuserw_failed",
        OPERATIONAL,
    ),
    // tui/src/chatwidget/windows_sandbox_prompts.rs:59
    ("codex.windows_sandbox.elevated_prompt_accept", OPERATIONAL),
    // tui/src/chatwidget/windows_sandbox_prompts.rs:104
    ("codex.windows_sandbox.elevated_prompt_quit", OPERATIONAL),
    // tui/src/chatwidget/windows_sandbox_prompts.rs:23
    ("codex.windows_sandbox.elevated_prompt_shown", OPERATIONAL),
    // tui/src/chatwidget/windows_sandbox_prompts.rs:85
    (
        "codex.windows_sandbox.elevated_prompt_use_legacy",
        OPERATIONAL,
    ),
    // core/src/windows_sandbox.rs:499
    ("codex.windows_sandbox.elevated_setup_canceled", OPERATIONAL),
    // core/src/windows_sandbox.rs:499
    ("codex.windows_sandbox.elevated_setup_failure", OPERATIONAL),
    // tui/src/chatwidget/windows_sandbox_prompts.rs:238
    ("codex.windows_sandbox.fallback_prompt_quit", OPERATIONAL),
    // tui/src/app/event_dispatch.rs:2433
    ("codex.windows_sandbox.fallback_prompt_shown", OPERATIONAL),
    // tui/src/chatwidget/windows_sandbox_prompts.rs:188
    ("codex.windows_sandbox.fallback_retry_elevated", OPERATIONAL),
    // tui/src/chatwidget/windows_sandbox_prompts.rs:218
    ("codex.windows_sandbox.fallback_use_legacy", OPERATIONAL),
    // core/src/windows_sandbox.rs:502
    (
        "codex.windows_sandbox.legacy_setup_preflight_failed",
        OPERATIONAL,
    ),
    // windows-sandbox-rs/src/elevated/runner_metrics.rs:12
    ("codex.windows_sandbox.runner_result", OPERATIONAL),
    // windows-sandbox-rs/src/service_diagnostics.rs:104
    ("codex.windows_sandbox.service_stopped", OPERATIONAL),
    // tui/src/chatwidget/slash_dispatch.rs:460
    (
        "codex.windows_sandbox.setup_elevated_sandbox_command",
        OPERATIONAL,
    ),
    // core/src/windows_sandbox.rs:464
    ("codex.windows_sandbox.setup_failure", OPERATIONAL),
    // core/src/windows_sandbox.rs:436
    ("codex.windows_sandbox.setup_success", OPERATIONAL),
    // windows-sandbox-rs/src/wfp_setup.rs:95
    ("codex.windows_sandbox.wfp_setup_failure", OPERATIONAL),
    // windows-sandbox-rs/src/wfp_setup.rs:80
    ("codex.windows_sandbox.wfp_setup_success", OPERATIONAL),
    // core/src/windows_system_config.rs:30
    (
        "codex.windows_system_config.namespace_squatting_probe",
        OPERATIONAL,
    ),
    // exec-server/src/client_telemetry.rs:13
    ("exec_server_client_requests_total", OPERATIONAL),
    // exec-server/src/telemetry.rs:145
    ("exec_server_connections_total", OPERATIONAL),
    // exec-server/src/telemetry.rs:290
    ("exec_server_processes_finished_total", OPERATIONAL),
    // exec-server/src/telemetry.rs:252
    ("exec_server_remote_reconnects_total", OPERATIONAL),
    // exec-server/src/telemetry.rs:243
    ("exec_server_remote_registration_total", OPERATIONAL),
    // exec-server/src/telemetry.rs:247
    ("exec_server_remote_rendezvous_connect_total", OPERATIONAL),
    // exec-server/src/telemetry.rs:166
    ("exec_server_requests_total", OPERATIONAL),
];

/// The histograms, of which every duration and timer is one.
pub(super) const HISTOGRAMS: &[(&str, SkipRule)] = &[
    // app-server/src/codex_home_metrics.rs:52
    ("codex.app_server.codex_home.size_bytes", OPERATIONAL),
    // app-server/src/request_processors/apps_processor/installed.rs:272
    ("codex.apps.installed.connector_count", OPERATIONAL),
    // app-server/src/request_processors/apps_processor.rs:381
    ("codex.apps.installed.duration_ms", OPERATIONAL),
    // app-server/src/request_processors/apps_processor/installed.rs:266
    ("codex.apps.installed.response_bytes", OPERATIONAL),
    // app-server/src/request_processors/apps_processor/installed.rs:277
    ("codex.apps.installed.tool_count", OPERATIONAL),
    // app-server/src/request_processors/apps_processor/read.rs:89
    ("codex.apps.read.duration_ms", OPERATIONAL),
    // codex-mcp/src/connection_manager/tool_catalog.rs:669
    ("codex.apps.refresh.duration_ms", OPERATIONAL),
    // app-server/src/request_processors/apps_processor/installed.rs:283
    ("codex.apps.snapshot.age_ms", OPERATIONAL),
    // core/src/tools/events.rs:138
    (
        "codex.artifact.operation.expected_output_count",
        OPERATIONAL,
    ),
    // 0.169.0: model-provider/src/auth.rs:511
    ("codex.auth.selection.duration", OPERATIONAL),
    // otel/src/auth_storage.rs:126
    ("codex.auth_storage.duration", OPERATIONAL),
    // 0.172.0: rmcp-client/src/oauth/store_lock.rs:68
    ("codex.auth_storage.lock_hold.duration", OPERATIONAL),
    // 0.172.0: rmcp-client/src/oauth/store_lock.rs:245
    ("codex.auth_storage.lock_wait.duration", OPERATIONAL),
    // otel/src/auth_storage.rs:126
    ("codex.auth_storage.refresh_persist.duration", OPERATIONAL),
    // cloud-config/src/service.rs:133
    ("codex.cloud_config_bundle.fetch.duration_ms", OPERATIONAL),
    // rollout/src/metadata.rs:208
    ("codex.db.backfill.duration_ms", OPERATIONAL),
    // core/src/hook_runtime.rs:960
    ("codex.hooks.run.duration_ms", COPY),
    // codex-mcp/src/connection_manager/catalog_telemetry.rs:47
    (
        "codex.mcp.binding_catalog.raw_definition_json_bytes",
        OPERATIONAL,
    ),
    // core/src/mcp_tool_call/telemetry.rs:89
    ("codex.mcp.call.duration_ms", COPY),
    // codex-mcp/src/rmcp_client.rs:1201
    ("codex.mcp.protocol_discovery.duration_ms", OPERATIONAL),
    // connectors/src/connector_runtime/mod.rs:396
    ("codex.mcp.tools.cache_publish.duration_ms", OPERATIONAL),
    // connectors/src/connector_runtime/persistence.rs:136
    ("codex.mcp.tools.cache_write.duration_ms", OPERATIONAL),
    // codex-mcp/src/rmcp_client.rs:757
    ("codex.mcp.tools.fetch_uncached.duration_ms", OPERATIONAL),
    // codex-mcp/src/connection_manager/tool_catalog.rs:772
    ("codex.mcp.tools.list.duration_ms", OPERATIONAL),
    // otel/src/events/session_telemetry.rs:289
    ("codex.multi_agent.spawn.phase.duration_ms", COPY),
    // core/src/tools/handlers/multi_agents_v2/wait.rs:99
    ("codex.multi_agent.wait.duration_ms", COPY),
    // 0.177.3: plugin-archive-verification/src/archive_signing_keys.rs:307
    (
        "codex.plugins.archive_signing_keys.fetch.duration_ms",
        OPERATIONAL,
    ),
    // 0.177.3: plugin-archive-verification/src/archive_verification.rs:292
    (
        "codex.plugins.archive_verification.duration_ms",
        OPERATIONAL,
    ),
    // 0.169.0: ext/mcp/src/catalog_observability.rs:14
    ("codex.plugins.catalog.entries", OPERATIONAL),
    // core-plugins/src/manager.rs:903
    ("codex.plugins.loaded_cache.load.duration_ms", OPERATIONAL),
    // core-plugins/src/manager.rs:863
    ("codex.plugins.loaded_cache.wait.duration_ms", OPERATIONAL),
    // model-provider/src/models_endpoint.rs:107
    ("codex.remote_models.fetch_update.duration_ms", OPERATIONAL),
    // models-manager/src/manager.rs:774
    ("codex.remote_models.load_cache.duration_ms", OPERATIONAL),
    // rollout/src/persistence_metrics.rs:415
    ("codex.rollout.persistence.bytes_removed", OPERATIONAL),
    // rollout/src/persistence_metrics.rs:342
    ("codex.rollout.persistence.item_bytes_v2", OPERATIONAL),
    // rollout/src/persistence_metrics.rs:478
    ("codex.rollout.persistence.turn_bytes_v2", OPERATIONAL),
    // thread-store/src/local/live_writer.rs:231
    ("codex.rollout.size_bytes", OPERATIONAL),
    // rollout/src/compression.rs:1203
    (
        "codex.rollout_compression.file.compressed_bytes",
        OPERATIONAL,
    ),
    // rollout/src/compression.rs:1221
    (
        "codex.rollout_compression.file.compression_ratio",
        OPERATIONAL,
    ),
    // rollout/src/compression.rs:1179
    ("codex.rollout_compression.file.duration_ms", OPERATIONAL),
    // rollout/src/compression.rs:1191
    ("codex.rollout_compression.file.source_bytes", OPERATIONAL),
    // rollout/src/compression.rs:1233
    (
        "codex.rollout_compression.materialize.duration_ms",
        OPERATIONAL,
    ),
    // rollout/src/compression/read_metrics.rs:118
    ("codex.rollout_compression.read.io_duration_ms", OPERATIONAL),
    // rollout/src/compression.rs:572
    ("codex.rollout_compression.run.duration_ms", OPERATIONAL),
    // thread-store/src/local/rollout_migration/telemetry.rs:94
    ("codex.rollout_migration.run.duration_ms", OPERATIONAL),
    // thread-store/src/local/rollout_migration/telemetry.rs:95
    ("codex.rollout_migration.run.io_bytes", OPERATIONAL),
    // exec-server/src/sandbox_integrity/telemetry.rs:41
    ("codex.sandbox_integrity.duration_ms", OPERATIONAL),
    // exec-server/src/sandbox_integrity/telemetry.rs:49
    ("codex.sandbox_integrity.preparation_ms", OPERATIONAL),
    // core/src/shell_snapshot.rs:221
    ("codex.shell_snapshot.duration_ms", OPERATIONAL),
    // core/src/tools/runtimes/unified_exec/snapshot_metrics.rs:69
    ("codex.shell_snapshot.wait_ms", OPERATIONAL),
    // 0.169.0: ext/skills/src/catalog_observability.rs:14
    ("codex.skills.catalog.entries", OPERATIONAL),
    // ext/skills/src/shadow_selection_experiment/mod.rs:353
    ("codex.skills.shadow_selection.catalog_entries", OPERATIONAL),
    // ext/skills/src/shadow_selection_experiment/mod.rs:352
    ("codex.skills.shadow_selection.duration_ms", OPERATIONAL),
    // ext/skills/src/shadow_selection_experiment/mod.rs:363
    ("codex.skills.shadow_selection.query_terms", OPERATIONAL),
    // ext/skills/src/shadow_selection_experiment/mod.rs:368
    ("codex.skills.shadow_selection.reduction_bps", OPERATIONAL),
    // ext/skills/src/shadow_selection_experiment/mod.rs:358
    (
        "codex.skills.shadow_selection.selected_entries",
        OPERATIONAL,
    ),
    // state/src/telemetry.rs:95
    ("codex.sqlite.init.duration_ms", OPERATIONAL),
    // state/src/telemetry.rs:141
    ("codex.sqlite.logs.write.bytes", OPERATIONAL),
    // state/src/telemetry.rs:140
    ("codex.sqlite.logs.write.duration_ms", OPERATIONAL),
    // state/src/telemetry.rs:142
    ("codex.sqlite.logs.write.entries", OPERATIONAL),
    // state/src/telemetry.rs:143
    ("codex.sqlite.logs.write.max_entry_bytes", OPERATIONAL),
    // state/src/telemetry.rs:165
    ("codex.sqlite.reclamation.duration_ms", OPERATIONAL),
    // state/src/telemetry.rs:167
    ("codex.sqlite.reclamation.pages", OPERATIONAL),
    // 0.177.3: statsig/src/telemetry.rs:110-122
    ("codex.statsig.snapshot.configs", OPERATIONAL),
    ("codex.statsig.snapshot.gates", OPERATIONAL),
    ("codex.statsig.update.duration", OPERATIONAL),
    // otel/src/events/session_telemetry.rs:1318
    ("codex.tool.call.duration_ms", COPY),
    // core/src/tools/metadata_metrics.rs:35
    ("codex.tool_metadata.shed_bytes", OPERATIONAL),
    // core/src/tasks/mod.rs:426
    ("codex.turn.e2e_duration_ms", COPY),
    // core/src/state/turn_token_usage.rs:40
    ("codex.turn.token_usage", COPY),
    // core/src/tasks/mod.rs:755
    ("codex.turn.tool.call", COPY),
    // core/src/turn_timing.rs:40
    ("codex.turn.ttfm.duration_ms", COPY),
    // otel/src/events/session_telemetry.rs:383
    ("codex.turn.ttft.duration_ms", COPY),
    // tui/src/chatwidget/realtime.rs:1802
    ("codex.voice.session.duration", OPERATIONAL),
    // ext/web-search/src/tool.rs:159
    ("codex.web_search.results.payload_bytes", OPERATIONAL),
    // tui/src/app/event_dispatch.rs:2440
    (
        "codex.windows_sandbox.elevated_setup_duration_ms",
        OPERATIONAL,
    ),
    // core/src/windows_sandbox.rs:427
    ("codex.windows_sandbox.setup_duration_ms", OPERATIONAL),
    // exec-server/src/telemetry.rs:295
    ("exec_server_process_duration_seconds", OPERATIONAL),
    // exec-server/src/telemetry.rs:243
    (
        "exec_server_remote_registration_duration_seconds",
        OPERATIONAL,
    ),
    // exec-server/src/telemetry.rs:247
    (
        "exec_server_remote_rendezvous_connect_duration_seconds",
        OPERATIONAL,
    ),
    // exec-server/src/telemetry.rs:167
    ("exec_server_request_duration_seconds", OPERATIONAL),
    // exec-server/src/telemetry.rs:184
    ("exec_server_request_queue_duration_seconds", OPERATIONAL),
    // exec-server/src/telemetry.rs:173
    ("exec_server_request_total_duration_seconds", OPERATIONAL),
];

/// The observable gauges.
pub(super) const GAUGES: &[(&str, SkipRule)] = &[
    // exec-server/src/telemetry.rs:406
    ("exec_server_connections_active", OPERATIONAL),
    // exec-server/src/telemetry.rs:416
    ("exec_server_processes_active", OPERATIONAL),
];
