//! The quota feature: quota use, runway and resets per (harness, account, window), and where to run
//! the next task. Its metric definitions, logic and SQL live here; the server's `features.rs`
//! collects them and serves its endpoints.

mod extra_usage;
mod readings;
mod route;

use scry_query::{Aggregate, BillingKind, Dimension, MetricDef, MetricUnit, MetricValue};
use scry_schema::DataClass;

pub use extra_usage::{ExtraUsageState, extra_usage_states};
use readings::{EXTRA_USAGE_WINDOW, readings_sql};
pub use route::{
    LatestReading, RouteOption, Tightness, WindowOutlook, latest_readings, route_options,
};

/// The feature's metric definitions.
pub fn metrics() -> impl Iterator<Item = MetricDef> {
    [
        window_metric(
            "quota.used_percent",
            "The share of a quota window used, at its latest reading in the bucket.",
            "used_percent",
            "The used share at the latest reading.",
            MetricUnit::Percent,
            "used_percent",
        ),
        window_metric(
            "quota.runway_hours",
            "Hours from a quota window's latest reading in the bucket until it reaches 100% at the \
             rate over its readings of the same period in the 5 hours before; 0 once used up, \
             null when that rate isn't positive.",
            "runway_hours",
            "The runway at the latest reading.",
            MetricUnit::Hours,
            "runway_hours",
        ),
        window_metric(
            "quota.resets_at",
            "When a quota window resets, at its latest reading in the bucket; null while the \
             window isn't open.",
            "resets_at",
            "The reset at the latest reading.",
            MetricUnit::UnixSeconds,
            "resets_at_seconds",
        ),
        window_metric(
            "quota.runway_margin_seconds",
            "Seconds from a quota window's reset until it runs out at the current rate, at its \
             latest reading in the bucket: its runway less the time to its reset, negative when \
             it runs out first; null without a runway or a reset.",
            "margin_seconds",
            "The margin at the latest reading.",
            MetricUnit::Seconds,
            "runway_margin_seconds",
        ),
        extra_usage_spent(),
    ]
    .into_iter()
}

/// The dimensions a login's reading carries, before its window.
fn login_dimensions() -> [Dimension; 4] {
    [
        Dimension::optional(
            "harness",
            "The harness whose login the quota belongs to, such as `claude-code`.",
            DataClass::Meta,
        ),
        Dimension {
            is_required: true,
            ..Dimension::optional(
                "account",
                "The login's account: the sample's own, else, for a Codex rollout sample, its \
                 session's OTel call's around it; null when unknown. Quota never sums across \
                 accounts.",
                DataClass::Identity,
            )
        },
        Dimension::optional(
            "email",
            "The account's email, from its latest OTel call in the range; null when none names \
             one.",
            DataClass::Identity,
        ),
        Dimension::optional(
            "person_id",
            "Whose quota it is, as the person's id, which `GET /api/v0/people` names: unless the \
             account is shared, its account's person, else its email's, else its host's; null \
             when no identity names one.",
            DataClass::Meta,
        ),
    ]
}

/// The window dimension, which a reading is never summed across.
fn window_dimension() -> Dimension {
    Dimension {
        is_required: true,
        ..Dimension::optional(
            "window",
            "The quota window, named by what it covers (`five_hour`, `seven_day`, a name the \
             server adds, or Codex's length in minutes, `minutes_4320`).",
            DataClass::Meta,
        )
    }
}

/// The value `column` at the bucket's latest reading, null where that reading has none: a
/// reading never adds across buckets, accounts or windows.
fn latest_value(name: &str, description: &str, unit: MetricUnit, column: &str) -> MetricValue {
    // A tuple keeps a null at the latest reading rather than an older value.
    let sql = format!("argMax(tuple(toNullable(toFloat64({column}))), ts).1");
    MetricValue::new(name, description, unit, &sql, Aggregate::Statistic)
}

/// The metric `id`, kept per (harness, account, window) with a used share: its one value
/// `value_name`, described by `value_description` and in `unit`, is the readings' `column` at the
/// bucket's latest reading.
fn window_metric(
    id: &str,
    description: &str,
    value_name: &str,
    value_description: &str,
    unit: MetricUnit,
    column: &str,
) -> MetricDef {
    MetricDef {
        dimensions: login_dimensions()
            .into_iter()
            .chain([window_dimension()])
            .collect(),
        ..MetricDef::new_meta(
            id,
            description,
            Vec::new(),
            format!(
                "SELECT tenant_id, ts, sample, harness, account, email, person_id, window, \
                    {column} FROM {} WHERE window != '{EXTRA_USAGE_WINDOW}'",
                readings_sql()
            ),
            vec![latest_value(value_name, value_description, unit, column)],
        )
    }
}

/// `quota.extra_usage_spent`: Claude Code's extra-usage counter, the money spent past the plan's
/// windows in the current billing period, as the provider reports it.
fn extra_usage_spent() -> MetricDef {
    let overflow = BillingKind::Overflow.as_str();
    MetricDef {
        dimensions: login_dimensions()
            .into_iter()
            .chain([Dimension {
                is_required: true,
                ..Dimension::optional(
                    "billing_kind",
                    &format!(
                        "How the money bills: always `{overflow}`, money past a plan's limit."
                    ),
                    DataClass::Meta,
                )
            }])
            .collect(),
        ..MetricDef::new_meta(
            "quota.extra_usage_spent",
            "The money Claude Code's extra-usage counter shows spent past the plan's windows in \
             the current billing period, at its latest reading in the bucket, in nano-dollars.",
            Vec::new(),
            format!(
                "SELECT tenant_id, ts, sample, harness, account, email, person_id, \
                    CAST('{overflow}' AS Nullable(String)) AS billing_kind, \
                    extra_usage_cents * 10000000 AS spent_nano_usd \
                 FROM {} WHERE window = '{EXTRA_USAGE_WINDOW}' AND extra_usage_cents IS NOT NULL",
                readings_sql()
            ),
            vec![latest_value(
                "spent",
                "The counter at the latest reading.",
                MetricUnit::NanoUsd,
                "spent_nano_usd",
            )],
        )
    }
}

#[cfg(test)]
mod tests {
    use scry_query::test_util::snapshot_queries;

    use super::*;

    #[test]
    fn every_metric_keeps_the_rules_of_a_definition() {
        for def in metrics() {
            assert_eq!(def.check(), Ok(()), "{}", def.id);
        }
    }

    #[test]
    fn every_metric_compiles_to_parameterized_sql() {
        for def in metrics() {
            for (name, query) in snapshot_queries(&def) {
                let snapshot = format!("{}_{name}", def.id);
                insta::assert_debug_snapshot!(snapshot, def.compile(&query));
            }
        }
    }
}
