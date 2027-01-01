//! What sessions add up to, known without scry's readers.
//!
//! An invented history ([`History`]) is a set of session files written as Claude Code and Codex
//! write them: the generator picks each call's numbers first and then writes the lines the harness
//! would write for them, so no total in it was ever counted by a reader. [`CountedFiles`] counts
//! the files a harness really wrote, and [`Comparison`] says where scry's count parts from it. The crate
//! depends on no other crate of the workspace, so a mistake in scry's readers can't repeat itself
//! here.

mod claude_code;
mod codex;
mod count;
mod price;

use std::collections::BTreeMap;
use std::fmt;
use std::iter::Sum;
use std::ops::{AddAssign, Range};
use std::path::PathBuf;

use chrono::{DateTime, SecondsFormat};
use serde_json::{Value, json};

pub use count::{Comparison, CountedCall, CountedFiles, ParseStoredCallError, Parting, StoredCall};
pub use price::Model;

/// A harness whose files the crate writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Harness {
    /// Claude Code's transcripts, under its config folder.
    ClaudeCode,
    /// Codex's rollouts, under its home folder.
    Codex,
}

impl Harness {
    /// Both harnesses.
    pub const ALL: [Self; 2] = [Self::ClaudeCode, Self::Codex];

    /// The harness's name, as scry's streams spell it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
        }
    }
}

/// What a history holds beside ordinary sessions, whose replies are written over several lines that
/// each repeat their counts, read and write the cache, and reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// A subagent with a file of its own.
    Subagent,
    /// A subagent whose file starts with a copy of the conversation that started it: Claude Code's
    /// fork of another subagent, whose copies name the fork and don't say that they are copies, or
    /// Codex's of a thread, with the thread's running totals where those are copied too.
    ForkedSubagent,
    /// The session goes on a day later in the same file, under a newer version.
    Resume,
    /// Another session goes on from this one: its file starts with copies of this one's lines, or
    /// only says where it left them when Codex numbers a thread's lines.
    Fork,
    /// A fork by `claude -p --resume <id> --fork-session`, whose copies don't say that they are.
    HeadlessFork,
    /// A fork that lost the lines which part its copies from its own: a headless run's queued prompt,
    /// or a rollout's own settings and its first turn's start. Each reply still names the session
    /// that asked for it.
    UnmarkedFork,
    /// An interactive fork whose copies name neither the original line nor the requesting session.
    InteractiveForkWithoutRequester,
    /// A fork that lost its first line, the one that says whose lines it copies.
    ForkWithoutFirstLine,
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
    /// emoji. Codex writes UTF-8, so there a line stops inside the emoji's bytes and the next
    /// run's first line follows on the same line.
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
    /// A rollout of 0.130.0, whose only counts are running totals, repeated for each new rate
    /// limit.
    OlderRelease,
    /// A rollout of a release that writes a usage record for each reply, without the records: its
    /// running totals hold every count.
    MissingUsageRecords,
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
                Self::InteractiveForkWithoutRequester,
            ],
            Harness::Codex => &[
                Self::Subagent,
                Self::ForkedSubagent,
                Self::Resume,
                Self::Fork,
                Self::UnmarkedFork,
                Self::ForkWithoutFirstLine,
                Self::ModelChange,
                Self::CutLastLine,
                Self::MissingFinalNewline,
                Self::HalfAnEmoji,
                Self::DecimalCounts,
                Self::ClockStep,
                Self::AbsurdCounts,
                Self::OlderRelease,
                Self::MissingUsageRecords,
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
    /// The nightly example's exact differences, manifest/observed. Sessions and calls are
    /// numbered from one in manifest order. A missing call has multiplicity 1/0.
    pub differences: &'static str,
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
        differences: "call 4 1/0",
        instead: "a line without its newline waits for more, so a last reply of one line is missing",
    },
    Miscount {
        harness: Harness::ClaudeCode,
        troubles: &[Trouble::HalfAnEmoji],
        differences: "call 4 1/0",
        instead: "a line with half a surrogate pair doesn't parse, so a reply of one line is missing",
    },
    Miscount {
        harness: Harness::ClaudeCode,
        troubles: &[Trouble::DecimalCounts],
        differences: "call 1 1/0, call 2 1/0, call 3 1/0",
        instead: "a count with a decimal point makes its line malformed, so no reply counts",
    },
    Miscount {
        harness: Harness::ClaudeCode,
        troubles: &[Trouble::ClockStepInHeadlessRun],
        differences: "session 2 1/0, call 1 1/0, call 2 1/0, call 3 1/0",
        instead: "a line dated before the queued prompt is taken for a fork's copy, so the session and its replies are missing",
    },
    Miscount {
        harness: Harness::ClaudeCode,
        troubles: &[Trouble::InteractiveForkWithoutRequester],
        differences: "call 1 owner 2/3, call 2 owner 2/3, call 3 owner 2/3",
        instead: "in 2.1.302, 2.1.310, 2.1.316, 2.1.319 and 2.1.325 the copies name no requesting \
         session. In one scan the first file gets the call. Separate scans can count it twice",
    },
    Miscount {
        harness: Harness::ClaudeCode,
        troubles: &[Trouble::ForkedSubagent],
        differences: "call 4 owner 3/4, call 5 owner 3/4, call 6 owner 3/4, call 7 owner \
            3/4",
        instead: "its copies are taken for the fork's own, which gets the original's calls when its file is \
         read first",
    },
    Miscount {
        harness: Harness::ClaudeCode,
        troubles: &[Trouble::AbsurdCounts],
        differences: "req_000056e4398a98f8a0fd in session 2 calls 0/1 input 0/9000000000000000 nanoUSD \
            0/18446744073709551615 output 0/2885 read 0/7272 reasoning 0/1571 write1h 0/3420 write5m \
            0/2896, req_0000ee8c2baf6343e5c3 in session 2 calls 0/1 input 0/1245 nanoUSD \
            0/18446744073709551615 output 0/523 read 0/18446744073709551615 reasoning 0/29 write1h \
            0/2286 write5m 0/2391",
        instead: "counts up to 2^64 are summed",
    },
    Miscount {
        harness: Harness::ClaudeCode,
        troubles: &[Trouble::MissingRequestId],
        differences: "call 4 1/0",
        instead: "a reply that names no request writes no call",
    },
    Miscount {
        harness: Harness::Codex,
        troubles: &[Trouble::MissingFinalNewline],
        differences: "call 3 1/0",
        instead: "a line without its newline waits for more, so the last reply is missing",
    },
    Miscount {
        harness: Harness::Codex,
        troubles: &[Trouble::DecimalCounts],
        differences: "call 1 1/0, call 2 1/0, call 3 1/0",
        instead: "a count with a decimal point makes its line malformed, so no reply counts",
    },
    Miscount {
        harness: Harness::Codex,
        troubles: &[Trouble::UnmarkedFork],
        differences: "call 4 1/0, call 5 1/0",
        instead: "every line counts as a copy until one of the lost ones, so the fork's own replies are \
         missing",
    },
    Miscount {
        harness: Harness::Codex,
        troubles: &[Trouble::OlderRelease, Trouble::Fork, Trouble::ClockStep],
        differences: "28601 in session 1 calls 0/1 input 0/544 nanoUSD 0/71901250 output 0/466 read 0/20390 \
            reasoning 0/433 write5m 0/7201, 55874 in session 1 calls 0/1 input 0/555 nanoUSD \
            0/43771000 output 0/724 read 0/24902 reasoning 0/25 write5m 0/1092, 76404 in session 1 \
            calls 0/1 input 0/250 nanoUSD 0/91389250 output 0/1180 read 0/11241 reasoning 0/338 \
            write5m 0/7859, 90749 in session 1 calls 0/1 input 0/730 nanoUSD 0/113336250 output \
            0/3097 read 0/8515 reasoning 0/1095 write5m 0/2003",
        instead: "a copied turn whose id is newer than the fork's ends the copy, so the fork counts the \
         original's later calls again",
    },
    Miscount {
        harness: Harness::Codex,
        troubles: &[Trouble::ForkWithoutFirstLine],
        differences: "session 3 1/0, call 1 nanoUSD 148630250/113476200, call 2 nanoUSD 91389250/68391400, \
            call 3 nanoUSD 113336250/78281000",
        instead: "the fork has no session row and its copies count as its own lines: the original's calls get the fork's day and its \
         prices when its file is read first, and count again where only running totals tell them",
    },
    Miscount {
        harness: Harness::Codex,
        troubles: &[Trouble::AbsurdCounts],
        differences: "resp_000055f070ab1cbbf170 in session 1 calls 0/1 nanoUSD 0/4500000000063780000 output \
            0/2126 read 0/9000000000000000 reasoning 0/1617, resp_0000db0215941d86a66f in session 1 \
            calls 0/1 input 0/1011 nanoUSD 0/18446744073709551615 output 0/18446744073709551615 read \
            0/37810 reasoning 0/320 write5m 0/513",
        instead: "counts up to 2^64 are summed",
    },
    Miscount {
        harness: Harness::Codex,
        troubles: &[Trouble::MissingUsageRecords],
        differences: "call 1 1/0, call 2 1/0, call 3 1/0",
        instead: "the running totals of a release that writes usage records are never read",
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
    /// What names the call in its lines: the request's id, else the reply's, or for a rollout
    /// without usage records the running total after it.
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
    /// Input written to a five-minute cache, or to Codex's, whose lifetime it doesn't name.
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

impl fmt::Display for Tokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            input_uncached,
            cache_read,
            cache_write_5m,
            cache_write_1h,
            output,
        } = self;
        write!(
            f,
            "input {input_uncached}, cache read {cache_read}, cache write {cache_write_5m} for 5 \
             minutes and {cache_write_1h} for an hour, output {output}"
        )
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

