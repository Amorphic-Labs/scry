//! Claude Code's extra-usage state per account: whether it is on, why not, and since when, so a
//! counter the usage cache stopped sending reads as "off" rather than as no data.

use chrono::{DateTime, Utc};
use scry_query::{CompiledQuery, RANGE_END_SQL, RANGE_START_SQL, TENANT_SQL, TimeRange};
use scry_schema::HarnessKind;
use serde::Deserialize;

use crate::readings::EXTRA_USAGE_WINDOW;

/// A Claude Code account's extra-usage state at its latest reading in a range, each field as the
/// usage cache states it; a field is null when the reading holds none.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtraUsageState {
    /// The login's account; null when unknown.
    pub account: Option<String>,
    /// Whether extra usage is switched on.
    pub is_enabled: Option<bool>,
    /// Why extra usage is off, as the server spells it, such as `org_level_disabled_until`.
    pub disabled_reason: Option<String>,
    /// Whether the spend limit is reached.
    pub is_spend_limit_reached: Option<bool>,
    /// Whether the person switched extra usage off themselves.
    pub is_user_disabled: Option<bool>,
    /// The monthly limit, in cents.
    pub monthly_limit_cents: Option<u64>,
    /// The currency, such as `USD`.
    pub currency: Option<String>,
    /// The first reading of the range in this state; null when every reading of the range is in
    /// it, so it held since before the range.
    pub since: Option<DateTime<Utc>>,
    /// When the provider computed the latest reading.
    pub fetched_at: DateTime<Utc>,
}

/// Each Claude Code account's extra-usage state at its latest reading over `range`, sorted by
/// account.
pub fn extra_usage_states(range: TimeRange) -> CompiledQuery<ExtraUsageState> {
    let state = "tuple(claude_code_extra_usage_is_enabled, \
            claude_code_extra_usage_disabled_reason, \
            claude_code_extra_usage_is_spend_limit_reached, \
            claude_code_extra_usage_is_user_disabled, \
            claude_code_extra_usage_monthly_limit_cents, claude_code_extra_usage_currency)";
    // Polls that read one snapshot are one reading; an account the reading doesn't name keys as
    // `''`, so it still groups and orders.
    let readings = format!(
        "SELECT ifNull(account, '') AS account_key, fetched_at, any({state}) AS state \
         FROM core_quota_sample WHERE {TENANT_SQL} \
         AND harness = '{harness}' AND window = '{EXTRA_USAGE_WINDOW}' \
         AND ts >= {RANGE_START_SQL} AND ts < {RANGE_END_SQL} \
         GROUP BY account_key, fetched_at",
        harness = HarnessKind::ClaudeCode.as_str(),
    );
    // A reading starts a run when its state differs from the one before it; the range's first
    // reading has none before it. `toString` compares two states with nulls as equal.
    let reading_order = "PARTITION BY account_key ORDER BY fetched_at \
        ROWS BETWEEN 1 PRECEDING AND CURRENT ROW";
    let marked = format!(
        "SELECT *, row_number() OVER ({reading_order}) > 1 \
            AND toString(state) != toString(lagInFrame(state) OVER ({reading_order})) \
            AS starts_run \
         FROM readings"
    );
    CompiledQuery::over(
        range,
        format!(
            "WITH readings AS ({readings}), marked AS ({marked}) \
             SELECT nullIf(account_key, '') AS account, latest.1 AS is_enabled, \
                latest.2 AS disabled_reason, latest.3 AS is_spend_limit_reached, \
                latest.4 AS is_user_disabled, latest.5 AS monthly_limit_cents, \
                latest.6 AS currency, run_start AS since, latest_fetched_at AS fetched_at \
             FROM (SELECT account_key, argMax(state, fetched_at) AS latest, \
                    if(countIf(starts_run) = 0, NULL, maxIf(fetched_at, starts_run)) AS run_start, \
                    max(fetched_at) AS latest_fetched_at \
                FROM marked GROUP BY account_key) \
             ORDER BY account_key"
        ),
        Vec::new(),
    )
}
