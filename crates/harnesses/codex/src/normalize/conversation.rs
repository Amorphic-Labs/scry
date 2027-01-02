//! The conversation normalizers: rollout lines to sessions, turns and their ends, messages,
//! calls, compactions and quota samples; OTel to calls' tier facets, sampling-try spans, turn
//! costs, session billing and prompts' user messages; hooks to failed tries and session ends;
//! and the quota poll's answers to quota samples.

mod hook;
mod otel;
mod quota;
pub(crate) mod rollout;
pub(crate) use rollout::live::follow;
#[cfg(test)]
pub(crate) mod tests;

pub(crate) use hook::{FACET_HOOK, READ_HOOKS};
pub(crate) use otel::{REDACTED_PROMPT, ReadEvent, ReadSpan};
pub(crate) use rollout::ReadKind;

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use scry_pipeline::{Normalizer, RawRecord, RowContext, token_count};
use scry_schema::{
    AttributeKey, CoreRow, CoreTable, EventId, HarnessKind, LlmCallRow, NativeId, Owner,
    QuotaSampleRow, QuotaSource, QuotaWindow, SessionId, Speed, StepHeader, StepStatus,
    TokenBuckets, TokenCheck, TurnId,
};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer};

use crate::capture::is_past_a_call;

pub(crate) fn normalizers() -> Vec<Box<dyn Normalizer>> {
    vec![
        Box::new(rollout::RolloutNormalizer::new()),
        Box::new(otel::OtelNormalizer::new()),
        Box::new(hook::HookNormalizer::new()),
        Box::new(quota::QuotaNormalizer::new()),
    ]
}

static KIND: HarnessKind = HarnessKind::Codex;

/// Who names every id these normalizers derive.
pub(crate) const fn owner() -> Owner<'static> {
    Owner::Harness(&KIND)
}

pub(crate) fn session_id(thread: &NativeId) -> SessionId {
    SessionId::derive(owner(), &[thread])
}

fn turn_id(turn: &NativeId) -> TurnId {
    TurnId::derive(owner(), &[turn])
}

/// The `event_id` of the call that `response_id` names, which its compaction and its links
/// name too. A response id is globally unique, so a fork's copy keys the same call.
pub(crate) fn call_id(response_id: &NativeId) -> EventId<LlmCallRow> {
    EventId::derive(owner(), &[response_id])
}

/// The step header of a step that starts at `start_time` and ends in a later record.
const fn open_step(
    session_id: SessionId,
    turn_id: Option<TurnId>,
    start_time: DateTime<Utc>,
) -> StepHeader {
    StepHeader {
        session_id,
        root_session_id: None,
        turn_id,
        parent_event_id: None,
        start_time,
        end_time: None,
        status: StepStatus::Unknown,
        trace_id: None,
        span_id: None,
    }
}

/// The value of a per-file context attribute the agent stamped on `raw` (`capture::context`).
pub(crate) fn stamped<'r>(raw: &'r RawRecord, key: &AttributeKey) -> Option<&'r str> {
    raw.resource.get(key.as_str()).map(String::as_str)
}

/// The speed a Codex service tier or turn-cost speed means: `priority` is Fast, `default` and
/// `flex` are standard; a value Codex hasn't been seen to use is unknown.
pub(crate) fn speed_of(tier: &str) -> Option<Speed> {
    match tier {
        "priority" | "fast" => Some(Speed::Fast),
        "ultrafast" => Some(Speed::Ultrafast),
        "default" | "flex" | "standard" => Some(Speed::Standard),
        _ => None,
    }
}

/// One call's tokens as Codex counts them: input includes the cache reads and the cache writes,
/// and output includes reasoning.
#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[expect(clippy::struct_field_names, reason = "the fields are Codex's own keys")]
pub(crate) struct Usage {
    #[serde(deserialize_with = "count")]
    input_tokens: u64,
    #[serde(deserialize_with = "count")]
    cached_input_tokens: u64,
    /// Absent before Codex counted cache writes.
    #[serde(default, deserialize_with = "count")]
    cache_write_input_tokens: u64,
    #[serde(deserialize_with = "count")]
    output_tokens: u64,
    /// The part of `output_tokens` spent reasoning; absent where Codex's record leaves it out.
    #[serde(default, deserialize_with = "token_count")]
    reasoning_output_tokens: Option<u64>,
}

/// A count Codex always writes, read as [`token_count`] reads one.
fn count<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    token_count(deserializer)?.ok_or_else(|| D::Error::custom("a token count is null"))
}

impl Usage {
    /// The counts in the order Codex adds them up, a missing one 0.
    pub(crate) fn counts(self) -> [u64; 5] {
        let Self {
            input_tokens,
            cached_input_tokens,
            cache_write_input_tokens,
            output_tokens,
            reasoning_output_tokens,
        } = self;
        [
            input_tokens,
            cached_input_tokens,
            cache_write_input_tokens,
            output_tokens,
            reasoning_output_tokens.unwrap_or(0),
        ]
    }

    /// The usage that [`Self::counts`] gives `counts` of.
    pub(crate) const fn of(counts: [u64; 5]) -> Self {
        let [
            input_tokens,
            cached_input_tokens,
            cache_write_input_tokens,
            output_tokens,
            reasoning,
        ] = counts;
        Self {
            input_tokens,
            cached_input_tokens,
            cache_write_input_tokens,
            output_tokens,
            reasoning_output_tokens: Some(reasoning),
        }
    }

    /// Whether it names a count that `model` can't have taken or written ([`is_past_a_call`]).
    pub(crate) fn is_implausible(self, model: Option<&str>) -> bool {
        is_past_a_call(self.counts(), model)
    }

