//! Per-file context: what one rollout line can't say about itself but an earlier line of its
//! file did. The agent stamps it on each later line as resource attributes, so a normalizer
//! that sees one line still knows its call's model, its turn and where its history came from.

use std::fmt;
use std::ops::Range;
use std::str::FromStr;
use std::sync::LazyLock;

use chrono::{DateTime, TimeDelta, Utc};
use scry_count::call_tokens_max;
use scry_pipeline::{FileContext, JsonlTail, token_count};
use scry_schema::{AttributeKey, HarnessVersion, NativeId};
use serde::Deserialize;
use serde_json::Value;

use crate::normalize::conversation::rollout::is_readable;

/// The thread's service tier as of the line, from its latest settings.
pub(crate) static THREAD_SERVICE_TIER: LazyLock<AttributeKey> =
    LazyLock::new(|| key("codex.thread_service_tier"));

/// The model the line's turn asked for, from the latest `turn_context`: a call's
/// `token_usage_record` names none.
pub(crate) static MODEL: LazyLock<AttributeKey> = LazyLock::new(|| key("codex.model"));

/// The reasoning effort the line's turn asked for, from the latest `turn_context`: a call's
/// `token_usage_record` names none.
pub(crate) static EFFORT: LazyLock<AttributeKey> = LazyLock::new(|| key("codex.effort"));

/// The turn the line belongs to, from the latest `task_started`: response items and
/// compactions name none.
pub(crate) static TURN_ID: LazyLock<AttributeKey> = LazyLock::new(|| key("codex.turn_id"));

/// A compaction's call, on the first `token_count` after its `compacted` line only: that one
/// carries Codex's estimate of the tokens left, and a later one with every count 0 is not an
/// estimate. [`UNNAMED_CALL`] in a version whose `compacted` line can't name the call.
pub(crate) static COMPACTION_RESPONSE_ID: LazyLock<AttributeKey> =
    LazyLock::new(|| key("codex.compaction_response_id"));

/// A compaction's call from its `compacted` line until the next `token_count` takes it as
/// [`COMPACTION_RESPONSE_ID`].
static PENDING_COMPACTION_RESPONSE_ID: LazyLock<AttributeKey> =
    LazyLock::new(|| key("codex.pending_compaction_response_id"));

/// What stands for the call of a compaction from before [`USAGE_RECORDS`], when `compacted` had
/// no `compaction_response_id`.
pub(crate) const UNNAMED_CALL: &str = "unnamed";

/// The thread's own id, on each line of parent history a fork or subagent copied into its
/// rollout. Codex copies those lines with the parent's ids but new timestamps and ordinals, so
/// they belong to the parent's own rollout. The thread's own first `session_meta` carries it too.
pub(crate) static INHERITED_BY: LazyLock<AttributeKey> =
    LazyLock::new(|| key("codex.inherited_by"));

/// A fork's own id, from its first line on: a usage record that names another thread is a copy,
/// wherever [`INHERITED_BY`] ended.
pub(crate) static FORK_THREAD: LazyLock<AttributeKey> = LazyLock::new(|| key("codex.fork_thread"));

/// A usage record appeared in an older rollout or before the header. From there the
/// records write the calls, and a `token_count` repeats them.
pub(crate) static HAS_USAGE_RECORDS: LazyLock<AttributeKey> =
    LazyLock::new(|| key("codex.has_usage_records"));

/// The first usage record's response when its total came first and counted it already.
pub(crate) static COUNTED_RESPONSE: LazyLock<AttributeKey> =
    LazyLock::new(|| key("codex.counted_response"));

/// The running total of the last `token_count` a thread copied from its parent. A fork starts
/// from that total and writes it again before its own first call
/// (0.130.0: core/src/session/mod.rs:1235-1241).
pub(crate) static INHERITED_TOKENS: LazyLock<AttributeKey> =
    LazyLock::new(|| key("codex.inherited_tokens"));

/// The thread's running total at the last `token_count` of a rollout that holds totals and, so far,
/// none of the `token_usage_record`s its version writes ([`USAGE_RECORDS`]): from the file's start,
/// where it is [`UNANSWERED_TOTAL`], or [`FORKED_TOTAL`] in a fork that copied no line, up to its
/// first record. What a later total adds to it is then counted from the totals. A file whose start an
/// older agent read has none.
static COUNTED_TOTAL: LazyLock<AttributeKey> = LazyLock::new(|| key("codex.counted_total"));

/// [`COUNTED_TOTAL`] as the `token_count` that replaces it found it, on that line only.
pub(crate) static PREVIOUS_TOTAL: LazyLock<AttributeKey> =
    LazyLock::new(|| key("codex.previous_total"));

/// Set on a `token_count` whose total the conversation reader can't read, so it counts no response
/// there, and the record after it must. The call list may still read it.
static UNREADABLE_TOTAL: LazyLock<AttributeKey> = LazyLock::new(|| key("codex.unreadable_total"));

/// What stands for the total a fork that copied no line starts from, its parent's, until its own first
/// one, which can repeat it. Any other fork copied its parent's totals, if there were any.
pub(crate) const FORKED_TOTAL: &str = "forked";

/// What stands for the total a file starts from until the model's first output in it, which makes it a
/// [`Reading`] of zero. A total before that counts no response of this file: a thread that goes on in
/// a second file writes the first one's total again.
pub(crate) const UNANSWERED_TOTAL: &str = "unanswered";

/// A rollback can restore the retained turns' total before the next response.
static ROLLED_BACK: LazyLock<AttributeKey> = LazyLock::new(|| key("codex.rolled_back"));

/// Set while a review runs in a version that copies its reviewer's `token_count`s into the
/// reviewed thread ([`FORWARDED_REVIEWS`]); the reviewer's own rollout holds them too.
pub(crate) static IN_FORWARDED_REVIEW: LazyLock<AttributeKey> =
    LazyLock::new(|| key("codex.in_forwarded_review"));

/// The thread a rollout's first line names, on that line only, when nothing there says whether
/// the thread is a fork.
static FIRST_LINE_THREAD: LazyLock<AttributeKey> = LazyLock::new(|| key("codex.first_line_thread"));

/// When the last copied line was written, in a fork whose copy only a pause ends
/// ([`COPY_PAUSE`]).
static COPIED_AT: LazyLock<AttributeKey> = LazyLock::new(|| key("codex.copied_at"));

