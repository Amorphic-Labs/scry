//! The sessions that cost the most in a range, for the usage page's sessions table, and the
//! tree-root rule ([`TreeLines`]) and ranking tuple ([`ranking_sql`]) that the work costs share.

use scry_query::{
    BillingKind, CompiledQuery, Param, ParamValue, SpendBasis, TENANT_SQL, TimeRange, is_call_sql,
    kinds_sum_sql, sessions_in_range_sql, tenant_and_range_sql,
};
use scry_schema::SESSION_FACT_TABLE;
use serde::Deserialize;

use crate::{IS_CACHE_REBUILD_SQL, IS_PRICED_SQL, cache_write_cost_sql};

/// One session's usage over the range, its estimated cost kept per billing kind.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionCostRow {
    /// The session, as 32 lowercase hex digits.
    pub session_id: String,
    /// The harness that ran it.
    pub harness: String,
    /// Its title, from its stored facts; null when it has none or until they are stored.
    pub title: Option<String>,
    /// Its working folder, from its stored facts; null when unknown or until they are stored.
    pub cwd: Option<String>,
    /// The model it spent the most on in the range, summed over its lines of that model and
    /// compared in the ranking's order of billing kinds ([`SpendBasis`]).
    pub model: String,
    /// Its turns, over its whole life, from its stored facts; 0 until they are stored.
    pub turn_count: u64,
    /// Its model calls in the range.
    pub llm_call_count: u64,
    /// Its tokens in the range, every bucket.
    pub token_count: u64,
    /// Its new tokens in the range: output, uncached input and cache writes, without cache reads.
    pub new_token_count: u64,
    /// Estimated cost of its `included` calls, in nano-dollars.
    pub included_nano_usd: u64,
    /// Estimated cost of its `overflow` calls.
    pub overflow_nano_usd: u64,
    /// Estimated cost of its `metered` calls.
    pub metered_nano_usd: u64,
    /// Estimated cost of its `unknown` calls.
    pub unknown_nano_usd: u64,
    /// Lines excluded from the estimate because all counts or a required rate are missing.
    pub unpriced_line_count: u64,
}

/// One root session's usage over the range with its tree's rolled up: the cost, calls and tokens
/// of every session below it inside the range count as its own do.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TreeCostRow {
    /// The root session, as 32 lowercase hex digits.
    pub session_id: String,
    /// The harness that ran the tree's calls.
    pub harness: String,
    /// The root's title, from its stored facts; null when it has none or until they are stored.
    pub title: Option<String>,
    /// The root's working folder, from its stored facts; null when unknown or until they are
    /// stored.
    pub cwd: Option<String>,
    /// The model the tree spent the most on in the range, compared in the ranking's order of
    /// billing kinds ([`SpendBasis`]).
    pub model: String,
    /// The root's turns, over its whole life, from its stored facts; 0 until they are stored.
    pub turn_count: u64,
    /// The tree's model calls in the range.
    pub llm_call_count: u64,
    /// The tree's tokens in the range, every bucket.
    pub token_count: u64,
    /// The tree's new tokens in the range: output, uncached input and cache writes.
    pub new_token_count: u64,
    /// Estimated cost of the tree's `included` calls in the range, in nano-dollars.
    pub included_nano_usd: u64,
    /// Estimated cost of the tree's `overflow` calls.
    pub overflow_nano_usd: u64,
    /// Estimated cost of the tree's `metered` calls.
    pub metered_nano_usd: u64,
    /// Estimated cost of the tree's `unknown` calls.
    pub unknown_nano_usd: u64,
    /// Lines excluded from the tree's estimate because all counts or a required rate are missing.
    pub unpriced_line_count: u64,
    /// Estimated cost of the root's own `included` calls in the range.
    pub own_included_nano_usd: u64,
    /// Estimated cost of the root's own `overflow` calls.
    pub own_overflow_nano_usd: u64,
    /// Estimated cost of the root's own `metered` calls.
    pub own_metered_nano_usd: u64,
    /// Estimated cost of the root's own `unknown` calls.
    pub own_unknown_nano_usd: u64,
    /// The sessions below the root that made a call in the range, as stored session facts place
    /// them in its tree.
    pub child_session_count: u64,
    /// The root's own compactions, over its whole life, from its stored facts; 0 until they are
    /// stored.
    pub compaction_count: u64,
    /// The largest input one of the root's own calls sent, in tokens, over its whole life; null
    /// without a call or before its facts are stored.
    pub context_peak_tokens: Option<u64>,
    /// That call's model's context window, in tokens; null when unknown.
    pub context_window_tokens: Option<u64>,
    /// The cache-write cost of the tree's `included` Claude Code calls in the range that followed
    /// an idle gap past the cache's lifetime (`usage.cache_rebuild_cost`), in nano-dollars.
    pub cache_rebuild_included_nano_usd: u64,
    /// The same of its `overflow` calls.
    pub cache_rebuild_overflow_nano_usd: u64,
    /// The same of its `metered` calls.
    pub cache_rebuild_metered_nano_usd: u64,
    /// The same of its `unknown` calls.
    pub cache_rebuild_unknown_nano_usd: u64,
}