    /// scry's exclusive buckets. Cache reads come out of input first, then the cache writes,
    /// capped at what input has left (`AgentsView` #2083). Codex states no cache lifetime, so
    /// writes count as OpenAI's default in-memory five-minute cache, and the one-hour bucket,
    /// which Codex doesn't have, stays null.
    pub(crate) fn buckets(self) -> TokenBuckets {
        let uncached = self.input_tokens.saturating_sub(self.cached_input_tokens);
        let cache_write = self.cache_write_input_tokens.min(uncached);
        TokenBuckets {
            input_uncached: Some(uncached - cache_write),
            cache_read: Some(self.cached_input_tokens),
            cache_write_5m: Some(cache_write),
            cache_write_1h: None,
            output: Some(self.output_tokens),
        }
    }
}

/// A call's five buckets as a facet carries them for a join's token check.
pub(crate) const fn token_check(tokens: TokenBuckets) -> TokenCheck {
    let TokenBuckets {
        input_uncached,
        cache_read,
        cache_write_5m,
        cache_write_1h,
        output,
    } = tokens;
    TokenCheck {
        input_uncached,
        cache_read,
        cache_write_5m,
        cache_write_1h,
        output,
    }
}

/// One rate-limit snapshot, as a rollout's `token_count` or the quota poll's answer reports it.
struct QuotaSnapshot {
    source: QuotaSource,
    /// When Codex read the limits.
    fetched_at: DateTime<Utc>,
    /// The thread whose rollout reported it.
    thread: Option<NativeId>,
    /// The account the poll read it for.
    account: Option<Box<str>>,
    /// Which of the account's limits it is, when Codex names it.
    limit_id: Option<NativeId>,
    primary: Option<QuotaReading>,
    secondary: Option<QuotaReading>,
    is_ordinary_usage_allowed: Option<bool>,
    has_credits: Option<bool>,
    plan_type: Option<Box<str>>,
}

/// One window's reading in a snapshot.
struct QuotaReading {
    /// The window's length in minutes, which names it.
    minutes: Option<u64>,
    used_basis_points: Option<u32>,
    /// Seconds since the epoch.
    resets_at_seconds: Option<i64>,
}

impl QuotaSnapshot {
    /// One sample per window the snapshot reports, keyed on where it came from, the thread or
    /// account it was read for, the window and its slot, its time and its limit, so two
    /// threads', accounts' or limits' samples at one instant stay apart, two windows whose
    /// lengths take one name stay apart, and a rollout's archived copy keys the same.
    fn samples(self, record: RowContext<'_>) -> Vec<CoreRow> {
        let native = |text: &str| text.parse::<NativeId>().ok();
        let source = native(self.source.as_str()).expect("a source is a valid native id");
        let at = native(
            &self
                .fetched_at
                .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
        )
        .expect("a timestamp is a valid native id");
        let account = self.account.as_deref().and_then(native);
        let session = self.thread.as_ref().map(session_id);
        [("primary", self.primary), ("secondary", self.secondary)]
            .into_iter()
            .filter_map(|(slot, reading)| reading.map(|reading| (slot, reading)))
            .map(|(slot, reading)| {
                let window = window_name(reading.minutes, slot);
                let name_id = native(window.as_str()).expect("a window name is a valid native id");
                let slot_id = native(slot).expect("a slot name is a valid native id");
                let key: Vec<&NativeId> = [Some(&source), self.thread.as_ref(), account.as_ref()]
                    .into_iter()
                    .flatten()
                    .chain([&name_id, &slot_id, &at])
                    .chain(self.limit_id.as_ref())
                    .collect();
                let id = EventId::derive_in(CoreTable::QuotaSample, owner(), &key);
                CoreRow::QuotaSample(Box::new(QuotaSampleRow {
                    header: record.header(id, self.fetched_at, BTreeMap::new()),
                    harness: HarnessKind::Codex,
                    session_id: session,
                    account: account.as_ref().map(|account| account.as_str().into()),
                    window,
                    window_minutes: reading.minutes,
                    used_basis_points: reading.used_basis_points,
                    resets_at: reading
                        .resets_at_seconds
                        .and_then(|seconds| DateTime::from_timestamp(seconds, 0)),
                    fetched_at: self.fetched_at,
                    source: self.source,
                    claude_code_extra_usage_used_cents: None,
                    claude_code_extra_usage_is_enabled: None,
                    claude_code_extra_usage_disabled_reason: None,
                    claude_code_extra_usage_is_spend_limit_reached: None,
                    claude_code_extra_usage_is_user_disabled: None,
                    claude_code_extra_usage_monthly_limit_cents: None,
                    claude_code_extra_usage_currency: None,
                    codex_is_ordinary_usage_allowed: self.is_ordinary_usage_allowed,
                    codex_has_credits: self.has_credits,
                    codex_plan_type: self.plan_type.as_deref().and_then(|plan| plan.parse().ok()),
                }))
            })
            .collect()
    }
}

/// The window `minutes` long in `slot`, named as Codex's own label for it (codex-rs
/// `limit_label_for_window`): a length within 5% of a window Codex names takes that window's
/// name, any other length is its own window (`minutes_4320`), and a window Codex sends with no
/// length takes its slot's name, the only case where a slot names a window.
fn window_name(minutes: Option<u64>, slot: &str) -> QuotaWindow {
    match minutes {
        Some(minutes) => QuotaWindow::from_minutes(minutes),
        None => slot.parse().expect("a slot name is a valid window"),
    }
}