/// The first release that writes a `token_usage_record` per model response
/// (0.153.0: core/src/session/mod.rs:4342-4374). An older one writes a response's usage only as a
/// `token_count`.
pub(crate) const USAGE_RECORDS: u32 = 153;

/// The releases that run a review as a thread of its own and copy its `token_count`s into the
/// reviewed thread: a review ran in the thread itself before them, and later ones leave its
/// counts out (0.78.0: `core/src/codex_delegate.rs:193`).
const FORWARDED_REVIEWS: Range<u32> = 53..78;

/// The first release whose rollouts name their turns (0.100.0: core/src/rollout/policy.rs).
const NAMED_TURNS: u32 = 100;

/// The first release whose `session_meta` names the thread it forks
/// (0.88.0: protocol/src/protocol.rs).
const NAMED_FORKS: u32 = 88;

/// The releases that can fork a subagent from its parent's last turns alone without naming the
/// thread it forks: they read the name from the parent's own `session_meta`, which that copy leaves
/// out (0.130.0: core/src/agent/control.rs:394-398, protocol/src/protocol.rs:2390-2404), until
/// 0.135.0 passes it on (core/src/agent/control.rs:493).
const UNNAMED_SUBAGENT_FORKS: Range<u32> = 119..135;

/// How long after the last copied line a line counts as a fork's own, in a release that marks the
/// copy's end with nothing else. Codex writes the copy in one run, and what follows usually waits
/// for a person's prompt. A prompt given with the command, which `codex fork` takes since 0.81.0,
/// can come sooner: it is then lost as one of the parent's, but its `turn_context` still names the
/// model of the calls after it.
const COPY_PAUSE: TimeDelta = TimeDelta::seconds(1);

/// A thread's running total as one `token_count` read it, with when and on which model it was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Reading {
    /// The input, cached input, cache write, output and reasoning tokens.
    pub(crate) counts: [u64; 5],
    /// None at a thread's start, which comes before any turn.
    pub(crate) read: Option<(DateTime<Utc>, String)>,
}

/// What a `token_count`'s total says against the [`Reading`] before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Change {
    /// What was used since.
    Rise([u64; 5]),
    /// The total fell, since it started again from zero, so all it holds was used since.
    Restart,
    /// An earlier line written again: it is older, and holds less.
    Repeat,
    /// The line is damaged: no call can have brought the total there. What it would add.
    Damage([u64; 5]),
}

impl Reading {
    /// A new thread's, before its first turn.
    const START: Self = Self {
        counts: [0; 5],
        read: None,
    };

    /// What a total of `counts` says after this one, in a line that was `written` and whose turn is on
    /// `model`.
    pub(crate) fn change_to(
        &self,
        counts: [u64; 5],
        written: Option<DateTime<Utc>>,
        model: &str,
    ) -> Change {
        let is_older = || {
            let read = self.read.as_ref().map(|(read, _)| *read);
            written
                .zip(read)
                .is_some_and(|(written, read)| written < read)
        };
        match difference(counts, self.counts) {
            // A number that counts nothing reads as the largest one (`token_count`).
            _ if counts.contains(&u64::MAX) => Change::Damage(counts),
            Some(rise) if is_past_a_call(rise, Some(model)) => Change::Damage(rise),
            Some(rise) => Change::Rise(rise),
            None if is_older() => Change::Repeat,
            None => Change::Restart,
        }
    }
}

/// `a` less `b`, count by count; `None` when one of `b`'s is the larger.
pub(crate) fn difference(a: [u64; 5], b: [u64; 5]) -> Option<[u64; 5]> {
    let mut left = a;
    for (count, taken) in left.iter_mut().zip(b) {
        *count = count.checked_sub(taken)?;
    }
    Some(left)
}

/// Whether one of `counts` is past what a call to `model` can have taken or written
/// ([`call_tokens_max`]).
pub(crate) fn is_past_a_call(counts: [u64; 5], model: Option<&str>) -> bool {
    let max = call_tokens_max(model);
    counts.into_iter().any(|count| count > max)
}

impl fmt::Display for Reading {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [input, cached, cache_write, output, reasoning] = self.counts;
        write!(f, "{input}/{cached}/{cache_write}/{output}/{reasoning}")?;
        match &self.read {
            Some((at, model)) => write!(f, " {} {model}", at.to_rfc3339()),
            None => Ok(()),
        }
    }
}

/// Text that isn't a [`Reading`]'s.
#[derive(Debug, thiserror::Error)]
#[error("not a reading of a running total")]
pub(crate) struct ParseReadingError;

impl FromStr for Reading {
    type Err = ParseReadingError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (counts, read) = match text.split_once(' ') {
            Some((counts, read)) => {
                let (at, model) = read.split_once(' ').ok_or(ParseReadingError)?;
                let at = at.parse().map_err(|_| ParseReadingError)?;
                (counts, Some((at, model.to_owned())))
            }
            None => (text, None),
        };
        let counts: Vec<u64> = counts
            .split('/')
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map_err(|_| ParseReadingError)?;
        Ok(Self {
            counts: counts.try_into().map_err(|_| ParseReadingError)?,
            read,
        })
    }
}

/// The `N` of Codex release `0.N.P`; none for a build that names no release (`0.0.0`).
pub(crate) fn release_of(version: Option<&HarnessVersion>) -> Option<u32> {
    let mut parts = version?.as_str().split('.');
    let is_zero = parts.next() == Some("0");
    let release = parts.next()?.parse().ok()?;
    (is_zero && release > 0).then_some(release)
}

fn key(name: &str) -> AttributeKey {
    name.parse().expect("a valid attribute key")
}

/// The rollout lines that change a file's context; every other line is `Other`.
#[derive(Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
enum ContextLine {
    SessionMeta(SessionMeta),
    TurnContext {
        // An unrecognised turn id must not hide the conversation's model or effort.
        turn_id: Option<Value>,
        model: Option<String>,
        effort: Option<String>,
    },
    Compacted {
        compaction_response_id: Option<String>,
    },
    TokenUsageRecord(UsageRecord),
    ResponseItem(ResponseItem),
    EventMsg(ContextEvent),
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct UsageRecord {
    thread_id: Option<NativeId>,
    turn_id: Option<NativeId>,
    response_id: Option<NativeId>,
    model: Option<String>,
    usage: Option<TotalTokens>,
    thread_token_usage: Option<TotalTokens>,
}

impl UsageRecord {
    fn apply(&self, before: Option<&Reading>, ctx: &mut FileContext) {
        ctx.remove(&ROLLED_BACK);
        if counts_calls(ctx) || ctx.harness_version().is_none() {
            ctx.set(HAS_USAGE_RECORDS.clone(), "true".to_owned());
        } else {
            if let Some(response) = self.covered_by(before, ctx) {
                ctx.set(COUNTED_RESPONSE.clone(), response.to_string());
            }
            ctx.remove(&COUNTED_TOTAL);
        }
    }