/// The billing kinds a ranking by `basis` compares, one group after another: the basis's own
/// kinds, then money spent and plan value in that order, each unless it is the basis, then
/// `unknown` unless the basis already holds it, so sessions or work groups equal in the basis keep
/// a meaningful order.
const fn ranked_kinds(basis: SpendBasis) -> [&'static [BillingKind]; 3] {
    const SPENT: &[BillingKind] = SpendBasis::Spent.kinds();
    const PLAN_VALUE: &[BillingKind] = SpendBasis::PlanValue.kinds();
    const UNKNOWN: &[BillingKind] = &[BillingKind::Unknown];
    match basis {
        SpendBasis::Total => [SpendBasis::Total.kinds(), SPENT, PLAN_VALUE],
        SpendBasis::Spent => [SPENT, PLAN_VALUE, UNKNOWN],
        SpendBasis::PlanValue => [PLAN_VALUE, SPENT, UNKNOWN],
    }
}

/// The tuple a ranking by `basis` compares, from each kind's `<prefix><kind><suffix>` column.
pub(crate) fn ranking_sql(basis: SpendBasis, prefix: &str, suffix: &str) -> String {
    let groups = ranked_kinds(basis).map(|kinds| kinds_sum_sql(kinds, prefix, suffix));
    format!("({})", groups.join(", "))
}

/// The `limit` sessions of the reading tenant that cost the most of `basis` in `range`.
///
/// Highest first; sessions equal in it rank by money spent, plan value and billing unknown, in
/// that order, past the basis's own kinds. Each row keeps every billing kind apart.
pub fn costliest_sessions(
    range: TimeRange,
    limit: u32,
    basis: SpendBasis,
) -> CompiledQuery<SessionCostRow> {
    CompiledQuery::over(
        range,
        costliest_sql(Rollup::Session, basis),
        limit_params(limit),
    )
}

/// The `limit` root sessions of the reading tenant whose trees cost the most of `basis` in `range`.
///
/// Highest first and ranked as [`costliest_sessions`] ranks, each tree's sessions under the root
/// that stored session facts name.
///
/// A root counts when any session of its tree made a call in the range, wherever the root
/// started. A session whose facts aren't stored yet counts as its own root.
pub fn costliest_trees(
    range: TimeRange,
    limit: u32,
    basis: SpendBasis,
) -> CompiledQuery<TreeCostRow> {
    CompiledQuery::over(
        range,
        costliest_sql(Rollup::Tree, basis),
        limit_params(limit),
    )
}

fn limit_params(limit: u32) -> Vec<Param> {
    vec![Param::new("limit", ParamValue::UInt32(limit))]
}

/// Which session a line's cost counts under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rollup {
    /// Its own session.
    Session,
    /// Its session's tree root.
    Tree,
}

/// The parts of [`costliest_sql`] a rollup decides: where the lines come from and the column
/// they rank by, the set of ranked sessions the read of stored facts keeps to, and a tree's extra
/// per-model sums and output columns.
struct RollupSql {
    lines: String,
    ranked: &'static str,
    in_ranked: String,
    spend: String,
    columns: String,
}

/// Each billing kind's `sumIf` of `cost` over the lines `condition` (`AND …`, or empty) keeps,
/// as `per_model_<prefix><kind>`.
fn per_kind_sums(prefix: &str, condition: &str, cost: &str) -> String {
    BillingKind::ALL
        .map(|kind| {
            let kind = kind.as_str();
            format!("sumIf({cost}, billing_kind = '{kind}'{condition}) AS per_model_{prefix}{kind}")
        })
        .join(", ")
}

