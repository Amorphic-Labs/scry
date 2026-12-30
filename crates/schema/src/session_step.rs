//! The stored timeline steps: the link loop's `core.session_steps` consumer writes each session's
//! steps with scry-query's rule, and no row type does.

use crate::Column;

/// The stored timeline steps' ClickHouse table.
pub const SESSION_STEP_TABLE: &str = "core_session_step";

/// [`SESSION_STEP_TABLE`]'s columns with their data classes, in table order.
///
/// A hook's command line can name paths and accounts, as on `core_hook_run`; the host is a host
/// id, as in every row's header.
pub const SESSION_STEP_COLUMNS: &[Column] = &[
    Column::meta("tenant_id"),
    Column::meta("session_id"),
    Column::meta("linker_version"),
    Column::meta("generation"),
    Column::meta("event_id"),
    Column::meta("ts"),
    Column::meta("stream"),
    Column::meta("host"),
    Column::meta("kind"),
    Column::meta("turn_id"),
    Column::meta("parent_id"),
    Column::meta("start"),
    Column::meta("end"),
    Column::meta("status"),
    Column::meta("started_by"),
    Column::meta("codex_ttft_ms"),
    Column::meta("reported_input_tokens"),
    Column::meta("reported_output_tokens"),
    Column::meta("requested_model"),
    Column::meta("served_model"),
    Column::meta("cost_reported_nano_usd"),
    Column::meta("ttft_ms"),
    Column::meta("stop_reason"),
    Column::meta("failed_attempt_count"),
    Column::meta("name"),
    Column::meta("tool_kind"),
    Column::meta("category"),
    Column::meta("server"),
    Column::meta("permission_decision"),
    Column::meta("decision_source"),
    Column::meta("exit_code"),
    Column::meta("result_size_bytes"),
    Column::meta("spawned_session_id"),
    Column::meta("codex_has_run"),
    Column::meta("shell_stages"),
    Column::meta("wait_kind"),
    Column::meta("event"),
    Column::identity("command"),
    Column::meta("trigger"),
    Column::meta("tokens_before"),
    Column::meta("tokens_after"),
    Column::meta("is_tokens_after_estimated"),
    Column::meta("skill_name"),
    Column::meta("subagent_type"),
    Column::meta("error_type"),
    Column::meta("bash_command_class"),
    Column::meta("permission_check_ms"),
    Column::meta("shell_parse_status"),
    Column::meta("context_tokens"),
    Column::meta("first_reader_id"),
    Column::meta("prompt_growth_tokens"),
    Column::meta("has_shrunk"),
    Column::meta("is_compaction_request"),
    Column::meta("context_costs"),
    Column::meta("price_digest"),
];