    /// Only the first pair can cross the switch. A repeated baseline on resume has no increase.
    fn covered_by(&self, before: Option<&Reading>, ctx: &FileContext) -> Option<&NativeId> {
        self.thread_id.as_ref()?;
        let turn = self.turn_id.as_ref()?;
        let after = ctx.get(&COUNTED_TOTAL)?.parse::<Reading>().ok()?;
        let rise = difference(after.counts, before?.counts)?;
        let usage = self.usage.as_ref()?.counts()?;
        difference(rise, usage)?;
        (self.thread_token_usage.as_ref()?.counts()? == after.counts
            && ctx.get(&TURN_ID).is_none_or(|id| id == turn.as_str())
            && !is_past_a_call(usage, self.model.as_deref().or_else(|| ctx.get(&MODEL))))
        .then_some(self.response_id.as_ref()?)
    }
}

/// The reading before the latest line's total, when the conversation reader can read that line.
fn before_readable_total(ctx: &FileContext) -> Option<Reading> {
    if ctx.get(&UNREADABLE_TOTAL).is_some() {
        return None;
    }
    ctx.get(&PREVIOUS_TOTAL)?.parse().ok()
}

/// A record already in the file can name the response on the preceding total. The total
/// still keys the row, so an earlier read that ended there counts the same call.
pub(crate) fn prefer_record(ctx: &mut FileContext, next: &[u8]) {
    if let Ok(ContextLine::TokenUsageRecord(record)) = serde_json::from_slice(next)
        && let Some(before) = before_readable_total(ctx)
        && let Some(response) = record.covered_by(Some(&before), ctx)
        && serde_json::from_slice::<Written>(next).is_ok()
    {
        ctx.set(COUNTED_RESPONSE.clone(), response.to_string());
    }
}

#[derive(Deserialize)]
struct SessionMeta {
    id: Option<String>,
    cli_version: Option<String>,
    forked_from_id: Option<String>,
    subagent_history_start_ordinal: Option<u64>,
    /// Where a fork that copies none of its parent's lines goes on from.
    history_base: Option<serde::de::IgnoredAny>,
    /// A front end's name, or `{"subagent": …}` for a child thread; open-ended.
    source: Option<Value>,
}

impl SessionMeta {
    /// Whether the rollout goes on with parent history copied after this, its own first line.
    const fn has_copied_history(&self) -> bool {
        self.forked_from_id.is_some() || self.subagent_history_start_ordinal.is_some()
    }

