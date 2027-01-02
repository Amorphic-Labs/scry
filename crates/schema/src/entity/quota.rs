//! `core_quota_sample`: one reading of a login's quota window.

use std::ops::RangeInclusive;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::RowHeader;
use crate::class::Column;
use crate::name::{check_key_part, check_non_empty};
use crate::{HarnessKind, SessionId};

string_newtype! {
    /// A quota window, named by what it covers.
    ///
    /// Claude Code names its windows (`five_hour`, `seven_day_opus`, a name the server adds
    /// later). A Codex window takes the name Codex's own label gives its length, any other
    /// length names its own window (`minutes_4320`), and a window with no length takes its
    /// slot's name (`primary`, `secondary`).
    pub struct QuotaWindow, checked by check_key_part;
}

impl QuotaWindow {
    /// Each window Codex names by its length, from its own TUI labels (codex-rs
    /// `limit_label_for_window`), with that nominal length in minutes.
    ///
    /// The Usage page labels windows by these names and lengths, so its `NAMED_MINUTES`
    /// (web/apps/app/src/routes/usage/-components/quota-data.ts) changes with this table, and so
    /// does the billing rule's `CLAUDE_CODE_WINDOW_MINUTES` (`crates/query/src/call_sql.rs`), which
    /// places Claude Code's `five_hour` and `seven_day` periods by these lengths.
    const NOMINAL_MINUTES: [(&'static str, u64); 5] = [
        ("five_hour", 300),
        ("one_day", 1_440),
        ("seven_day", 10_080),
        ("thirty_day", 43_200),
        ("one_year", 525_600),
    ];

    /// The prefix of a window named by its exact length in minutes (`minutes_4320`).
    const MINUTES_PREFIX: &'static str = "minutes_";

    /// The lengths in minutes that take the name of the nominal length `nominal_minutes`, both
    /// ends included: those within 5% of it.
    const fn minutes_named_for(nominal_minutes: u64) -> RangeInclusive<u64> {
        (nominal_minutes * 19).div_ceil(20)..=nominal_minutes * 21 / 20
    }

    /// The window `minutes` long: the name of a nominal length within 5% of it, else its exact
    /// length (`minutes_4320`).
    pub fn from_minutes(minutes: u64) -> Self {
        let name = Self::NOMINAL_MINUTES
            .iter()
            .find(|&&(_, nominal_minutes)| {
                Self::minutes_named_for(nominal_minutes).contains(&minutes)
            })
            .map_or_else(
                || format!("{}{minutes}", Self::MINUTES_PREFIX),
                |&(name, _)| name.to_owned(),
            );
        name.parse().expect("a length's name is a valid window")
    }
}

string_newtype! {
    /// A Codex login's plan (`plus`, `pro`, `team`), as Codex spells it.
    pub struct CodexPlanType, checked by check_non_empty;
}

string_enum! {
    /// Where a quota sample came from.
    pub enum QuotaSource {
        /// Claude Code's `cachedUsageUtilization` in `~/.claude.json`.
        CachedUsage => "cached_usage",
        /// The figures Claude Code hands its status line command.
        StatusLine => "status_line",
        /// Claude Code's usage request.
        UsageRequest => "usage_request",
        /// A Claude Code SDK stream's `rate_limit_event`.
        RateLimitEvent => "rate_limit_event",
        /// A Codex rollout's `token_count.rate_limits`.
        Rollout => "rollout",
        /// Codex app-server's `account/rateLimits/read`.
        AppServer => "app_server",
    }
}

/// A `core_quota_sample` row, keyed on (account, window, fetch time), so two polls that read
/// one cached snapshot write one row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaSampleRow {
    /// The row header; `ts` is the fetch time.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The harness whose login the quota belongs to.
    pub harness: HarnessKind,
    /// The session the record came from, for a sample read from a session's own records.
    pub session_id: Option<SessionId>,
    /// The login's account, as the harness names it.
    pub account: Option<Box<str>>,
    /// The window.
    pub window: QuotaWindow,
    /// The window's length in minutes, as the harness states it: Codex's `window_minutes`
    /// or `windowDurationMins`. Claude Code states none.
    pub window_minutes: Option<u64>,
    /// The share of the window used, in basis points (10,000 is the whole window).
    pub used_basis_points: Option<u32>,
    /// When the window resets.
    pub resets_at: Option<DateTime<Utc>>,
    /// When the provider computed the sample, which brackets calls (never the poll time).
    pub fetched_at: DateTime<Utc>,
    /// Where it came from.
    pub source: QuotaSource,
    /// Claude Code's extra-usage counter `used_credits`, in cents.
    pub claude_code_extra_usage_used_cents: Option<u64>,
    /// Whether Claude Code's extra usage is switched on (`is_enabled`).
    pub claude_code_extra_usage_is_enabled: Option<bool>,
    /// Why Claude Code's extra usage is off (`disabled_reason`), as the server spells it, such
    /// as `org_level_disabled_until`.
    pub claude_code_extra_usage_disabled_reason: Option<Box<str>>,
    /// Whether the extra-usage spend limit is reached (`spend_limit_reached`).
    pub claude_code_extra_usage_is_spend_limit_reached: Option<bool>,
    /// Whether the person switched extra usage off themselves (`user_disabled`).
    pub claude_code_extra_usage_is_user_disabled: Option<bool>,
    /// The extra-usage monthly limit `monthly_limit`, in cents.
    pub claude_code_extra_usage_monthly_limit_cents: Option<u64>,
    /// The extra-usage currency (`currency`), such as `USD`.
    pub claude_code_extra_usage_currency: Option<Box<str>>,
    /// Codex's `ordinaryUsageAllowed`.
    pub codex_is_ordinary_usage_allowed: Option<bool>,
    /// Whether Codex reports credits available.
    pub codex_has_credits: Option<bool>,
    /// Codex's plan, from the same `rate_limits` snapshot.
    pub codex_plan_type: Option<CodexPlanType>,
}

