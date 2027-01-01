//! What sessions add up to, known without scry's readers.
//!
//! An invented history ([`History`]) is a set of session files written as Claude Code writes them:
//! the generator picks each call's numbers first and then writes the lines the harness would write
//! for them, so no total in it was ever counted by a reader. The crate depends on no other crate of
//! the workspace, so a mistake in scry's readers can't repeat itself here.

mod claude_code;
mod price;

use std::collections::BTreeMap;
use std::iter::Sum;
use std::ops::{AddAssign, Range};
use std::path::PathBuf;

use chrono::{DateTime, SecondsFormat};
use serde_json::{Value, json};

pub use price::Model;

/// A harness whose files the crate writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Harness {
    /// Claude Code's transcripts, under its config folder.
    ClaudeCode,
}

impl Harness {
    /// Every harness.
    pub const ALL: [Self; 1] = [Self::ClaudeCode];

    /// The harness's name, as scry's streams spell it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
        }
    }
}

/// What a history holds beside ordinary sessions, whose replies are written over several lines that
/// each repeat their counts, read and write the cache, and reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// A subagent with a file of its own.
    Subagent,
    /// A subagent whose file starts with a copy of the conversation that started it: a fork of
    /// another subagent, whose copies name the fork and don't say that they are copies.
    ForkedSubagent,
    /// The session goes on a day later in the same file, under a newer version.
    Resume,
    /// Another session's file starts with copies of this one's lines.
    Fork,
    /// A fork by `claude -p --resume <id> --fork-session`, whose copies don't say that they are.
    HeadlessFork,
    /// A headless fork that lost the line which parts its copies from its own, its queued prompt. Each
    /// reply still names the session that asked for it.
    UnmarkedFork,
    /// A later turn asks another model.
    ModelChange,
    /// A reply that asked another model for advice midway: three requests, of which the reply's own
    /// counts leave the advisor's out.
    Advisor,
    /// Each reply's lines but the last hold a placeholder for its output and no stop reason, as
    /// 2.1.296 could write them.
    PlaceholderOutput,
    /// A reply that was stopped while it streamed: every line holds the placeholder, so its output
    /// isn't known and counts as none.
    InterruptedReply,
    /// The file ends in the middle of a reply's line, which holds no readable count.
    CutLastLine,
    /// The file's last reply is whole, without the newline that ends a line.
    MissingFinalNewline,
    /// A reply's text ends in half a surrogate pair, as JavaScript writes a string cut inside an
    /// emoji.
    HalfAnEmoji,
    /// Counts written with a decimal point (`1000.0`), as a program that rewrote the file might.
    DecimalCounts,
    /// The machine's clock is set back two hours between two turns.
    ClockStep,
    /// The clock is set back between a headless run's queued prompt and its first line.
    ClockStepInHeadlessRun,
    /// Four replies with a count no model can reach or below zero: none of them counts, and the
    /// session's others do.
    AbsurdCounts,
    /// A reply that names no request.
    MissingRequestId,
}

impl Trouble {
    /// Every trouble `harness`'s files can hold.
    pub const fn of(harness: Harness) -> &'static [Self] {
        match harness {
            Harness::ClaudeCode => &[
                Self::Subagent,
                Self::ForkedSubagent,
                Self::Resume,
                Self::Fork,
                Self::HeadlessFork,
                Self::UnmarkedFork,
                Self::ModelChange,
                Self::Advisor,
                Self::PlaceholderOutput,
                Self::InterruptedReply,
                Self::CutLastLine,
                Self::MissingFinalNewline,
                Self::HalfAnEmoji,
                Self::DecimalCounts,
                Self::ClockStep,
                Self::ClockStepInHeadlessRun,
                Self::AbsurdCounts,
                Self::MissingRequestId,
            ],
        }
    }
}

/// Sessions scry doesn't count right yet.
#[derive(Clone, Copy, Debug)]
pub struct Miscount {
    /// Whose sessions.
    pub harness: Harness,
    /// The troubles they hold, alone or together.
    pub troubles: &'static [Trouble],
    /// What scry does with them instead.
    pub instead: &'static str,
}