impl fmt::Display for Totals {
    /// The counts, without the cost.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            calls,
            tokens,
            reasoning,
            cost_nano_usd: _,
        } = self;
        write!(f, "{calls} calls, {tokens}, reasoning {reasoning}")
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
            Harness::Codex => codex::write(&mut history, &mut random, troubles),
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
                    .map(|request| request.model.cost_nano_usd(&request.tokens, call.at_ms))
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

    /// How long a harness takes to its next line, over the second that ends a 0.130.0 fork's copy.
    fn pause_ms(&mut self) -> i64 {
        i64::try_from(self.within(1_100..9_000)).expect("a few seconds")
    }

    /// A `UUIDv7` made at `at_ms`, whose text sorts by that time; Codex names threads and turns with
    /// them, and a reader of Claude Code's ids can't tell.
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

/// Counts as both harnesses write them.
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

/// 2026-08-20T09:00:00Z, in milliseconds since the Unix epoch. A session resumed a day later goes on
/// at another price for one of the models.
const START_MS: i64 = 1_787_216_400_000;
const SECOND_MS: i64 = 1_000;
const HOUR_MS: i64 = 3_600 * SECOND_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

/// `at_ms` as both harnesses write a time (`2026-08-20T09:00:00.000Z`).
fn timestamp(at_ms: i64) -> String {
    DateTime::from_timestamp_millis(at_ms)
        .expect("the histories' clock is in range")
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}
