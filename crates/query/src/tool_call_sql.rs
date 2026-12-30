//! A tool call's outcome, which every reader of it takes from the same rows in the same order: a
//! Codex call's item facet, then its cell facet's status, then its end, then its own row. The
//! facets hold a fact only where the end lacks it, so they never hide one the end knows. Core's
//! `tool_calls` view (`20261228105809_records_views.sql`) writes the status rule out in its own SQL,
//! so a change to it changes that view too.

use crate::metric::TenantCondition;

/// Each tool call's Codex item and cell facets, as a subquery for a `LEFT JOIN` on `facet_call`.
///
/// It reads the `core_codex_tool_call_item` and `core_codex_tool_call_cell` rows of the tenant
/// `tenant_condition` keeps that meet `condition`, a SQL condition on their `session_id` or
/// `event_id`. Columns, one row per tool call with either facet: `facet_call` (its `event_id`),
/// and the `facet_status`, `facet_exit_code` and `facet_spawned_session_id` that
/// [`tool_call_status_sql`], [`tool_call_exit_code_sql`] and [`tool_call_spawned_session_sql`]
/// read, each null for a call the join finds no facet for and for an inner command, whose end
/// holds them, and the `facet_result_size_bytes` that `tool_call_result_size_sql` reads, null
/// for a model-level call, whose end holds it. `facet_status` is the item's, else the cell's: a
/// code-mode `exec` or `wait` call's item, when it has one, states no status. The exit code,
/// spawned session and result size are the item's.
pub fn codex_tool_call_facets_sql(tenant_condition: TenantCondition, condition: &str) -> String {
    format!(
        "(SELECT event_id AS facet_call, \
            coalesce(anyIf(status, is_item), anyIf(status, NOT is_item)) AS facet_status, \
            any(exit_code) AS facet_exit_code, any(spawned_session_id) AS facet_spawned_session_id, \
            any(result_size_bytes) AS facet_result_size_bytes \
         FROM (SELECT event_id, status, exit_code, spawned_session_id, result_size_bytes, \
                   true AS is_item \
               FROM core_codex_tool_call_item WHERE {tenant_condition} AND ({condition}) \
               UNION ALL \
               SELECT event_id, status, NULL, NULL, NULL, false \
               FROM core_codex_tool_call_cell WHERE {tenant_condition} AND ({condition})) \
         GROUP BY facet_call)"
    )
}

/// A tool call's status, as SQL: its Codex item's or cell's, else its end's, else its own row's.
///
/// `facets` is the alias of the [`codex_tool_call_facets_sql`] join, `end_status` must be null
/// for a call with no end, and `call_status` is the call row's. A Codex model-level call's end
/// says `unknown`, because the rollout keeps no success flag, so its facets' status goes first;
/// an inner command's facets hold none, so its end's shows.
pub fn tool_call_status_sql(facets: &str, end_status: &str, call_status: &str) -> String {
    format!("coalesce({facets}.facet_status, {end_status}, {call_status})")
}

/// A tool call's exit code, as SQL: its Codex item's, else its end's `end_exit_code`, with
/// `facets` the alias of the [`codex_tool_call_facets_sql`] join.
pub fn tool_call_exit_code_sql(facets: &str, end_exit_code: &str) -> String {
    format!("coalesce({facets}.facet_exit_code, {end_exit_code})")
}

/// The session a tool call spawned, as SQL: its Codex item's, else its end's
/// `end_spawned_session_id`, with `facets` the alias of the [`codex_tool_call_facets_sql`]
/// join.
pub fn tool_call_spawned_session_sql(facets: &str, end_spawned_session_id: &str) -> String {
    format!("coalesce({facets}.facet_spawned_session_id, {end_spawned_session_id})")
}

/// A tool call's result size, as SQL: its end's `end_result_size_bytes`, else its Codex item's,
/// with `facets` the alias of the [`codex_tool_call_facets_sql`] join.
///
/// Only the end's size takes a share of tool context: an inner command's output went to its
/// code-mode cell, not the model.
pub(crate) fn tool_call_result_size_sql(facets: &str, end_result_size_bytes: &str) -> String {
    format!("coalesce({end_result_size_bytes}, {facets}.facet_result_size_bytes)")
}
