//! The usage cache (`cachedUsageUtilization`) to one `core_quota_sample` row per window.

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use scry_pipeline::{
    MapOutcome, MappedRows, Normalizer, RawInput, RawSignal, RowContext, RuleName, SkipRule,
    SkippedRecord,
};
use scry_schema::{
    CoreRow, CoreTable, EventId, NativeId, NormalizerId, QuotaSampleRow, QuotaSource, QuotaWindow,
};
use serde::Deserialize;
use serde_json::{Map, Value};

use super::owner;
use crate::normalize::Identity;
use crate::normalize::inventory::{CONVERSATION_QUOTA, QUOTA_KINDS};
use crate::status_line;

/// Maps each cache snapshot the quota source emits; one that doesn't parse is malformed.
pub(crate) struct QuotaNormalizer(Identity);

impl QuotaNormalizer {
    pub(crate) fn new() -> Self {
        Self(Identity::new(
            CONVERSATION_QUOTA,
            [Arc::clone(&QUOTA_KINDS)],
        ))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    fetched_at_ms: i64,
    #[serde(default)]
    account_uuid: Option<String>,
    #[serde(default)]
    utilization: Map<String, Value>,
}

impl Normalizer for QuotaNormalizer {
    fn id(&self) -> &NormalizerId {
        &self.0.id
    }

    fn version(&self) -> u32 {
        4
    }

    fn inputs(&self) -> &[RawInput] {
        &self.0.inputs
    }

    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        let RawSignal::Log(log) = &record.raw().signal else {
            return MapOutcome::Malformed;
        };
        let Ok(snapshot) = serde_json::from_str::<Snapshot>(&log.body) else {
            return MapOutcome::Malformed;
        };
        let Some(fetched_at) = DateTime::from_timestamp_millis(snapshot.fetched_at_ms) else {
            return MapOutcome::Malformed;
        };
        let account: Option<NativeId> = snapshot
            .account_uuid
            .as_deref()
            .and_then(|a| a.parse().ok());
        let fetched_ms: NativeId = snapshot
            .fetched_at_ms
            .to_string()
            .parse()
            .expect("a number is a native id");

        // A window is an object with a `utilization` number; the rest are other figures.
        let mut rows = Vec::new();
        for (name, window) in &snapshot.utilization {
            let Some(window) = window.as_object() else {
                continue;
            };
            let used = window.get("utilization").and_then(Value::as_f64);
            // Only the extra-usage entry carries the extra-usage fields.
            let extra_usage = (name == EXTRA_USAGE).then_some(window);
            if used.is_none() && extra_usage.is_none() {
                continue;
            }
            let extra_usage_field = |key: &str| extra_usage.and_then(|window| window.get(key));
            // The server names its windows and adds new ones, so each keeps its own name.
            let Ok(quota_window) = name.parse::<QuotaWindow>() else {
                continue;
            };
            let window_id: NativeId = quota_window
                .as_str()
                .parse()
                .expect("a window name is a native id");
            let parts: Vec<&NativeId> = account.iter().chain([&window_id, &fetched_ms]).collect();
            let event_id = EventId::derive_in(CoreTable::QuotaSample, owner(), &parts);
            rows.push(CoreRow::QuotaSample(Box::new(QuotaSampleRow {
                header: record.header(event_id, fetched_at, BTreeMap::new()),
                harness: super::KIND.clone(),
                session_id: None,
                account: account.as_ref().map(|account| account.as_str().into()),
                window: quota_window,
                window_minutes: None,
                used_basis_points: used.and_then(basis_points),
                resets_at: window
                    .get("resets_at")
                    .and_then(Value::as_str)
                    .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                    .map(|at| at.with_timezone(&Utc)),
                fetched_at,
                source: QuotaSource::CachedUsage,
                claude_code_extra_usage_used_cents: extra_usage
                    .and_then(|window| extra_usage_cents(window, "used_credits")),
                claude_code_extra_usage_is_enabled: extra_usage_field("is_enabled")
                    .and_then(Value::as_bool),
                claude_code_extra_usage_disabled_reason: extra_usage_field("disabled_reason")
                    .and_then(Value::as_str)
                    .map(Into::into),
                claude_code_extra_usage_is_spend_limit_reached: extra_usage_field(
                    "spend_limit_reached",
                )
                .and_then(Value::as_bool),
                claude_code_extra_usage_is_user_disabled: extra_usage_field("user_disabled")
                    .and_then(Value::as_bool),
                claude_code_extra_usage_monthly_limit_cents: extra_usage
                    .and_then(|window| extra_usage_cents(window, "monthly_limit")),
                claude_code_extra_usage_currency: extra_usage_field("currency")
                    .and_then(Value::as_str)
                    .map(Into::into),
                codex_is_ordinary_usage_allowed: None,
                codex_plan_type: None,
                codex_has_credits: None,
            })));
        }
        MappedRows::new(rows).map_or(MapOutcome::Skipped(NO_QUOTA_WINDOW), MapOutcome::Mapped)
    }
}

