//! Metric registry, its compilation to SQL, the query and statement types feature crates build, and
//! the SQL expressions metrics share.
//!
//! Each metric is defined once, in its feature crate, as its records and the SQL aggregate
//! expressions of its values. The API, alerts and MCP send a [`MetricQuery`]; the definition
//! compiles it to one parameterized ClickHouse statement around its records, and `scry-store`
//! runs it.

mod call_sql;
mod claude_code_span;
mod link_health;
mod message_sql;
mod metric;
mod price_catalog;
mod project;
mod range;
mod session_step_sql;
mod session_title;
mod slow_tag;
#[cfg(any(test, feature = "test-util"))]
pub mod test_util;
mod tool_call_sql;
mod wait_sql;

pub(crate) use call_sql::stored_call_lines_without_person_sql;
pub use call_sql::{
    AccountKind, BillingKind, CALL_LINES_CONSUMER, CALL_LINES_READS, CALL_LINES_VERSION,
    HARNESS_SQL, LONG_PROMPT_ABOVE_SQL, PREVIOUS_BRACKETING_SAMPLE_COUNT, PRICE_DICTIONARIES,
    PersonColumns, PersonSql, SAMPLE_REACH_DAYS, SESSIONS_PARAM_SQL, SpendBasis,
    call_lines_insert_sql, calls_sql, calls_without_otel_facet_sql, has_calls_sql, host_names_sql,
    host_person_join_sql, is_call_sql, kept_call_lines_insert_sql, kinds_sum_sql, person_sql,
    price_digest_sql, priced_call_lines_sql, priced_rows_sql, priced_session_call_lines_sql,
    served_by_another_model_sql, sessions_in_range_sql, sessions_param, stored_call_lines_sql,
    stored_session_call_lines_sql,
};
pub use claude_code_span::{claude_code_tool_call_spans_sql, claude_code_turn_spans_sql};
pub use link_health::{
    RelinkedCount, current_links_sql, links_from_scalar_sql, links_scalar_sql, message_turns_sql,
    pending_from_sql, raw_line_read_fallbacks_sql, relinked_units_query, run_lines_sql,
    unlinked_rows_sql, unresolved_tail_hashes_sql,
};
pub use message_sql::{
    MESSAGE_CONTENT_PICK, PickedRevision, REQUEST_PART_PICK, REQUEST_SETTINGS_PICK,
    TOOL_INPUT_PICK, TOOL_RESULT_PICK, messages_sql, session_messages_sql, shown_message_sql,
};
pub use metric::{
    Aggregate, BUCKETS_MAX, ColumnName, CompileError, CompiledMetric, CompiledQuery,
    DEFAULT_PAGE_SIZE, Dimension, DimensionFilter, EmptyBucket, InvalidIdentifierError,
    InvalidMetricError, InvalidPageSizeError, InvalidRegistryError, MetricDef, MetricPage,
    MetricQuery, MetricRow, MetricUnit, MetricValue, MonitorParameter, MonitorStatement,
    PAGE_SIZE_MAX, POINTS_MAX, Page, PageSize, Param, ParamValue, Percentile, QueryShape,
    RANGE_END_SQL, RANGE_START_SQL, Records, Registry, SortDirection, Statement, TENANT_PARAM_SQL,
    TENANT_SQL, TableOrder, TenantCondition, dimension_column_sql, tenant_and_range_sql,
    ts_in_range_sql,
};
pub use price_catalog::{
    CatalogModel, CatalogPrice, MatchRule, ParsePriceCatalogError, ParseTokenBucketError,
    PriceCatalog, PriceSpeed, PromptTier, TokenBucket, call_tokens_max, epoch_day, price_catalog,
};
pub use project::{project_params, project_sql};
pub use range::{
    BucketUnit, CalendarBucket, InvalidCalendarBucketError, InvalidTimeRangeError,
    InvalidTimeZonesError, TimeRange, TimeZone, TimeZones,
};
pub use session_step_sql::{
    SESSION_STEPS_CONSUMER, SESSION_STEPS_READS, SESSION_STEPS_VERSION, ShownStepFactsSql,
    latest_by_end_sql, session_steps_insert_sql, shown_step_facts_sql, stale_session_steps_sql,
    stored_session_steps_sql,
};
pub use session_title::{NEWEST_ROW_ORDER, antigravity_summary_order_sql, session_titles_sql};
pub use slow_tag::{
    DAYS_PARAM_SQL, SLOW_THRESHOLD_SAMPLES_MIN, SLOW_THRESHOLD_WINDOW_DAYS,
    SLOW_THRESHOLDS_CONSUMER, SLOW_THRESHOLDS_VERSION, SlowTag, SlowTagSql,
    slow_thresholds_insert_sql, stored_slow_thresholds_sql,
};
pub use tool_call_sql::{
    codex_tool_call_facets_sql, tool_call_exit_code_sql, tool_call_spawned_session_sql,
    tool_call_status_sql,
};
pub use wait_sql::{wait_ends_sql, wait_links_sql};
