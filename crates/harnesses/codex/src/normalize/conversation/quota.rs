//! The quota poll's `account/rateLimits/read` answers to quota samples.

use scry_pipeline::{
    MapOutcome, MappedRows, Normalizer, RawInput, RawSignal, RowContext, RuleName, SkipRule,
    SkippedRecord,
};
use scry_schema::{NativeId, NormalizerId, QuotaSource};
use serde::Deserialize;
use std::sync::Arc;

use super::{QuotaReading, QuotaSnapshot};
use crate::QUOTA_ACCOUNT;
use crate::normalize::{Identity, inventory};

/// Maps each answer to one sample per window it reports; an answer with no window is skipped,
/// and one that doesn't parse is malformed.
pub(super) struct QuotaNormalizer(Identity);

impl QuotaNormalizer {
    pub(super) fn new() -> Self {
        Self(Identity::new(
            inventory::CONVERSATION_QUOTA,
            [Arc::clone(&inventory::QUOTA_KINDS)],
        ))
    }
}

/// The JSON-RPC answer the poll emits unchanged.
#[derive(Deserialize)]
struct Answer {
    result: RateLimitsRead,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RateLimitsRead {
    ordinary_usage_allowed: Option<bool>,
    rate_limits: Snapshot,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    limit_id: Option<NativeId>,
    primary: Option<Window>,
    secondary: Option<Window>,
    credits: Option<Credits>,
    plan_type: Option<Box<str>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Window {
    /// Rounded to a whole percent by the app-server.
    used_percent: u32,
    #[serde(rename = "windowDurationMins")]
    minutes: Option<u64>,
    /// Seconds since the epoch.
    resets_at: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Credits {
    has_credits: bool,
}

impl Normalizer for QuotaNormalizer {
    fn id(&self) -> &NormalizerId {
        &self.0.id
    }

    fn version(&self) -> u32 {
        3
    }

    fn inputs(&self) -> &[RawInput] {
        &self.0.inputs
    }

    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        let RawSignal::Log(log) = &record.raw().signal else {
            return MapOutcome::Malformed;
        };
        let Ok(Answer { result }) = serde_json::from_str::<Answer>(&log.body) else {
            return MapOutcome::Malformed;
        };
        let RateLimitsRead {
            ordinary_usage_allowed,
            rate_limits,
        } = result;
        // The app-server reads the limits live, so the poll's time is the snapshot's.
        let reading = |window: Window| QuotaReading {
            minutes: window.minutes,
            used_basis_points: window.used_percent.checked_mul(100),
            resets_at_seconds: window.resets_at,
        };
        let rows = QuotaSnapshot {
            source: QuotaSource::AppServer,
            fetched_at: log.timestamp,
            thread: None,
            // The poll adds the account, since the app-server's answer names none.
            account: log
                .attributes
                .get(QUOTA_ACCOUNT.as_str())
                .map(|account| account.as_str().into()),
            limit_id: rate_limits.limit_id,
            primary: rate_limits.primary.map(reading),
            secondary: rate_limits.secondary.map(reading),
            is_ordinary_usage_allowed: ordinary_usage_allowed,
            has_credits: rate_limits.credits.map(|credits| credits.has_credits),
            plan_type: rate_limits.plan_type,
        }
        .samples(record);
        MappedRows::new(rows).map_or(MapOutcome::Skipped(NO_QUOTA_WINDOW), MapOutcome::Mapped)
    }
}

/// An answer that reports no window, which no sample holds.
const NO_QUOTA_WINDOW: SkipRule = SkipRule {
    name: RuleName::new("no_quota_window"),
    source: "app-server-protocol/src/protocol/v2/account.rs:337-351",
    record: SkippedRecord::NothingToWrite,
};