/// The rows of status line run `run`'s record `line`, one per window. Its figures carry no time, so
/// `received_at` is the fetch time: the answer they came with is no newer.
pub(super) fn status_line_samples(
    record: RowContext<'_>,
    line: &status_line::Record<'_>,
    run: &NativeId,
    received_at: DateTime<Utc>,
) -> Vec<CoreRow> {
    let sample = |window: status_line::Window| {
        let name: NativeId = window
            .name
            .as_str()
            .parse()
            .expect("a window name is a native id");
        let event_id = EventId::derive_in(CoreTable::QuotaSample, owner(), &[&name, run]);
        CoreRow::QuotaSample(Box::new(QuotaSampleRow {
            header: record.header(event_id, received_at, BTreeMap::new()),
            harness: super::KIND.clone(),
            session_id: Some(super::session_id(&line.session_id)),
            account: line.account_uuid.as_ref().map(|id| id.as_str().into()),
            window: window.name,
            window_minutes: None,
            used_basis_points: Some(window.used_percent * 100),
            resets_at: Some(window.resets_at),
            fetched_at: received_at,
            source: QuotaSource::StatusLine,
            claude_code_extra_usage_used_cents: None,
            claude_code_extra_usage_is_enabled: None,
            claude_code_extra_usage_disabled_reason: None,
            claude_code_extra_usage_is_spend_limit_reached: None,
            claude_code_extra_usage_is_user_disabled: None,
            claude_code_extra_usage_monthly_limit_cents: None,
            claude_code_extra_usage_currency: None,
            codex_is_ordinary_usage_allowed: None,
            codex_plan_type: None,
            codex_has_credits: None,
        }))
    };
    line.windows().into_iter().map(sample).collect()
}

/// A usage cache that holds no window, as for a login without a subscription.
pub(super) const NO_QUOTA_WINDOW: SkipRule = SkipRule {
    name: RuleName::new("no_quota_window"),
    source: "Claude Code 2.1.312's usage cache holds a window object in `utilization` per limit \
             the account has",
    record: SkippedRecord::NothingToWrite,
};

/// The entry holding the extra-usage counter, paid past the plan's windows.
const EXTRA_USAGE: &str = "extra_usage";

/// A percentage (`42`, `42.5`) in basis points; `None` when negative or not finite.
fn basis_points(percent: f64) -> Option<u32> {
    let points = (percent * 100.0).round();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "checked to be a whole number in u32's range"
    )]
    (0.0..=f64::from(u32::MAX))
        .contains(&points)
        .then_some(points as u32)
}

/// The extra-usage amount `key` (`used_credits`, `monthly_limit`) in cents, when its currency has
/// two decimal places.
fn extra_usage_cents(window: &Map<String, Value>, key: &str) -> Option<u64> {
    let decimal_places = window.get("decimal_places").and_then(Value::as_u64);
    window
        .get(key)
        .and_then(Value::as_u64)
        .filter(|_| decimal_places == Some(2))
}