/// Every known [`Miscount`].
///
/// A test that reads histories through scry fails when one of these comes out right, so the fix
/// that does it also takes the entry off the list.
pub const MISCOUNTED: &[Miscount] = &[
    Miscount {
        harness: Harness::ClaudeCode,
        troubles: &[Trouble::MissingFinalNewline],
        instead: "a line without its newline waits for more, so a last reply of one line is missing",
    },
    Miscount {
        harness: Harness::ClaudeCode,
        troubles: &[Trouble::HalfAnEmoji],
        instead: "a line with half a surrogate pair doesn't parse, so a reply of one line is missing",
    },
    Miscount {
        harness: Harness::ClaudeCode,
        troubles: &[Trouble::DecimalCounts],
        instead: "a count with a decimal point makes its line malformed, so no reply counts",
    },
    Miscount {
        harness: Harness::ClaudeCode,
        troubles: &[Trouble::ClockStepInHeadlessRun],
        instead: "a line dated before the queued prompt is taken for a fork's copy, so no reply counts",
    },
    Miscount {
        harness: Harness::ClaudeCode,
        troubles: &[Trouble::HeadlessFork, Trouble::ClockStep],
        instead: "a copy dated after the fork's queued prompt is taken for the fork's own, which gets the \
         original's calls when its file is read first",
    },
    Miscount {
        harness: Harness::ClaudeCode,
        troubles: &[Trouble::ForkedSubagent],
        instead: "its copies are taken for the fork's own, which gets the original's calls when its file is \
         read first",
    },
    Miscount {
        harness: Harness::ClaudeCode,
        troubles: &[Trouble::UnmarkedFork],
        instead: "its copies are taken for the fork's own, which gets the original's calls when its file is \
         read first",
    },
    Miscount {
        harness: Harness::ClaudeCode,
        troubles: &[Trouble::AbsurdCounts],
        instead: "counts up to 2^64 are summed",
    },
    Miscount {
        harness: Harness::ClaudeCode,
        troubles: &[Trouble::MissingRequestId],
        instead: "a reply that names no request writes no call",
    },
];

/// Whether scry is known to count sessions with `troubles` wrong: they hold all those of an entry of
/// [`MISCOUNTED`].
pub fn is_miscounted(harness: Harness, troubles: &[Trouble]) -> bool {
    MISCOUNTED.iter().any(|known| {
        known.harness == harness
            && known
                .troubles
                .iter()
                .all(|trouble| troubles.contains(trouble))
    })
}

/// One harness's files and every call in them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct History {
    /// What it holds beside ordinary sessions.
    pub troubles: Vec<Trouble>,
    /// The files, a session's before its subagents' and forks'.
    pub files: Vec<HistoryFile>,
    /// The calls that count, in the order they were made within each file.
    pub calls: Vec<Call>,
}

/// One session file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryFile {
    /// Its path under the harness's folder.
    pub path: PathBuf,
    /// What it holds.
    pub bytes: Vec<u8>,
}

/// One model call that counts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    /// The session it belongs to, as the harness names it; a subagent's calls are its own.
    pub session: String,
    /// What names the call in its lines: the request's id, else the reply's.
    pub id: String,
    /// The index in [`History::files`] of the file that holds it first-hand.
    pub file: usize,
    /// The line of that file which completes it, counted from 1.
    pub line: usize,
    /// When it was made, in milliseconds since the Unix epoch.
    pub at_ms: i64,
    /// The requests it was made of: one, or more when it asked an advisor.
    pub requests: Vec<Request>,
    /// The part of its output spent reasoning.
    pub reasoning: u64,
}

impl Call {
    /// What its requests add up to.
    pub fn tokens(&self) -> Tokens {
        self.requests.iter().map(|request| request.tokens).sum()
    }
}

/// One request to a model, each priced on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    /// The model that answered.
    pub model: Model,
    /// Its tokens.
    pub tokens: Tokens,
}

/// Token counts, each token in one of them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tokens {
    /// Input neither read from nor written to a cache.
    pub input_uncached: u64,
    /// Input read from a cache.
    pub cache_read: u64,
    /// Input written to a five-minute cache.
    pub cache_write_5m: u64,
    /// Input written to a one-hour cache.
    pub cache_write_1h: u64,
    /// Output, reasoning included.
    pub output: u64,
}

impl Tokens {
    /// The tokens of a request's input side.
    pub const fn prompt(&self) -> u64 {
        self.input_uncached + self.cache_read + self.cache_write_5m + self.cache_write_1h
    }
}

impl AddAssign for Tokens {
    /// Adds each count, stopping at the largest one 64 bits hold, which a reader that counts an
    /// absurd reply can reach.
    fn add_assign(&mut self, other: Self) {
        let add = |count: &mut u64, other: u64| *count = count.saturating_add(other);
        add(&mut self.input_uncached, other.input_uncached);
        add(&mut self.cache_read, other.cache_read);
        add(&mut self.cache_write_5m, other.cache_write_5m);
        add(&mut self.cache_write_1h, other.cache_write_1h);
        add(&mut self.output, other.output);
    }
}

impl Sum for Tokens {
    fn sum<I: Iterator<Item = Self>>(tokens: I) -> Self {
        tokens.fold(Self::default(), |mut sum, tokens| {
            sum += tokens;
            sum
        })
    }
}

/// What a session's calls add up to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    /// How many calls it made.
    pub calls: u64,
    /// Their tokens.
    pub tokens: Tokens,
    /// The part of their output spent reasoning.
    pub reasoning: u64,
    /// Their cost at the providers' list prices, in billionths of a dollar.
    pub cost_nano_usd: u64,
}

impl AddAssign for Totals {
    fn add_assign(&mut self, other: Self) {
        self.calls += other.calls;
        self.tokens += other.tokens;
        self.reasoning = self.reasoning.saturating_add(other.reasoning);
        self.cost_nano_usd = self.cost_nano_usd.saturating_add(other.cost_nano_usd);
    }
}