/// [`per_kind_sums`]' sums over a ranked session's models, as `<prefix><kind>_nano_usd`.
fn per_kind_columns(prefix: &str) -> String {
    BillingKind::ALL
        .map(|kind| {
            let kind = kind.as_str();
            format!("sum(model_spend.per_model_{prefix}{kind}) AS {prefix}{kind}_nano_usd")
        })
        .join(", ")
}

impl Rollup {
    fn sql(self) -> RollupSql {
        match self {
            // The sessions with calls in range, from a plain read of those calls: the read of stored
            // facts keeps to them, never the tenant's whole history. A read of the priced lines
            // would run their joins again, since ClickHouse inlines a view.
            Self::Session => RollupSql {
                lines: "llm_usage_lines".to_owned(),
                ranked: "session_id",
                in_ranked: format!("IN {}", sessions_in_range_sql()),
                spend: String::new(),
                columns: String::new(),
            },
            Self::Tree => tree_sql(),
        }
    }
}

/// The range's priced lines, each with the root of its session's tree, and those roots.
pub(crate) struct TreeLines {
    /// `llm_usage_lines`' rows over the range, each with `tree_id`: its session's root as stored
    /// session facts name it, else the session itself while its facts aren't stored.
    pub(crate) lines: String,
    /// `IN` and a subquery naming every `tree_id` the lines hold, and possibly more, for keeping a
    /// read of the roots' metadata to them.
    pub(crate) in_roots: String,
}

impl TreeLines {
    /// The lines of the range the query binds.
    pub(crate) fn new() -> Self {
        // A tree names its sessions in range in many reads, so it takes the sessions of every
        // call row in range, a superset without `sessions_in_range_sql`'s facet checks, which
        // ClickHouse would run again at each: every read keyed by them joins back to the lines,
        // so a session no call counts adds nothing.
        let range = tenant_and_range_sql();
        let sessions_in_range = format!(
            "(SELECT session_id FROM core_llm_call WHERE {range} \
              UNION ALL SELECT session_id FROM core_llm_call_otel WHERE {range})"
        );
        let members = tree_members_sql(&format!("IN {sessions_in_range}"));
        Self {
            lines: with_tree_id_sql("llm_usage_lines", &members),
            in_roots: format!(
                "IN (SELECT member_root FROM {members} \
                  UNION ALL SELECT session_id FROM {sessions_in_range})"
            ),
        }
    }
}

/// Each session in `sessions` (`IN` and a subquery), keyed `member_id`, with its tree's root,
/// `member_root`, as its newest stored facts name it; a session whose facts aren't stored has no
/// row.
pub(crate) fn tree_members_sql(sessions: &str) -> String {
    // Read by the session: `root_session_id` is off the table's key, so no read here filters on
    // it. `FINAL` drops a session whose newest row is deleted.
    format!(
        "(SELECT session_id AS member_id, root_session_id AS member_root \
          FROM {SESSION_FACT_TABLE} FINAL WHERE {TENANT_SQL} AND session_id {sessions})"
    )
}

/// `rows` (a table or subquery with `session_id`), each row with `tree_id`, its session's root
/// among `members` ([`tree_members_sql`]), else the session itself.
pub(crate) fn with_tree_id_sql(rows: &str, members: &str) -> String {
    format!(
        "(SELECT tree_row.*, coalesce(member.member_root, tree_row.session_id) AS tree_id \
          FROM {rows} AS tree_row \
          LEFT JOIN (SELECT member_id, toNullable(member_root) AS member_root \
            FROM {members}) AS member ON member.member_id = tree_row.session_id)"
    )
}

