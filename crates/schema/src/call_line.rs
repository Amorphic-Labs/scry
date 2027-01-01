//! The stored call lines: the link loop's `core.call_lines` consumer writes them with
//! scry-query's rule, and no row type does.

use crate::Column;

/// The stored call lines' ClickHouse table.
pub const CALL_LINE_TABLE: &str = "core_llm_call_line";

/// [`CALL_LINE_TABLE`]'s columns with their data classes, in table order.
///
/// The identities a person is read from (an account, an email, a `scry.person`) name a person,
/// as on the OTel facet they come from; the host is a host id, as in every row's header.
pub const CALL_LINE_COLUMNS: &[Column] = &[
    Column::meta("tenant_id"),
    Column::meta("session_id"),
    Column::meta("llm_call_id"),
    Column::meta("line"),
    Column::meta("linker_version"),
    Column::meta("generation"),
    Column::meta("ts"),
    Column::meta("turn_id"),
    Column::meta("host"),
    Column::meta("stream"),
    Column::meta("harness"),
    Column::meta("call_model"),
    Column::meta("requested_model"),
    Column::meta("speed"),
    Column::meta("service_tier"),
    Column::meta("region"),
    Column::identity("account"),
    Column::meta("account_kind"),
    Column::identity("user_email"),
    Column::identity("scry_person"),
    Column::meta("started_by"),
    Column::meta("turn_start"),
    Column::meta("billing_kind"),
    Column::meta("line_count"),
    Column::meta("iteration"),
    Column::meta("line_model"),
    Column::meta("input_uncached"),
    Column::meta("cache_read"),
    Column::meta("cache_write_5m"),
    Column::meta("cache_write_1h"),
    Column::meta("cache_write_unspecified"),
    Column::meta("output"),
    Column::meta("call_input_uncached"),
    Column::meta("call_cache_read"),
    Column::meta("call_cache_write_5m"),
    Column::meta("call_cache_write_1h"),
    Column::meta("call_output"),
    Column::meta("call_prompt_tokens"),
    Column::meta("duration_ms"),
    Column::meta("ttft_ms"),
    Column::meta("attempts"),
    Column::meta("is_kept"),
    Column::meta("source"),
];