impl History {
    /// A history of `harness` with `troubles`, the same for the same `seed`, whose sessions share no
    /// id with another seed's.
    pub fn invent(harness: Harness, troubles: &[Trouble], seed: u64) -> Self {
        let mut random = Random::new(seed);
        let mut history = Self {
            troubles: troubles.to_vec(),
            ..Self::default()
        };
        match harness {
            Harness::ClaudeCode => claude_code::write(&mut history, &mut random, troubles),
        }
        history
    }

    /// A history of `harness` with some of the troubles scry counts right, which `seed` picks.
    pub fn mixed(harness: Harness, seed: u64) -> Self {
        let mut random = Random::new(!seed);
        let mut troubles = Vec::new();
        for trouble in Trouble::of(harness) {
            if random.below(2) == 0 {
                troubles.push(*trouble);
                if is_miscounted(harness, &troubles) {
                    troubles.pop();
                }
            }
        }
        Self::invent(harness, &troubles, seed)
    }

    /// What each session's calls add up to, by the session's own id.
    pub fn totals(&self) -> BTreeMap<&str, Totals> {
        let mut totals: BTreeMap<&str, Totals> = BTreeMap::new();
        for call in &self.calls {
            *totals.entry(&call.session).or_default() += Totals {
                calls: 1,
                tokens: call.tokens(),
                reasoning: call.reasoning,
                cost_nano_usd: call
                    .requests
                    .iter()
                    .map(|request| request.model.cost_nano_usd(&request.tokens))
                    .sum(),
            };
        }
        totals
    }

    /// Adds the file of `lines`, whose last one ends without a newline when `is_cut`, and its
    /// `calls`.
    fn push_file(&mut self, path: PathBuf, lines: &[Vec<u8>], is_cut: bool, calls: Vec<Call>) {
        let file = self.files.len();
        let mut bytes = lines.join(&b'\n');
        if !is_cut {
            bytes.push(b'\n');
        }
        self.files.push(HistoryFile { path, bytes });
        self.calls
            .extend(calls.into_iter().map(|call| Call { file, ..call }));
    }
}

/// A repeatable source of numbers (`SplitMix64`).
#[derive(Clone, Debug)]
pub struct Random(u64);

impl Random {
    /// The numbers of `seed`.
    pub const fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// The next number.
    pub const fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mixed = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^ (mixed >> 31)
    }

    /// A number below `end`, which is above 0.
    pub const fn below(&mut self, end: u64) -> u64 {
        self.next() % end
    }

    /// An index into a list of `len`, which isn't empty.
    pub fn index(&mut self, len: usize) -> usize {
        usize::try_from(self.below(len as u64)).expect("below a usize")
    }

    fn within(&mut self, range: Range<u64>) -> u64 {
        range.start + self.below(range.end - range.start)
    }

    /// When a history starts: within three hours of [`START_MS`].
    fn start_ms(&mut self) -> i64 {
        START_MS + i64::try_from(self.below(3 * 60)).expect("minutes") * 60 * SECOND_MS
    }

    /// How long a harness takes to its next line.
    fn pause_ms(&mut self) -> i64 {
        i64::try_from(self.within(1_100..9_000)).expect("a few seconds")
    }

    /// A `UUIDv7` made at `at_ms`, whose text sorts by that time.
    fn uuid(&mut self, at_ms: i64) -> String {
        let (high, low) = (self.next(), self.next());
        format!(
            "{:08x}-{:04x}-7{:03x}-{:04x}-{:012x}",
            at_ms >> 16,
            at_ms & 0xffff,
            high & 0xfff,
            0x8000 | (high >> 50),
            low & 0xffff_ffff_ffff,
        )
    }
}

/// How a file writes its counts.
type Written = fn(u64) -> Value;

/// Counts as harnesses write them.
fn whole(count: u64) -> Value {
    json!(count)
}

/// Counts with a decimal point.
#[expect(
    clippy::cast_precision_loss,
    reason = "the generator's counts are far below 2^53"
)]
fn decimal(count: u64) -> Value {
    json!(count as f64)
}

/// Counts that are no count: below zero, past what 64 bits hold, and far past any model's limit
/// with and without an exponent.
fn absurd_counts() -> [Value; 4] {
    [
        json!(-5),
        json!(9_000_000_000_000_000_u64),
        json!(u64::MAX),
        json!(1e300),
    ]
}

/// 2026-08-20T09:00:00Z, in milliseconds since the Unix epoch.
const START_MS: i64 = 1_787_216_400_000;
const SECOND_MS: i64 = 1_000;
const HOUR_MS: i64 = 3_600 * SECOND_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

/// `at_ms` as a harness writes a time (`2026-08-20T09:00:00.000Z`).
fn timestamp(at_ms: i64) -> String {
    DateTime::from_timestamp_millis(at_ms)
        .expect("the histories' clock is in range")
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}