/// The reads of a tree rollup.
fn tree_sql() -> RollupSql {
    let TreeLines {
        lines,
        in_roots: in_ranked,
    } = TreeLines::new();
    RollupSql {
        lines: format!(
            "(SELECT *, toBool({IS_PRICED_SQL} AND {IS_CACHE_REBUILD_SQL}) AS is_cache_rebuild \
              FROM {lines})"
        ),
        ranked: "tree_id",
        // The children are the tree's sessions below the root with calls in the range.
        spend: format!(
            ", {}, {}, uniqExactStateIf(session_id, session_id != tree_id) AS per_model_children",
            per_kind_sums(
                "own_",
                " AND session_id = tree_id",
                "ifNull(cost_estimated_nano_usd, 0)"
            ),
            per_kind_sums(
                "cache_rebuild_",
                " AND is_cache_rebuild",
                &cache_write_cost_sql()
            ),
        ),
        columns: format!(
            ", {}, uniqExactMerge(model_spend.per_model_children) AS child_session_count, \
             any(fact.fact_compaction_count) AS compaction_count, \
             any(fact.fact_context_peak_tokens) AS context_peak_tokens, \
             any(fact.fact_context_window_tokens) AS context_window_tokens, {}",
            per_kind_columns("own_"),
            per_kind_columns("cache_rebuild_"),
        ),
        in_ranked,
    }
}

fn costliest_sql(rollup: Rollup, basis: SpendBasis) -> String {
    let RollupSql {
        lines,
        ranked,
        in_ranked,
        spend,
        columns,
    } = rollup.sql();
    let tokens = "prompt_tokens + ifNull(output, 0)";
    // New tokens leave cache reads out, as Usage's Tokens figure does: they would dominate the sum,
    // and track context length rather than work.
    let new_tokens = format!("toUInt64({tokens} - ifNull(cache_read, 0))");
    // One row per ranked session and model first, so its top model is the one its lines of
    // that model cost the most on together; a call whose iterations ran on two models counts
    // under each there, and once in its `llm_call_count`. `FINAL` gives one fact row per session,
    // since each stored version would count its spend again, and no row for a deleted one.
    format!(
        "SELECT lower(hex(model_spend.ranked_id)) AS session_id, \
            any(model_spend.per_model_harness) AS harness, \
            any(fact.fact_title) AS title, any(fact.fact_cwd) AS cwd, \
            argMax(model_spend.line_model, {model_ranking}) AS model, \
            any(fact.fact_turn_count) AS turn_count, \
            uniqExactMerge(model_spend.per_model_calls) AS llm_call_count, \
            sum(model_spend.per_model_tokens) AS token_count, \
            sum(model_spend.per_model_new_tokens) AS new_token_count, {kind_columns}, \
            sum(model_spend.per_model_unpriced_lines) AS unpriced_line_count{columns} \
         FROM (SELECT {ranked} AS ranked_id, line_model, any(harness) AS per_model_harness, \
                uniqExactStateIf(llm_call_id, {is_call}) AS per_model_calls, sum({tokens}) AS per_model_tokens, \
                sum({new_tokens}) AS per_model_new_tokens, {costs_by_kind}{spend}, \
                countIf(cost_estimated_nano_usd IS NULL) AS per_model_unpriced_lines \
               FROM {lines} GROUP BY ranked_id, line_model) AS model_spend \
         LEFT JOIN (SELECT session_id AS fact_id, title AS fact_title, cwd AS fact_cwd, \
                turn_count AS fact_turn_count, compaction_count AS fact_compaction_count, \
                context_peak_tokens AS fact_context_peak_tokens, \
                context_window_tokens AS fact_context_window_tokens \
            FROM {SESSION_FACT_TABLE} FINAL WHERE {TENANT_SQL} AND session_id {in_ranked}) \
            AS fact ON fact.fact_id = model_spend.ranked_id \
         GROUP BY model_spend.ranked_id \
         ORDER BY {ranking} DESC, session_id \
         LIMIT {{limit:UInt32}}",
        kind_columns = per_kind_columns(""),
        is_call = is_call_sql("source"),
        model_ranking = ranking_sql(basis, "model_spend.per_model_", ""),
        ranking = ranking_sql(basis, "", "_nano_usd"),
        costs_by_kind = per_kind_sums("", "", "ifNull(cost_estimated_nano_usd, 0)"),
    )
}

#[cfg(test)]
mod tests {
    use scry_query::SpendBasis;

    use super::ranking_sql;

    #[test]
    fn total_ranks_by_every_kind_added_then_spent_then_plan_value() {
        assert_eq!(
            ranking_sql(SpendBasis::Total, "", "_nano_usd"),
            "(included_nano_usd + overflow_nano_usd + metered_nano_usd + unknown_nano_usd, \
             metered_nano_usd + overflow_nano_usd, included_nano_usd)"
        );
    }
}