    /// Whether another thread's `spawn_agent` call started this one.
    fn is_spawned(&self) -> bool {
        self.source
            .as_ref()
            .is_some_and(|source| source.pointer("/subagent/thread_spawn").is_some())
    }
}

/// An item of the conversation: a message of any side, or a part of a response.
#[derive(Deserialize)]
struct ResponseItem {
    #[serde(rename = "type")]
    kind: String,
    role: Option<String>,
}

impl ResponseItem {
    /// A tool result can be the first item in a resumed file, before the model has spoken.
    fn is_output(&self) -> bool {
        self.role.as_deref().is_none_or(|role| role == "assistant")
            && !self.kind.ends_with("_output")
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ContextEvent {
    ThreadSettingsApplied {
        thread_id: Option<String>,
        thread_settings: ThreadSettings,
    },
    TaskStarted {
        turn_id: Option<String>,
    },
    TokenCount {
        info: Option<TokenInfo>,
    },
    EnteredReviewMode,
    ExitedReviewMode,
    ThreadRolledBack,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct TokenInfo {
    total_token_usage: Option<TotalTokens>,
    last_token_usage: Option<TotalTokens>,
}

impl TokenInfo {
    fn readings(self) -> Option<(TotalTokens, TotalTokens)> {
        self.total_token_usage.zip(self.last_token_usage)
    }
}

#[derive(Deserialize)]
#[expect(clippy::struct_field_names, reason = "the fields are Codex's own keys")]
struct TotalTokens {
    #[serde(default, deserialize_with = "token_count")]
    total_tokens: Option<u64>,
    #[serde(default, deserialize_with = "token_count")]
    input_tokens: Option<u64>,
    #[serde(default, deserialize_with = "token_count")]
    cached_input_tokens: Option<u64>,
    #[serde(default, deserialize_with = "token_count")]
    cache_write_input_tokens: Option<u64>,
    #[serde(default, deserialize_with = "token_count")]
    output_tokens: Option<u64>,
    #[serde(default, deserialize_with = "token_count")]
    reasoning_output_tokens: Option<u64>,
}

impl TotalTokens {
    /// The same required buckets as the normalizer reads. A line it can't read mustn't
    /// advance the baseline and take its increase out of the next one.
    fn counts(&self) -> Option<[u64; 5]> {
        self.total_tokens?;
        Some([
            self.input_tokens?,
            self.cached_input_tokens?,
            self.cache_write_input_tokens.unwrap_or_default(),
            self.output_tokens?,
            self.reasoning_output_tokens.unwrap_or_default(),
        ])
    }
}

/// Codex may add an estimate after a compaction, but the total still covers input and output.
pub(crate) fn inconsistent_total(counts: [u64; 5], total: u64) -> bool {
    total == u64::MAX || counts[0].saturating_add(counts[3]) > total
}

/// When Codex wrote a line.
#[derive(Deserialize)]
struct Written {
    timestamp: DateTime<Utc>,
}

#[derive(Deserialize)]
struct ThreadSettings {
    /// Absent when the thread has no tier: Codex skips a `None`.
    service_tier: Option<String>,
}

/// Updates `ctx` from one rollout line.
///
/// The first `session_meta` names the version, as Codex itself reads it: a fork copies its
/// parent's `session_meta` after its own, and a resumed thread writes none. The latest
/// `thread_settings_applied` names the tier, since each one carries the thread's whole settings.
/// A compaction's call reaches only the first `token_count` after its `compacted` line.
///
/// Copied history starts after the first `session_meta` of a fork or subagent, or, before
/// [`NAMED_FORKS`], at a second line that is another thread's `session_meta`. A subagent of
/// [`UNNAMED_SUBAGENT_FORKS`] is taken to have some; one with none starts with its own first turn
/// (0.130.0: core/src/tasks/regular.rs:51-57), which ends the copy at once. The copy runs to the
/// thread's own `thread_settings_applied`, which Codex writes right after the copy since 0.146.0,
/// at `subagent_history_start_ordinal` when there is one; before that to the thread's own first
/// turn; and before [`NAMED_TURNS`] to the first pause. Copied lines change nothing else but
/// [`INHERITED_TOKENS`] and, before [`NAMED_TURNS`], [`MODEL`] and [`EFFORT`].
pub(crate) fn file_context(_surface: &JsonlTail, line: &[u8], ctx: &mut FileContext) {
    update_context(line, ctx);
}

pub(crate) fn update_context(line: &[u8], ctx: &mut FileContext) {
    // The estimate's `token_count` was the line before; no later line carries its compaction.
    ctx.remove(&COMPACTION_RESPONSE_ID);
    let before = before_readable_total(ctx);
    ctx.remove(&PREVIOUS_TOTAL);
    ctx.remove(&UNREADABLE_TOTAL);
    let first_line_thread = ctx.get(&FIRST_LINE_THREAD).map(str::to_owned);
    ctx.remove(&FIRST_LINE_THREAD);
    end_copy_at_pause(line, ctx);
    let bytes = line;
    let Some((line, written)) = context_line(line, ctx) else {
        return;
    };
    let copied_by = ctx.get(&INHERITED_BY).map(str::to_owned);
    let is_copied = copied_by.is_some();
    match line {
        ContextLine::SessionMeta(meta) => apply_session_meta(meta, first_line_thread, ctx),
        ContextLine::EventMsg(ContextEvent::ThreadSettingsApplied {
            thread_id,
            thread_settings,
        }) => {
            if is_copied && thread_id != copied_by {
                return;
            }
            ctx.remove(&INHERITED_BY);
            set_or_remove(ctx, &THREAD_SERVICE_TIER, thread_settings.service_tier);
        }
        ContextLine::EventMsg(ContextEvent::TaskStarted { turn_id }) => {
            let is_own = |thread: String| {
                turn_id
                    .as_deref()
                    .is_some_and(|turn| started_after(turn, &thread))
            };
            if !copied_by.is_none_or(is_own) {
                return;
            }
            ctx.remove(&INHERITED_BY);
            set_or_remove(ctx, &TURN_ID, turn_id);
        }
        ContextLine::EventMsg(ContextEvent::TokenCount { info }) if is_copied => {
            let Some(total) = info.and_then(|info| info.total_token_usage) else {
                return;
            };
            if counts_calls(ctx) {
                if let Some(tokens) = total.total_tokens {
                    ctx.set(INHERITED_TOKENS.clone(), tokens.to_string());
                }
            } else {
                // The thread's own totals go on from its parent's.
                read_total(&total, None, written, ctx);
            }
        }
        ContextLine::TurnContext { model, effort, .. } => {
            // Where only a pause ends the copy, the last one in it can be the fork's own
            // ([`COPY_PAUSE`]); a parent's gives way to the one the fork writes for its own turn.
            if is_copied && names_turns(ctx) {
                return;
            }
            apply_turn(model, effort, ctx);
        }
        ContextLine::ResponseItem(item) => {
            if item.is_output() {
                ctx.remove(&ROLLED_BACK);
                if ctx.get(&COUNTED_TOTAL) == Some(UNANSWERED_TOTAL) {
                    ctx.set(COUNTED_TOTAL.clone(), Reading::START.to_string());
                }
            }
        }
        _ if is_copied => {}
        ContextLine::Compacted {
            compaction_response_id,
        } => {
            let unnamed = counts_calls(ctx).then(|| UNNAMED_CALL.to_owned());
            let call = compaction_response_id.or(unnamed);
            set_or_remove(ctx, &PENDING_COMPACTION_RESPONSE_ID, call);
        }
        ContextLine::TokenUsageRecord(record) => record.apply(before.as_ref(), ctx),
        ContextLine::EventMsg(ContextEvent::ThreadRolledBack) => {
            if ctx.get(&COUNTED_TOTAL).is_some() {
                ctx.set(ROLLED_BACK.clone(), "true".to_owned());
            }
        }
        ContextLine::EventMsg(ContextEvent::TokenCount { info }) => {
            if let Some((total, last)) = info.and_then(TokenInfo::readings) {
                read_total(&total, Some(&last), written, ctx);
                if ctx.get(&PREVIOUS_TOTAL).is_some() && !is_readable(bytes) {
                    ctx.set(UNREADABLE_TOTAL.clone(), "true".to_owned());
                }
            }
            let pending = ctx.get(&PENDING_COMPACTION_RESPONSE_ID).map(str::to_owned);
            ctx.remove(&PENDING_COMPACTION_RESPONSE_ID);
            if let Some(response_id) = pending {
                ctx.set(COMPACTION_RESPONSE_ID.clone(), response_id);
            }
        }
        ContextLine::EventMsg(ContextEvent::EnteredReviewMode) => {
            if release_of(ctx.harness_version())
                .is_some_and(|release| FORWARDED_REVIEWS.contains(&release))
            {
                ctx.set(IN_FORWARDED_REVIEW.clone(), "true".to_owned());
            }
        }
        ContextLine::EventMsg(ContextEvent::ExitedReviewMode) => ctx.remove(&IN_FORWARDED_REVIEW),
        ContextLine::EventMsg(ContextEvent::Other) | ContextLine::Other => {}
    }
}

fn context_line(
    bytes: &[u8],
    ctx: &mut FileContext,
) -> Option<(ContextLine, Option<DateTime<Utc>>)> {
    let at = serde_json::from_slice::<Written>(bytes)
        .ok()
        .map(|w| w.timestamp)
        .filter(|at| at.timestamp_nanos_opt().is_some());
    let line = serde_json::from_slice::<ContextLine>(bytes).ok();
    // Even a malformed line needs the time of its predecessor for the uncounted list.
    if ctx.harness_version().is_some()
        || matches!(&line, Some(ContextLine::SessionMeta(meta)) if meta.id.is_some())
    {
        ctx.remember_time(at, &PRECEDING_TIME);
    }
    let line = line?;
    track_copies(&line, at, ctx);
    Some((line, at.or_else(|| ctx.get(&PRECEDING_TIME)?.parse().ok())))
}

pub(crate) static PRECEDING_TIME: LazyLock<AttributeKey> =
    LazyLock::new(|| key("codex.preceding_time"));
pub(crate) static COPIED_FROM: LazyLock<AttributeKey> = LazyLock::new(|| key("codex.copied_from"));
pub(crate) static COPY_BASELINE: LazyLock<AttributeKey> =
    LazyLock::new(|| key("codex.copy_baseline"));
pub(crate) static COPY_MODEL: LazyLock<AttributeKey> = LazyLock::new(|| key("codex.copy_model"));
pub(crate) static MODEL_TURN: LazyLock<AttributeKey> = LazyLock::new(|| key("codex.model_turn"));
pub(crate) static COPY_HAS_RECORDS: LazyLock<AttributeKey> =
    LazyLock::new(|| key("codex.copy_has_records"));
static FORK_TIME: LazyLock<AttributeKey> = LazyLock::new(|| key("codex.fork_time"));

// A clock step can make the parent's turn id newer than the fork. The copied
// block is written at fork time, even for turns that originally ran hours apart.
// Keep the extra evidence separate from the conversation reader's copy boundary.
fn track_copies(line: &ContextLine, at: Option<DateTime<Utc>>, ctx: &mut FileContext) {
    // A task start and the context that supplies its model can move separately.
    if let ContextLine::TurnContext { turn_id, .. } = line {
        set_or_remove(
            ctx,
            &MODEL_TURN,
            turn_id.as_ref().and_then(Value::as_str).map(str::to_owned),
        );
    }
    if let ContextLine::SessionMeta(meta) = line
        && ctx.harness_version().is_none()
        && let Some(parent) = &meta.forked_from_id
    {
        ctx.set(COPIED_FROM.clone(), parent.clone());
        set_or_remove(ctx, &FORK_TIME, at.map(|t| t.to_rfc3339()));
        return;
    }
    if ctx.get(&COPIED_FROM).is_none() && ctx.get(&INHERITED_BY).is_none() {
        ctx.remove(&COPY_MODEL);
        return;
    }
    let holder = ctx.get(&INHERITED_BY);
    let same_time = ctx
        .get(&FORK_TIME)
        .and_then(|s| s.parse::<DateTime<Utc>>().ok())
        .is_some_and(|t| Some(t) == at);
    let own_turn = |turn: Option<&str>| {
        !same_time && holder.is_none_or(|id| turn.is_some_and(|t| started_after(t, id)))
    };
    let own = match line {
        ContextLine::EventMsg(ContextEvent::ThreadSettingsApplied { thread_id, .. }) => {
            thread_id.as_deref().is_some_and(|id| {
                Some(id) == holder || holder.is_none() && Some(id) != ctx.get(&COPIED_FROM)
            })
        }
        ContextLine::EventMsg(ContextEvent::TaskStarted { turn_id }) => {
            own_turn(turn_id.as_deref())
        }
        ContextLine::TurnContext { turn_id, .. } => {
            own_turn(turn_id.as_ref().and_then(Value::as_str))
        }
        // A fork can start its own turn in the same millisecond as the copy.
        // Its next, later count then belongs to that turn.
        ContextLine::EventMsg(ContextEvent::TokenCount { .. }) => holder.is_none() && !same_time,
        ContextLine::TokenUsageRecord(record) => record
            .thread_id
            .as_ref()
            .is_some_and(|id| Some(id.as_str()) == holder),
        _ => false,
    };
    if own {
        end_copy(ctx);
    } else if let ContextLine::SessionMeta(SessionMeta { id: Some(id), .. })
    | ContextLine::EventMsg(ContextEvent::ThreadSettingsApplied {
        thread_id: Some(id),
        ..
    }) = line
    {
        // A fork of a fork can copy more than one thread's running totals.
        ctx.set(COPIED_FROM.clone(), id.clone());
    }
    // A clock step can also hide the inherited baseline from the older reader.
    if ctx.get(&COPIED_FROM).is_some()
        && counts_calls(ctx)
        && let ContextLine::EventMsg(ContextEvent::TokenCount { info: Some(info) }) = line
        && let Some(tokens) = info.total_token_usage.as_ref().and_then(|t| t.total_tokens)
    {
        ctx.set(COPY_BASELINE.clone(), tokens.to_string());
    }
    if let ContextLine::TokenUsageRecord(_) = line
        && ctx.get(&COPIED_FROM).is_some()
    {
        ctx.set(COPY_HAS_RECORDS.clone(), "true".into());
    }
    if let ContextLine::TurnContext { model, .. } = line {
        set_or_remove(ctx, &COPY_MODEL, model.clone());
    }
}

fn end_copy(ctx: &mut FileContext) {
    ctx.remove(&COPIED_FROM);
    ctx.remove(&FORK_TIME);
    ctx.remove(&COPY_HAS_RECORDS);
}

fn apply_turn(model: Option<String>, effort: Option<String>, ctx: &mut FileContext) {
    // A switch away and back between readings still leaves the increase unattributed.
    if ctx.get(&MODEL).is_some()
        && ctx.get(&MODEL) != model.as_deref()
        && let Some(mut previous) = ctx
            .get(&COUNTED_TOTAL)
            .and_then(|text| text.parse::<Reading>().ok())
        && let Some((_, read_of)) = &mut previous.read
    {
        read_of.clear();
        ctx.set(COUNTED_TOTAL.clone(), previous.to_string());
    }
    set_or_remove(ctx, &MODEL, model);
    set_or_remove(ctx, &EFFORT, effort);
    // A review ends with its turn, even one Codex quit in the middle of.
    ctx.remove(&IN_FORWARDED_REVIEW);
}

/// Takes `total`, a `token_count` line's that was `written`, as the file's [`COUNTED_TOTAL`] while it
/// keeps one, and the one before as the line's [`PREVIOUS_TOTAL`]. A damaged or repeated total isn't
/// taken, so the next one is read against the last whole one; a copied one holds any number of the
/// parent's calls.
fn read_total(
    total: &TotalTokens,
    last: Option<&TotalTokens>,
    written: Option<DateTime<Utc>>,
    ctx: &mut FileContext,
) {
    let Some(mut previous) = ctx.get(&COUNTED_TOTAL).map(str::to_owned) else {
        return;
    };
    if ctx.get(&ROLLED_BACK).is_some() {
        ctx.remove(&ROLLED_BACK);
        UNANSWERED_TOTAL.clone_into(&mut previous);
    }
    let previous_reading = previous.parse::<Reading>();
    ctx.set(PREVIOUS_TOTAL.clone(), previous);
    // A copied history only sets a baseline. An impossible response of our own must leave
    // its increase for the next reading or record, whichever comes first.
    let is_copied = last.is_none();
    if let Some(last) = last
        && last
            .counts()
            .is_none_or(|counts| is_past_a_call(counts, ctx.get(&MODEL)))
    {
        return;
    }
    let Some(counts) = total.counts() else {
        return;
    };
    if total
        .total_tokens
        .is_some_and(|tokens| inconsistent_total(counts, tokens))
    {
        return;
    }
    let model = ctx.get(&MODEL).unwrap_or_default().to_owned();
    let change = previous_reading.map(|previous| previous.change_to(counts, written, &model));
    let is_later_reading = match change {
        // The first total a file holds of another's responses has nothing it could be read against.
        Ok(Change::Rise(_) | Change::Restart) | Err(ParseReadingError) => true,
        Ok(Change::Damage(_) | Change::Repeat) => is_copied,
    };
    if is_later_reading && !counts.contains(&u64::MAX) {
        let read = written.map(|written| (written, model));
        ctx.set(COUNTED_TOTAL.clone(), Reading { counts, read }.to_string());
    }
}

/// Whether the file's Codex wrote its calls' usage as `token_count`s alone.
fn counts_calls(ctx: &FileContext) -> bool {
    release_of(ctx.harness_version()).is_some_and(|release| release < USAGE_RECORDS)
}

/// Whether the file's Codex named the turns in it.
fn names_turns(ctx: &FileContext) -> bool {
    release_of(ctx.harness_version()).is_none_or(|release| release >= NAMED_TURNS)
}

/// Updates `ctx` from a `session_meta`: the file's first, or, right after a first line that named
/// `first_line_thread`, the parent's first copied line.
fn apply_session_meta(meta: SessionMeta, first_line_thread: Option<String>, ctx: &mut FileContext) {
    if ctx.harness_version().is_some() {
        if let Some(thread) = first_line_thread
            && meta.id.as_ref().is_some_and(|id| *id != thread)
        {
            ctx.set(INHERITED_BY.clone(), thread);
        }
        return;
    }
    let version = meta.cli_version.as_ref().and_then(|text| text.parse().ok());
    let release = release_of(version.as_ref());
    let has_named_forks = release.is_none_or(|release| release >= NAMED_FORKS);
    if let Some(version) = version {
        ctx.set_harness_version(version);
    }
    let is_fork = meta.has_copied_history()
        || (meta.is_spawned()
            && release.is_some_and(|release| UNNAMED_SUBAGENT_FORKS.contains(&release)));
    // A late header must not count a recorded response again under its running total.
    if ctx.harness_version().is_some()
        && !counts_calls(ctx)
        && ctx.get(&HAS_USAGE_RECORDS).is_none()
    {
        let start = if meta.history_base.is_some() {
            FORKED_TOTAL
        } else {
            UNANSWERED_TOTAL
        };
        ctx.set(COUNTED_TOTAL.clone(), start.to_owned());
    }
    if let Some(id) = meta.id {
        if is_fork {
            ctx.set(FORK_THREAD.clone(), id.clone());
            ctx.set(INHERITED_BY.clone(), id);
        } else if !has_named_forks {
            ctx.set(FIRST_LINE_THREAD.clone(), id);
        }
    }
}

/// Ends the copied history of a fork from before [`NAMED_TURNS`] at a line written
/// [`COPY_PAUSE`] or more after the last copied one.
fn end_copy_at_pause(line: &[u8], ctx: &mut FileContext) {
    if names_turns(ctx) || ctx.get(&INHERITED_BY).is_none() {
        return;
    }
    let Ok(Written { timestamp }) = serde_json::from_slice(line) else {
        return;
    };
    let last: Option<DateTime<Utc>> = ctx.get(&COPIED_AT).and_then(|at| at.parse().ok());
    if last.is_some_and(|last| timestamp - last >= COPY_PAUSE) {
        ctx.remove(&COPIED_AT);
        ctx.remove(&INHERITED_BY);
        end_copy(ctx);
    } else {
        ctx.set(COPIED_AT.clone(), timestamp.to_rfc3339());
    }
}

/// Whether turn `turn` started after thread `thread` did. Codex gives both a `UUIDv7`, which sorts
/// by the time it was made (0.100.0: `core/src/codex.rs:450`, `protocol/src/thread_id.rs:20`); a turn
/// it gave a random id says nothing.
fn started_after(turn: &str, thread: &str) -> bool {
    let is_timed = |id: &str| id.len() == 36 && id.as_bytes()[14] == b'7';
    is_timed(turn) && is_timed(thread) && turn > thread
}

/// Sets `key` to `value`, or drops it when the line leaves it out, so no later line carries a
/// stale value.
fn set_or_remove(ctx: &mut FileContext, key: &AttributeKey, value: Option<String>) {
    match value {
        Some(value) => ctx.set(key.clone(), value),
        None => ctx.remove(key),
    }
}

#[cfg(test)]
mod tests {
    use scry_schema::HarnessVersion;

    use super::*;
    use crate::capture::tests::rollout_surfaces;

    fn context_after(lines: &[&str]) -> FileContext {
        let surface = rollout_surfaces()[0];
        let mut ctx = FileContext::default();
        for line in lines {
            file_context(surface, line.as_bytes(), &mut ctx);
        }
        ctx
    }

    fn meta(version: &str) -> String {
        format!(
            r#"{{"timestamp":"2000-01-01T00:00:00.000Z","type":"session_meta","payload":{{"id":"thread-1","cli_version":"{version}","originator":"codex_exec"}}}}"#
        )
    }

    fn settings(tier: Option<&str>) -> String {
        thread_settings("thread-1", tier)
    }

    fn thread_settings(thread: &str, tier: Option<&str>) -> String {
        let tier = tier.map_or(String::new(), |tier| format!(r#","service_tier":"{tier}""#));
        format!(
            r#"{{"timestamp":"2000-01-01T00:00:01.000Z","type":"event_msg","payload":{{"type":"thread_settings_applied","thread_id":"{thread}","thread_settings":{{"model":"gpt-test"{tier}}}}}}}"#
        )
    }

    fn turn_started(turn: &str) -> String {
        format!(
            r#"{{"timestamp":"2000-01-01T00:00:02.000Z","type":"event_msg","payload":{{"type":"task_started","turn_id":"{turn}"}}}}"#
        )
    }

    fn turn_context(model: &str) -> String {
        format!(
            r#"{{"timestamp":"2000-01-01T00:00:02.000Z","type":"turn_context","payload":{{"turn_id":"t","model":"{model}"}}}}"#
        )
    }

    fn turn_context_with_effort(effort: &str) -> String {
        format!(
            r#"{{"timestamp":"2000-01-01T00:00:02.000Z","type":"turn_context","payload":{{"turn_id":"t","model":"gpt-a","effort":"{effort}"}}}}"#
        )
    }

    const COMPACTED: &str = r#"{"timestamp":"2000-01-01T00:00:03.000Z","type":"compacted","payload":{"message":"","compaction_response_id":"resp-c"}}"#;

    /// A subagent's first line: it copies parent history up to its own settings.
    const SUBAGENT_META: &str = r#"{"timestamp":"2000-01-01T00:00:00.000Z","ordinal":0,"type":"session_meta","payload":{"id":"child","cli_version":"0.169.0","parent_thread_id":"parent","forked_from_id":"parent","subagent_history_start_ordinal":4}}"#;

    #[test]
    fn the_first_session_meta_names_the_version_of_a_fork() {
        let ctx = context_after(&[&meta("0.169.0"), &meta("0.160.0")]);
        assert_eq!(
            ctx.harness_version().map(HarnessVersion::as_str),
            Some("0.169.0")
        );
    }

    #[test]
    fn the_latest_thread_settings_name_the_tier() {
        let ctx = context_after(&[
            &meta("0.169.0"),
            &settings(Some("flex")),
            &settings(Some("priority")),
        ]);
        assert_eq!(ctx.get(&THREAD_SERVICE_TIER), Some("priority"));
        // A thread that drops its tier writes settings without one.
        let ctx = context_after(&[&settings(Some("priority")), &settings(None)]);
        assert_eq!(ctx.get(&THREAD_SERVICE_TIER), None);
    }

    #[test]
    fn the_latest_turn_names_the_turn_and_model() {
        let ctx = context_after(&[
            &meta("0.169.0"),
            &turn_started("turn-1"),
            &turn_context("gpt-a"),
            &turn_started("turn-2"),
            &turn_context("gpt-b"),
        ]);
        assert_eq!(
            (ctx.get(&TURN_ID), ctx.get(&MODEL)),
            (Some("turn-2"), Some("gpt-b"))
        );
    }

    #[test]
    fn the_latest_turn_context_names_the_effort() {
        let ctx = context_after(&[
            &meta("0.169.0"),
            &turn_context_with_effort("low"),
            &turn_context_with_effort("xhigh"),
        ]);
        assert_eq!(ctx.get(&EFFORT), Some("xhigh"));
        // A turn that sends no effort leaves none, so no later line carries the last turn's.
        let ctx = context_after(&[&turn_context_with_effort("high"), &turn_context("gpt-b")]);
        assert_eq!(ctx.get(&EFFORT), None);
    }

    #[test]
    fn a_compaction_reaches_only_the_first_token_count_after_it() {
        // Codex writes a later `token_count` with every count 0 when the context window fills.
        let surface = rollout_surfaces()[0];
        let mut ctx = FileContext::default();
        let token_count = r#"{"timestamp":"2000-01-01T00:00:04.000Z","type":"event_msg","payload":{"type":"token_count","info":null,"rate_limits":null}}"#;
        let lines = [
            meta("0.169.0"),
            turn_started("turn-1"),
            COMPACTED.to_owned(),
            turn_context("gpt-a"),
            token_count.to_owned(),
            token_count.to_owned(),
            turn_started("turn-2"),
            token_count.to_owned(),
        ];
        let mut stamped = Vec::new();
        for line in &lines {
            file_context(surface, line.as_bytes(), &mut ctx);
            stamped.push(ctx.get(&COMPACTION_RESPONSE_ID).map(str::to_owned));
        }
        let estimate = Some("resp-c".to_owned());
        assert_eq!(
            stamped,
            [None, None, None, None, estimate, None, None, None]
        );
    }

    #[test]
    fn copied_parent_history_runs_to_the_threads_own_settings() {
        let surface = rollout_surfaces()[0];
        let mut ctx = FileContext::default();
        let mut marked = Vec::new();
        let lines = [
            SUBAGENT_META.to_owned(),
            meta("0.160.0"),
            turn_started("parent-turn"),
            turn_context("parent-model"),
            thread_settings("parent", Some("priority")),
            thread_settings("child", None),
            turn_started("child-turn"),
        ];
        for line in &lines {
            file_context(surface, line.as_bytes(), &mut ctx);
            marked.push(ctx.get(&INHERITED_BY).map(str::to_owned));
        }
        let child = Some("child".to_owned());
        assert_eq!(
            marked,
            [
                child.clone(),
                child.clone(),
                child.clone(),
                child.clone(),
                child,
                None,
                None
            ]
        );
        // Copied lines set neither the parent's turn, model nor tier on the child.
        assert_eq!(
            (
                ctx.get(&TURN_ID),
                ctx.get(&MODEL),
                ctx.get(&THREAD_SERVICE_TIER)
            ),
            (Some("child-turn"), None, None)
        );
        assert_eq!(
            ctx.harness_version().map(HarnessVersion::as_str),
            Some("0.169.0")
        );
    }

    /// Which of `lines` the file's context marks as copied.
    fn copied(lines: &[String]) -> Vec<bool> {
        let surface = rollout_surfaces()[0];
        let mut ctx = FileContext::default();
        lines
            .iter()
            .map(|line| {
                file_context(surface, line.as_bytes(), &mut ctx);
                ctx.get(&INHERITED_BY).is_some()
            })
            .collect()
    }

    /// The `session_meta` of thread `thread`, a fork of `fork_of`.
    fn thread_meta(version: &str, thread: &str, fork_of: Option<&str>) -> String {
        let fork = fork_of.map_or(String::new(), |id| format!(r#","forked_from_id":"{id}""#));
        format!(
            r#"{{"timestamp":"2000-01-01T00:00:00.000Z","type":"session_meta","payload":{{"id":"{thread}","cli_version":"{version}"{fork}}}}}"#
        )
    }

    /// A line of no kind the context reads, `millis` after the rollout's first.
    fn message_at(millis: u32) -> String {
        format!(
            r#"{{"timestamp":"2000-01-01T00:00:{:02}.{:03}Z","type":"response_item","payload":{{"type":"message"}}}}"#,
            millis / 1000,
            millis % 1000
        )
    }

    #[test]
    fn a_copy_that_no_settings_end_runs_to_the_threads_own_first_turn() {
        let thread = "019c0000-2000-7000-8000-000000000001";
        let lines = [
            thread_meta("0.130.0", thread, Some("parent")),
            thread_meta("0.130.0", "parent", None),
            // The parent's turns: one from before the fork, and one of its random ids.
            turn_started("019c0000-1000-7000-8000-000000000002"),
            turn_started("f19c0000-1000-4000-8000-000000000003"),
            // No pause ends the copy, since the thread names its own turns.
            message_at(40_000),
            turn_started("019c0000-3000-7000-8000-000000000004"),
            message_at(40_001),
        ];
        assert_eq!(copied(&lines), [true, true, true, true, true, false, false]);
    }

    #[test]
    fn a_copy_from_before_codex_named_turns_runs_to_the_first_pause() {
        let lines = |version: &str, fork_of| {
            [
                thread_meta(version, "child", fork_of),
                thread_meta(version, "parent", None),
                message_at(10),
                message_at(900),
                message_at(1_800),
                message_at(2_800),
                message_at(2_801),
            ]
        };
        let copy = [true, true, true, true, false, false];
        assert_eq!(copied(&lines("0.99.0", Some("parent")))[1..], copy);
        // A version whose first line doesn't say it is a fork's: the second line does.
        let unnamed = copied(&lines("0.63.0", None));
        assert!(!unnamed[0], "the thread's own first line");
        assert_eq!(unnamed[1..], copy);
    }

    #[test]
    fn an_unreadable_turn_id_does_not_hide_the_model_or_effort() {
        let line =
            r#"{"type":"turn_context","payload":{"turn_id":42,"model":"new","effort":"high"}}"#;
        let ctx = context_after(&[&meta("0.180.0"), &turn_context("old"), line]);
        assert_eq!(ctx.get(&MODEL), Some("new"));
        assert_eq!(ctx.get(&EFFORT), Some("high"));
    }

    #[test]
    fn a_pause_ends_the_copy_for_both_readers_before_codex_named_turns() {
        let ctx = context_after(&[
            &thread_meta("0.99.0", "child", Some("parent")),
            &message_at(1),
            &message_at(2_000),
        ]);
        assert_eq!(ctx.get(&INHERITED_BY), None);
        assert_eq!(ctx.get(&COPIED_FROM), None);
    }

    #[test]
    fn a_second_line_that_names_the_same_thread_starts_no_copy() {
        let lines = [
            thread_meta("0.63.0", "thread-1", None),
            thread_meta("0.63.0", "thread-1", None),
            thread_meta("0.63.0", "thread-2", None),
        ];
        assert_eq!(copied(&lines), [false; 3]);
    }

    #[test]
    fn a_spawned_thread_copies_until_its_first_turn_where_its_version_may_leave_a_fork_unnamed() {
        let thread = "019c0000-2000-7000-8000-000000000001";
        let copies = |version: &str, source: &str| {
            let meta = format!(
                r#"{{"timestamp":"2000-01-01T00:00:00.000Z","type":"session_meta","payload":{{"id":"{thread}","cli_version":"{version}","source":{source}}}}}"#
            );
            let own_turn = turn_started("019c0000-3000-7000-8000-000000000002");
            copied(&[meta, message_at(1), own_turn])
        };
        let spawned = r#"{"subagent":{"thread_spawn":{"parent_thread_id":"parent","depth":1}}}"#;
        for version in ["0.119.0", "0.134.0"] {
            assert_eq!(copies(version, spawned), [true, true, false], "{version}");
        }
        // Before, no subagent could copy its parent's last turns alone; since, the copy is named.
        for version in ["0.118.0", "0.135.0"] {
            assert_eq!(copies(version, spawned), [false; 3], "{version}");
        }
        for source in [r#""cli""#, r#"{"subagent":"review"}"#] {
            assert_eq!(copies("0.130.0", source), [false; 3], "{source}");
        }
    }

    #[test]
    fn a_fork_keeps_the_running_total_it_copied_last() {
        let count = |total: u64| {
            format!(
                r#"{{"timestamp":"2000-01-01T00:00:00.000Z","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{{"total_tokens":{total}}}}}}}}}"#
            )
        };
        let lines = |version: &str| {
            [
                thread_meta(version, "child", Some("parent")),
                count(100),
                count(250),
                thread_settings("child", None),
                count(400),
            ]
        };
        let inherited = |version: &str| {
            let lines = lines(version);
            let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
            let ctx = context_after(&lines);
            ctx.get(&INHERITED_TOKENS).map(str::to_owned)
        };
        assert_eq!(inherited("0.150.0"), Some("250".to_owned()));
        // A version whose counts write no call needs no total to tell them apart.
        assert_eq!(inherited("0.153.0"), None);
    }

    #[test]
    fn only_a_file_an_older_version_started_marks_its_usage_records() {
        let record = r#"{"timestamp":"2000-01-01T00:00:02.000Z","type":"token_usage_record","payload":{"response_id":"resp-1"}}"#;
        let is_marked = |version: &str| {
            let ctx = context_after(&[&meta(version), record]);
            ctx.get(&HAS_USAGE_RECORDS).is_some()
        };
        assert!(is_marked("0.152.0"));
        assert!(!is_marked("0.153.0"));
        assert!(!is_marked("0.0.0"), "a build that names no release");
    }

    #[test]
    fn a_thread_without_a_parent_copies_nothing() {
        let ctx = context_after(&[&meta("0.169.0"), &turn_started("turn-1")]);
        assert_eq!(ctx.get(&INHERITED_BY), None);
    }

    #[test]
    fn other_lines_change_nothing() {
        let lines = [
            r#"{"timestamp":"2000-01-01T00:00:02.000Z","type":"event_msg","payload":{"type":"token_count","info":null}}"#,
            r#"{"timestamp":"2000-01-01T00:00:02.000Z","type":"response_item","payload":{"type":"message","role":"user","content":[]}}"#,
            r#"{"type":"session_meta","payload":{"cli_version":""}}"#,
            r#"{"type":"session_meta"}"#,
            "not json",
            "[]",
        ];
        assert_eq!(context_after(&lines), FileContext::default());
    }
}