pub(super) const COLUMNS: &[Column] = &[
    Column::meta("harness"),
    Column::meta("session_id"),
    Column::identity("account"),
    Column::meta("window"),
    Column::meta("window_minutes"),
    Column::meta("used_basis_points"),
    Column::meta("resets_at"),
    Column::meta("fetched_at"),
    Column::meta("source"),
    Column::meta("claude_code_extra_usage_used_cents"),
    Column::meta("claude_code_extra_usage_is_enabled"),
    Column::meta("claude_code_extra_usage_disabled_reason"),
    Column::meta("claude_code_extra_usage_is_spend_limit_reached"),
    Column::meta("claude_code_extra_usage_is_user_disabled"),
    Column::meta("claude_code_extra_usage_monthly_limit_cents"),
    Column::meta("claude_code_extra_usage_currency"),
    Column::meta("codex_is_ordinary_usage_allowed"),
    Column::meta("codex_has_credits"),
    Column::meta("codex_plan_type"),
];

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::CoreTable;
    use crate::entity::fixtures::{assert_round_trip, header, time};

    pub(crate) fn quota_sample_row() -> QuotaSampleRow {
        QuotaSampleRow {
            header: header(CoreTable::QuotaSample, "q-1"),
            harness: HarnessKind::ClaudeCode,
            session_id: None,
            account: Some("account-1".into()),
            window: "five_hour".parse().expect("valid window"),
            window_minutes: None,
            used_basis_points: Some(4_250),
            resets_at: Some(time(30)),
            fetched_at: time(5),
            source: QuotaSource::CachedUsage,
            claude_code_extra_usage_used_cents: Some(1_200),
            claude_code_extra_usage_is_enabled: Some(false),
            claude_code_extra_usage_disabled_reason: Some("org_level_disabled_until".into()),
            claude_code_extra_usage_is_spend_limit_reached: Some(true),
            claude_code_extra_usage_is_user_disabled: Some(false),
            claude_code_extra_usage_monthly_limit_cents: Some(5_000),
            claude_code_extra_usage_currency: Some("USD".into()),
            codex_is_ordinary_usage_allowed: None,
            codex_has_credits: None,
            codex_plan_type: None,
        }
    }

    #[test]
    fn quota_sample_round_trip() {
        assert_round_trip(CoreTable::QuotaSample, &quota_sample_row());
    }

    #[test]
    fn a_nominal_lengths_name_covers_exactly_the_lengths_within_5_percent_of_it() {
        for (name, nominal_minutes) in QuotaWindow::NOMINAL_MINUTES {
            let named = QuotaWindow::minutes_named_for(nominal_minutes);
            let (shortest, longest) = (*named.start(), *named.end());
            // 5% under and over the nominal length, as 19 and 21 twentieths of it.
            assert!(
                (shortest * 20 >= nominal_minutes * 19)
                    && ((shortest - 1) * 20 < nominal_minutes * 19),
                "{name}"
            );
            assert!(
                (longest * 20 <= nominal_minutes * 21)
                    && ((longest + 1) * 20 > nominal_minutes * 21),
                "{name}"
            );
            for minutes in [shortest, nominal_minutes, longest] {
                assert_eq!(
                    QuotaWindow::from_minutes(minutes).as_str(),
                    name,
                    "{minutes}"
                );
            }
            for minutes in [shortest - 1, longest + 1] {
                assert_eq!(
                    QuotaWindow::from_minutes(minutes).as_str(),
                    format!("minutes_{minutes}"),
                    "{name}"
                );
            }
        }
    }
}
