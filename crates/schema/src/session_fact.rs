//! The stored session facts: the link loop's `core.session_facts` consumer writes one row per
//! session with the sessions feature's rule, and no row type does.

use crate::Column;

/// The link queue's consumer that stores session facts: with [`SESSION_FACTS_VERSION`], it keys
/// the consumer's batches in `core_link` and its rows' versions in [`SESSION_FACT_TABLE`].
pub const SESSION_FACTS_CONSUMER: &str = "core.session_facts";

/// The version of the sessions feature's `session_facts_insert_sql` rule. A change to the rule,
/// or to anything it reads, bumps it, which stores every session again.
pub const SESSION_FACTS_VERSION: u32 = 10;

/// The stored session facts' ClickHouse table.
pub const SESSION_FACT_TABLE: &str = "core_session_fact";

/// [`SESSION_FACT_TABLE`]'s columns with their data classes, in table order, each as its source
/// column classes it.
pub const SESSION_FACT_COLUMNS: &[Column] = &[
    Column::meta("tenant_id"),
    Column::meta("session_id"),
    Column::meta("linker_version"),
    Column::meta("generation"),
    Column::meta("settled_at"),
    Column::meta("is_deleted"),
    Column::meta("root_session_id"),
    Column::meta("parent_session_id"),
    Column::meta("harness"),
    Column::meta("harness_version"),
    Column::meta("entrypoint"),
    Column::identity("cwd"),
    Column::identity("git_branch"),
    Column::identity("codex_git_commit"),
    Column::identity("git_repository_url"),
    Column::meta("relation"),
    Column::meta("spawned_by"),
    Column::meta("is_background"),
    Column::meta("start"),
    Column::meta("end"),
    Column::meta("end_status"),
    Column::meta("end_reason"),
    Column::identity("title"),
    Column::meta("orchestrator"),
    Column::identity("orchestrator_thread_title"),
    Column::identity("orchestrator_worktree"),
    Column::identity("orchestrator_branch"),
    Column::meta("turn_count"),
    Column::meta("harness_turn_count"),
    Column::meta("tool_call_count"),
    Column::meta("failed_tool_call_count"),
    Column::meta("denied_tool_call_count"),
    Column::meta("error_count"),
    Column::meta("retryable_error_count"),
    Column::meta("wait_count"),
    Column::meta("wait_ms"),
    Column::meta("compaction_count"),
    Column::meta("hook_run_count"),
    Column::meta("cost_reported_nano_usd"),
    Column::identity("account_emails"),
    Column::meta("last_activity_at"),
    Column::identity("artifacts"),
    Column::meta("llm_call_count"),
    Column::meta("models"),
    Column::identity("accounts"),
    Column::identity("installs"),
    Column::identity("identities"),
    Column::meta("context_peak_tokens"),
    Column::meta("input_uncached"),
    Column::meta("cache_read"),
    Column::meta("cache_write_5m"),
    Column::meta("cache_write_1h"),
    Column::meta("cache_write_unspecified"),
    Column::meta("output"),
    Column::meta("included_nano_usd"),
    Column::meta("overflow_nano_usd"),
    Column::meta("metered_nano_usd"),
    Column::meta("unknown_nano_usd"),
    Column::meta("unpriced_line_count"),
    Column::meta("context_window_tokens"),
    Column::meta("price_digest"),
];
