//! The linking stage: startup checks, one cursor loop per linker, core table and pass that queues
//! units, and one settle loop per linker that links settled units. Beside the harnesses' and
//! connectors' linkers run core's own consumers: `core.call_lines`, `core.session_facts` and
//! `core.session_steps`, which store each settled session's call lines, facts and timeline steps,
//! and `core.slow_thresholds`, whose units are UTC days and which stores each queued day's slow
//! thresholds.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::ops::RangeInclusive;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use scry_feature_sessions::{
    SESSION_FACTS_READS, session_facts_insert_sql, session_roots, stale_session_facts_sql,
};
use scry_pipeline::envelope::OVERSIZED;
use scry_pipeline::{
    FileLine, LinkInput, Linker, RawLines, RawRecord, RawSignal, Related, SessionLines,
};
use scry_query::{
    CALL_LINES_CONSUMER, CALL_LINES_READS, CALL_LINES_VERSION, SAMPLE_REACH_DAYS,
    SESSION_STEPS_CONSUMER, SESSION_STEPS_READS, SESSION_STEPS_VERSION, SESSIONS_PARAM_SQL,
    SLOW_THRESHOLD_WINDOW_DAYS, SLOW_THRESHOLDS_CONSUMER, SLOW_THRESHOLDS_VERSION,
    call_lines_insert_sql, has_calls_sql, kept_call_lines_insert_sql, session_steps_insert_sql,
    stale_session_steps_sql,
};
use scry_schema::{
    CLAUDE_CODE_SESSION_TOKENS_METRIC, CLAUDE_CODE_WORKFLOW_RUN_ID_ATTRIBUTE, CoreRow, CoreTable,
    EventId, ExtId, HarnessKind, Link, LinkerId, MarkKind, MessageRole, MessageRow, RawRef,
    RawTable, SESSION_FACTS_CONSUMER, SESSION_FACTS_VERSION, SessionId, StreamName, TenantId,
    TraceId, TurnId, UncountedReason, Unit, UnitKind,
};
use scry_store::server::purge::PurgedTable;
use scry_store::{
    BackfillStart, BlockRange, ClickHouse, ClickHouseError, CursorKey, CursorPass, DayEntry,
    Enqueue, FileRange, LockedCursor, LockedLinkerCursor, Plan, Postgres, PostgresError,
    QueueEntry, RAW_READ_BUDGET_BYTES, RawPosition, ReadTimes, SessionInputs, SessionRule,
    SettleRule, SlowThresholdDays, SourceTable, StoreSessionsError,
};
use thiserror::Error;
use tokio::sync::broadcast;
use tokio_util::task::AbortOnDropHandle;
use tracing::{Instrument as _, Span, debug, info_span};

use crate::failures::SettleLoop;
use crate::heads::CachedHeads;
use crate::live::{LiveEvent, SessionChange, SessionPart};
use crate::repeat::{LinkUnitError, PassError, Progress, StoreDaysError};
use crate::{NewerLinker, ServerConfig, ServerError, Stores};

/// How much a link rule's unit reads before it reads as over bound: related messages per
/// session, and raw bytes over the whole unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReadBounds {
    /// The most related messages one session's context holds
    /// ([`Related::MessagesSinceLastAssistant`]).
    pub(crate) messages_max: u64,
    /// The most bytes of records the unit's raw lines stream ([`Linker::raw_line_streams`]).
    pub(crate) raw_bytes_max: usize,
}

impl ReadBounds {
    /// The bounds the loop links by. The message bound holds for each session's context, and the
    /// byte bound for a turn's whole read: every session of its tree for a linker that
    /// [links a turn in every session](Linker::links_turn_in_every_session). A turn past either
    /// has every session's lines over bound.
    ///
    /// A run of user lines still open at a turn's start is a few tool results, attachments and
    /// notices of about 1.5 KiB each, so 1,000 messages bound the read near 1.5 MiB. The largest
    /// turn measured, a parent's read with its subagents' files, came to about 55 MB, so the scan
    /// passes' 128 MiB leaves room twice over for a tree and caps a pathological turn's memory.
    pub(crate) const LOOP: Self = Self {
        messages_max: 1000,
        raw_bytes_max: RAW_READ_BUDGET_BYTES,
    };
}

/// One session's messages a unit's raw lines are read for, and where in its file they run.
#[derive(Default)]
struct FileMessages<'a> {
    /// Its messages of the unit and its related messages.
    messages: Vec<&'a MessageRow>,
    /// The offset of its related `assistant` message, where the range begins; `None` when it has
    /// none, and the range begins at the file's start.
    assistant_offset: Option<u64>,
    /// When it has no related `assistant` message, the earliest raw record of its session's row,
    /// which bounds the range's blocks and read times from the file's start
    /// ([`ClickHouse::read_session_first_records`]); `None` when it has none.
    session_record: Option<RawRef>,
    /// Its messages of the unit; `None` when it has none.
    own: Option<OwnMessages<'a>>,
}

/// A session's messages of the unit, where its range ends.
#[derive(Clone, Copy)]
struct OwnMessages<'a> {
    /// The message at the least offset, which a fallback's mark is on.
    first: &'a MessageRow,
    /// The offset of the last message, where the range ends.
    last_offset: u64,
}

impl<'a> FileMessages<'a> {
    /// Takes in `message`, of the unit, at `offset` in the file.
    fn add_own(&mut self, message: &'a MessageRow, offset: u64) {
        self.own = Some(match self.own {
            None => OwnMessages {
                first: message,
                last_offset: offset,
            },
            Some(own) => OwnMessages {
                first: if own.first.source_offset > Some(offset) {
                    message
                } else {
                    own.first
                },
                last_offset: own.last_offset.max(offset),
            },
        });
    }

    /// The positions of the messages' records, sorted and distinct: the records the read's paths
    /// come from.
    fn positions(&self) -> Vec<RawPosition> {
        let mut positions: Vec<RawPosition> = self
            .messages
            .iter()
            .map(|message| RawPosition::from(message.header.raw_ref))
            .collect();
        positions.sort_unstable();
        positions.dedup();
        positions
    }

    /// The positions of the messages in the earliest and latest block and at the least and
    /// greatest offset, of the first own message and of the session row's record, sorted and
    /// distinct: the records the read-time window comes from, a few whatever the range's length.
    fn ends(&self) -> Vec<RawPosition> {
        let position = |message: &&MessageRow| RawPosition::from(message.header.raw_ref);
        let by_offset = |message: &&&MessageRow| message.source_offset;
        let mut ends: Vec<RawPosition> = [
            self.messages.iter().min_by_key(|message| position(message)),
            self.messages.iter().max_by_key(|message| position(message)),
            self.messages.iter().min_by_key(by_offset),
            self.messages.iter().max_by_key(by_offset),
            self.own.as_ref().map(|own| &own.first),
        ]
        .into_iter()
        .flatten()
        .map(position)
        .chain(self.session_record.map(RawPosition::from))
        .collect();
        ends.sort_unstable();
        ends.dedup();
        ends
    }

    /// `session`'s lines in `records`, a message's own record kept at its offset over an earlier
    /// copy. A line captured twice can write its row from the later record: a fork's line can share
    /// its `event_id` with the original's, whose row then stands for the first copy when one pass
    /// reads both sessions, and not for the next copy read without the original.
    fn lines(&self, session: SessionId, mut records: Vec<RawRecord>) -> SessionLines {
        let named: BTreeSet<RawRef> = self
            .messages
            .iter()
            .map(|message| message.header.raw_ref)
            .collect();
        let is_named = |record: &RawRecord| named.contains(&record.raw_ref());
        let offsets: BTreeSet<Option<u64>> = records
            .iter()
            .filter(|record| is_named(record))
            .map(RawRecord::file_offset)
            .collect();
        records.retain(|record| is_named(record) || !offsets.contains(&record.file_offset()));
        SessionLines::new(session, records)
    }

    /// A message whose line `lines` lack or keep from another record, if any, so a record no
    /// message names, such as another host's line at the same path and offset, never stands in
    /// for one. A message stored twice, from a line captured twice, needs one of its records kept.
    fn unkept_message(&self, lines: &SessionLines) -> Option<&MessageRow> {
        let is_kept = |message: &MessageRow| {
            line_at(lines, message)
                .is_some_and(|line| line.record().raw_ref() == message.header.raw_ref)
        };
        let kept: BTreeSet<EventId> = self
            .messages
            .iter()
            .filter(|message| is_kept(message))
            .map(|message| message.header.event_id)
            .collect();
        self.messages
            .iter()
            .find(|message| !kept.contains(&message.header.event_id))
            .copied()
    }

    /// Why `lines`, a read-time window's lines of the session's range through offset `end`,
    /// can't stand for it, if they can't. A message whose own record isn't the one kept at its
    /// offset ([`Self::unkept_message`]) gives [`WindowGap::RecordMismatch`] when the lines hold
    /// every byte of the range and one at its offset, and [`WindowGap::NotContiguous`] otherwise;
    /// with every message's record kept, the gap is [`check_contiguous`]'s.
    fn window_gap(&self, lines: &SessionLines, end: u64) -> Option<WindowGap> {
        // A range from the file's start is checked from its first line read: the lines before
        // it write no row, so they can't be lines the reader shows. A tail hash is a content
        // hash, and the reader resolves one only to a run whole up to its line, so a missing
        // opening line can only leave a run's hash unmatched, never show the wrong lines.
        let start = match self.assistant_offset {
            Some(first) => first,
            None => lines.lines().first().map_or(0, FileLine::file_offset),
        };
        let contiguous = check_contiguous(lines.lines(), &(start..=end));
        let Some(message) = self.unkept_message(lines) else {
            return contiguous.err();
        };
        Some(if contiguous.is_ok() && line_at(lines, message).is_some() {
            WindowGap::RecordMismatch
        } else {
            WindowGap::NotContiguous
        })
    }

    /// The blocks the messages and the session row's record span, which hold every line between
    /// them when the file's lines landed in file order. Block order is arrival order, so a line
    /// that landed outside them is missed, which can only leave a run's hash unmatched.
    fn blocks(&self) -> BlockRange {
        let blocks = self
            .messages
            .iter()
            .map(|message| message.header.raw_ref.block)
            .chain(self.session_record.map(|record| record.block));
        let (lo, hi) = (blocks.clone().min(), blocks.max());
        BlockRange::new(lo.unwrap_or(0), hi.unwrap_or(0))
            .expect("the least block is at most the greatest")
    }
}

/// The line of `lines` at `message`'s offset in its file, if any.
fn line_at<'l>(lines: &'l SessionLines, message: &MessageRow) -> Option<&'l FileLine> {
    let lines = lines.lines();
    let at = lines
        .binary_search_by_key(&message.source_offset, |line| Some(line.file_offset()))
        .ok()?;
    lines.get(at)
}

/// One session's lines a unit reads ([`LinkConsumer::read_range_lines`]).
struct RangeLines {
    /// The lines.
    lines: SessionLines,
    /// Why the lines its read-time window returned didn't stand, when they were read again
    /// without it.
    gap: Option<WindowGap>,
    /// About how many bytes the read that returned `lines` streamed.
    streamed_bytes: usize,
}

/// A unit's raw lines and the marks of the sessions read again without their read-time window
/// ([`LinkConsumer::read_raw_lines`]).
#[derive(Default)]
struct RawLinesRead {
    /// Each session's lines.
    lines: Vec<SessionLines>,
    /// A mark of why on each session read again.
    marks: Vec<Link>,
}

/// Why the lines a read-time window returned can't stand for their range, so the range is read
/// again without it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowGap {
    /// A byte of the range has no line, or a message's own record isn't kept in lines that fail
    /// [`check_contiguous`] or hold no line at its offset.
    NotContiguous,
    /// A line's length in its file isn't known from its stored record.
    LengthUnknown,
    /// The lines hold every byte of the range, but the record kept at a message's offset isn't
    /// the message's own.
    RecordMismatch,
}

impl WindowGap {
    /// The mark the loop leaves on the session's first line of the unit.
    const fn mark(self) -> MarkKind {
        match self {
            Self::NotContiguous => MarkKind::RawLinesNotContiguous,
            Self::LengthUnknown => MarkKind::RawLinesLengthUnknown,
            Self::RecordMismatch => MarkKind::RawLineRecordMismatch,
        }
    }
}

/// Whether `lines`, a file's lines in order, hold every line of `range`: the first starts at its
/// start, the last at its end, and each ends where the next starts.
///
/// A line's length is known only when its body is a JSON object: the agent sends a line's bytes
/// unchanged without its newline, so such a body is the line, while raw stores a line that isn't
/// UTF-8 base64-encoded, which never holds a `{`, and an oversized line as an empty placeholder
/// (`scry.oversized`). So the check holds for JSONL file streams, and a line of any other stream
/// fails it as [`WindowGap::LengthUnknown`] and is read without the window. A blank line, which
/// the agent never sends, fails it as [`WindowGap::NotContiguous`].
fn check_contiguous(lines: &[FileLine], range: &RangeInclusive<u64>) -> Result<(), WindowGap> {
    let mut next = *range.start();
    for line in lines {
        let RawSignal::Log(log) = &line.record().signal else {
            return Err(WindowGap::LengthUnknown);
        };
        if line.file_offset() != next {
            return Err(WindowGap::NotContiguous);
        }
        if log.attributes.contains_key(OVERSIZED) || !log.body.starts_with('{') {
            return Err(WindowGap::LengthUnknown);
        }
        let length = u64::try_from(log.body.len()).expect("a line's length fits in u64");
        next += length + 1;
    }
    match lines.last() {
        Some(last) if last.file_offset() == *range.end() => Ok(()),
        _ => Err(WindowGap::NotContiguous),
    }
}

/// The `core.call_lines` consumer's id.
pub(crate) static CALL_LINES_ID: LazyLock<LinkerId> =
    LazyLock::new(|| CALL_LINES_CONSUMER.parse().expect("a valid linker id"));

/// The `core.session_facts` consumer's id.
pub(crate) static SESSION_FACTS_ID: LazyLock<LinkerId> =
    LazyLock::new(|| SESSION_FACTS_CONSUMER.parse().expect("a valid linker id"));

/// The `core.session_steps` consumer's id.
pub(crate) static SESSION_STEPS_ID: LazyLock<LinkerId> =
    LazyLock::new(|| SESSION_STEPS_CONSUMER.parse().expect("a valid linker id"));

/// The `core.slow_thresholds` consumer's id.
pub(crate) static SLOW_THRESHOLDS_ID: LazyLock<LinkerId> =
    LazyLock::new(|| SLOW_THRESHOLDS_CONSUMER.parse().expect("a valid linker id"));

/// The ids of core's consumers ([`LinkConsumer::core`]), whose ended entries don't hold back the
/// session facts' or steps' ([`SessionInputs::exempt`]); the call lines' due entries still do.
static CORE_CONSUMER_IDS: LazyLock<Box<[LinkerId]>> = LazyLock::new(|| {
    LinkConsumer::core()
        .iter()
        .map(|consumer| consumer.id().clone())
        .collect()
});

/// The most days one slow thresholds pass stores, and the span under which one statement's days
/// lie ([`month_runs`]): a month, whose statement peaks at about 105 MiB, so a full recompute
/// runs in month-sized statements.
const DAYS_PER_PASS: usize = 31;

/// How recent a session's first model call is when it settles the session's call lines at once.
const LIVE_CALL: TimeDelta = TimeDelta::minutes(5);

/// How the call lines are stored: they keep each batch apart by generation, and no bulk stores
/// them at startup, since their readers fall back to nothing worse than an older batch.
static CALL_LINES_STORAGE: SessionStorage = SessionStorage {
    sql: LazyLock::new(|| call_lines_insert_sql(SESSIONS_PARAM_SQL)),
    source: Some(LazyLock::new(|| has_calls_sql(SESSIONS_PARAM_SQL))),
    superseded: Some(PurgedTable::CallLine),
    bulk: None,
};

/// How the call lines of a session about to be deleted are stored when its usage stays: as
/// [`CALL_LINES_STORAGE`] does, each marked as kept.
static KEPT_CALL_LINES_STORAGE: SessionStorage = SessionStorage {
    sql: LazyLock::new(|| kept_call_lines_insert_sql(SESSIONS_PARAM_SQL)),
    source: Some(LazyLock::new(|| has_calls_sql(SESSIONS_PARAM_SQL))),
    superseded: Some(PurgedTable::CallLine),
    bulk: None,
};

/// How the session facts are stored: one row per session, which a merge replaces by generation,
/// and in bulk, at startup and after a price edit, 400 sessions a statement, since 480 peaked at
/// 162 MiB.
pub(crate) static SESSION_FACTS_STORAGE: SessionStorage = SessionStorage {
    sql: LazyLock::new(|| session_facts_insert_sql(SESSIONS_PARAM_SQL)),
    source: None,
    superseded: None,
    bulk: Some(SessionBulk {
        sessions_per_statement: 400,
        stale: Some(&STALE_SESSION_FACTS_SQL),
        // The facts are one row per session row or Codex billing facet, the sessions the bulk
        // lists, so a new version's backfill would only store them again.
        backfill: BackfillStart::Finished,
    }),
};

/// The stored session facts priced at another price catalog than the dictionaries hold now, which
/// the startup's bulk and the re-price store again.
static STALE_SESSION_FACTS_SQL: LazyLock<String> = LazyLock::new(stale_session_facts_sql);

/// How the session steps are stored: each batch apart by generation, and in bulk, at startup and
/// after a price edit, 50 sessions a statement. The re-price runs beside the loops and the
/// API, so a statement stays well inside the server's 3 GiB cap: 100 sessions a statement
/// passed 381 MiB once the context cost was priced, and 50 peaked at 133 MiB, at about 12 s of
/// server time per 1,000 sessions.
static SESSION_STEPS_STORAGE: SessionStorage = SessionStorage {
    sql: LazyLock::new(|| session_steps_insert_sql(SESSIONS_PARAM_SQL)),
    source: None,
    superseded: Some(PurgedTable::SessionStep),
    bulk: Some(SessionBulk {
        sessions_per_statement: 50,
        stale: Some(&STALE_SESSION_STEPS_SQL),
        // Steps come from turns, calls and tools, which a session with no session row has too,
        // and the bulk lists only sessions with one.
        backfill: BackfillStart::TableStart,
    }),
};

/// The stored session steps whose context costs were priced at another price catalog than the
/// dictionaries hold now, which the startup's bulk and the re-price store again.
static STALE_SESSION_STEPS_SQL: LazyLock<String> = LazyLock::new(stale_session_steps_sql);

/// How far either side of a quota sample's fetch a call can lie whose billing kind the sample
/// decides: as one of the two samples around the call, or as a fast call's subscription.
const SAMPLE_REACH: TimeDelta = TimeDelta::days(SAMPLE_REACH_DAYS);

/// The most entries one call lines, session facts or session steps settle pass takes, stored by
/// one statement per tenant and one per session a failed statement isolated, each under its own
/// hold of the settle passes' lock, which a replay or purge step waits for; the rest wait for the
/// next pass. Up to a quarter of the places go to recently updated live sessions. The rest
/// go to the oldest due entries, so a busy session cannot starve the backlog. A failure
/// postpones the entry behind those that waited longer.
pub(crate) const SESSIONS_PER_PASS: usize = 50;

/// One consumer of the link queue, and what it does with a settled unit.
pub(crate) enum LinkConsumer {
    /// Links it with a harness's or connector's linker, which queues only rows its owner wrote.
    Linker {
        linker: Arc<dyn Linker>,
        owner: ExtId,
    },
    /// Core's `core.call_lines` consumer: stores the session's call lines, from every harness's
    /// rows.
    CallLines(SessionConsumer),
    /// Core's `core.session_facts` consumer: stores the session's facts, from every harness's
    /// rows.
    SessionFacts(SessionConsumer),
    /// Core's `core.session_steps` consumer: stores the session's timeline steps, from every
    /// harness's rows.
    SessionSteps(SessionConsumer),
    /// Core's `core.slow_thresholds` consumer: stores a UTC day's slow thresholds from the stored
    /// call lines and steps, whose batches queue the days they change.
    SlowThresholds(SlowThresholdsConsumer),
}

impl LinkConsumer {
    /// Core's consumers, which store what harnesses' rows hold, with no session isolated yet.
    pub(crate) fn core() -> [Self; 4] {
        [
            Self::call_lines(),
            Self::session_facts(),
            Self::session_steps(),
            Self::slow_thresholds(),
        ]
    }

    /// The consumer, telling `live` which sessions it stores when it stores a part of a session
    /// its page reads.
    pub(crate) fn with_live(mut self, live: &broadcast::Sender<LiveEvent>) -> Self {
        if let Self::CallLines(consumer)
        | Self::SessionFacts(consumer)
        | Self::SessionSteps(consumer) = &mut self
        {
            consumer.live = Some(live.clone());
        }
        self
    }

    /// Notify the counter after a batch changes billing or repository membership.
    pub(crate) fn with_counters(mut self, counters: &crate::counter::Counters) -> Self {
        if let Self::CallLines(consumer) | Self::SessionFacts(consumer) = &mut self {
            consumer.counters = counters.clone();
        }
        self
    }

    /// Core's `core.call_lines` consumer, with no session isolated yet.
    pub(crate) fn call_lines() -> Self {
        Self::CallLines(SessionConsumer::new(&CALL_LINES_STORAGE))
    }

    /// Core's `core.session_facts` consumer, with no session isolated yet.
    pub(crate) fn session_facts() -> Self {
        Self::SessionFacts(SessionConsumer::new(&SESSION_FACTS_STORAGE))
    }

    /// Core's `core.session_steps` consumer, with no session isolated yet.
    pub(crate) fn session_steps() -> Self {
        Self::SessionSteps(SessionConsumer::new(&SESSION_STEPS_STORAGE))
    }

    /// Core's `core.slow_thresholds` consumer, with no day queued every day yet.
    pub(crate) fn slow_thresholds() -> Self {
        Self::SlowThresholds(SlowThresholdsConsumer::default())
    }

    pub(crate) fn id(&self) -> &LinkerId {
        match self {
            Self::Linker { linker, .. } => linker.id(),
            Self::CallLines(_) => &CALL_LINES_ID,
            Self::SessionFacts(_) => &SESSION_FACTS_ID,
            Self::SessionSteps(_) => &SESSION_STEPS_ID,
            Self::SlowThresholds(_) => &SLOW_THRESHOLDS_ID,
        }
    }

    pub(crate) fn version(&self) -> u32 {
        match self {
            Self::Linker { linker, .. } => linker.version(),
            Self::CallLines(_) => CALL_LINES_VERSION,
            Self::SessionFacts(_) => SESSION_FACTS_VERSION,
            Self::SessionSteps(_) => SESSION_STEPS_VERSION,
            Self::SlowThresholds(_) => SLOW_THRESHOLDS_VERSION,
        }
    }

    /// The kind of unit a core row queues for the consumer; none for the slow thresholds, whose
    /// units are days that stored batches queue, never a row.
    fn unit(&self) -> Option<UnitKind> {
        match self {
            Self::Linker { linker, .. } => Some(linker.unit()),
            Self::CallLines(_) | Self::SessionFacts(_) | Self::SessionSteps(_) => {
                Some(UnitKind::Session)
            }
            Self::SlowThresholds(_) => None,
        }
    }

    fn reads(&self) -> &[CoreTable] {
        match self {
            Self::Linker { linker, .. } => linker.reads(),
            Self::CallLines(_) => {
                // The scalar lookup of missing subagents runs before the main query. A tool
                // result can arrive after the running total that includes the agent's calls.
                static READS: LazyLock<Vec<CoreTable>> = LazyLock::new(|| {
                    CALL_LINES_READS
                        .into_iter()
                        .chain([CoreTable::ToolCallEnd])
                        .collect()
                });
                &READS
            }
            Self::SessionFacts(_) => &SESSION_FACTS_READS,
            Self::SessionSteps(_) => &SESSION_STEPS_READS,
            Self::SlowThresholds(_) => &[],
        }
    }

    /// How the consumer stores each settled session's rows; none for a linker.
    pub(crate) const fn storage(&self) -> Option<&'static SessionStorage> {
        match self {
            Self::Linker { .. } | Self::SlowThresholds(_) => None,
            Self::CallLines(consumer)
            | Self::SessionFacts(consumer)
            | Self::SessionSteps(consumer) => Some(consumer.storage),
        }
    }

    /// Where a new version's backfill cursors start: finished for a consumer whose startup bulk
    /// stores every session they would queue ([`SessionBulk::backfill`]), else at the tables'
    /// start.
    fn backfill_start(&self) -> BackfillStart {
        self.storage()
            .and_then(|storage| storage.bulk.as_ref())
            .map_or(BackfillStart::TableStart, |bulk| bulk.backfill)
    }

    /// Whether the consumer's stored rows can go stale beside the queue, as rows priced at another
    /// price catalog than the dictionaries hold, so its bulk lists them to store again.
    pub(crate) fn can_go_stale(&self) -> bool {
        self.storage()
            .and_then(|storage| storage.bulk.as_ref())
            .is_some_and(|bulk| bulk.stale.is_some())
    }

    /// Stores, in bulk, every session the consumer has never stored at its version, and every
    /// session its stale rows list, a batch of at most its statement's sessions at a time, each
    /// under a generation of its own: a reader would otherwise miss a session until the queue
    /// reaches it, and a finished session's stale row would never settle again. A batch's headers
    /// mark its sessions stored, so a bulk cut short stores the rest, and any whose headers didn't
    /// land, again on the next start. A batch's sessions' entries queued before it leave the queue.
    /// Each batch holds the settle passes' lock while it stores, as a settle pass does, and leaves
    /// out the sessions a replay is rewriting, which the replay's relink queues, and those a
    /// session purge deleted after the list was read. A failed batch's sessions are stored again
    /// one at a time, and the bulk stores the rest before it fails with the first that failed
    /// alone. Reports how many it stored, those stored before a failure included.
    pub(crate) async fn store_in_bulk(&self, stores: &Stores) -> BulkOutcome {
        let mut stored_count = 0;
        let ended = self.store_listed(stores, &mut stored_count).await;
        BulkOutcome {
            stored_count,
            ended,
        }
    }

    /// Stores the sessions [`Self::store_in_bulk`] lists, adding to `stored_count` as each batch
    /// lands.
    async fn store_listed(
        &self,
        stores: &Stores,
        stored_count: &mut usize,
    ) -> Result<(), StoreBulkError> {
        let Some(storage) = self.storage() else {
            return Ok(());
        };
        let Some(SessionBulk {
            sessions_per_statement,
            stale,
            ..
        }) = &storage.bulk
        else {
            return Ok(());
        };
        let clickhouse = &stores.clickhouse;
        let (consumer, version) = (self.id(), self.version());
        let started = now();
        let read_error = |source| StoreBulkError::ReadSessions {
            consumer: consumer.clone(),
            source,
        };
        let mut to_store = clickhouse
            .read_unstored_sessions(consumer, version)
            .await
            .map_err(read_error)?;
        if let Some(stale) = stale {
            let listed = clickhouse
                .read_listed_sessions(stale)
                .await
                .map_err(read_error)?;
            for (tenant, sessions) in listed {
                let all = to_store.entry(tenant).or_default();
                all.extend(sessions);
                all.sort_unstable();
                all.dedup();
            }
        }
        let session_count: usize = to_store.values().map(Vec::len).sum();
        if session_count == 0 {
            return Ok(());
        }
        debug!(%consumer, version, session_count, "storing sessions in bulk");
        let mut failures = Vec::new();
        for (&tenant, sessions) in &to_store {
            for sessions in sessions.chunks(*sessions_per_statement) {
                match self.store_held(stores, storage, tenant, sessions).await? {
                    Ok(count) => *stored_count += count,
                    // Failing alone, it is at fault, and the rest go on without it.
                    Err(failure) if sessions.len() == 1 => failures.push(failure),
                    // Each may have failed only beside another, so each is stored alone.
                    Err(_) => {
                        for session in sessions {
                            let alone = std::slice::from_ref(session);
                            match self.store_held(stores, storage, tenant, alone).await? {
                                Ok(count) => *stored_count += count,
                                Err(failure) => failures.push(failure),
                            }
                        }
                    }
                }
                debug!(
                    %consumer,
                    stored_count = *stored_count,
                    session_count,
                    "stored a bulk batch"
                );
            }
        }
        let elapsed_ms = (now() - started).num_milliseconds();
        debug!(%consumer, session_count, elapsed_ms, "stored sessions in bulk");
        let failed_count = failures.len();
        match failures.into_iter().next() {
            None => Ok(()),
            Some(source) => Err(StoreBulkError::Store {
                consumer: consumer.clone(),
                failed_count,
                source,
            }),
        }
    }

    /// Stores those of `sessions` of `tenant` no replay is rewriting and no session purge deleted
    /// by `storage` with one statement, under a hold of the settle passes' lock of its own, so a
    /// replay that marks one of them meanwhile waits for this statement alone; taken after the
    /// mark, the hold leaves that session out, for the replay's relink to queue. Returns how many
    /// it stored, or why the statement failed.
    async fn store_held(
        &self,
        stores: &Stores,
        storage: &SessionStorage,
        tenant: TenantId,
        sessions: &[SessionId],
    ) -> Result<Result<usize, StoreSessionsError>, StoreBulkError> {
        let Some(held) = stores
            .postgres
            .lock_bulk_sessions(tenant, sessions)
            .await
            .map_err(StoreBulkError::LockSessions)?
        else {
            return Ok(Ok(0));
        };
        // A session purge that ended after the list was read left no mark for the hold to find,
        // as its dequeue leaves a settle pass no entry: it left the session no session row and
        // no batch, and storing the session would write its header back.
        let existing = stores
            .clickhouse
            .read_existing_sessions(tenant, self.id(), held.sessions())
            .await
            .map_err(|source| StoreBulkError::ReadExistingSessions {
                consumer: self.id().clone(),
                source,
            })?;
        let kept: Vec<SessionId> = held
            .sessions()
            .iter()
            .copied()
            .filter(|session| existing.contains(session))
            .collect();
        if kept.is_empty() {
            held.release()
                .await
                .map_err(StoreBulkError::ReleaseSessions)?;
            return Ok(Ok(0));
        }
        let stored = self
            .store_bulk_statement(stores, storage, tenant, &kept)
            .await
            .map(|stored| stored.map(|()| kept.len()));
        held.release()
            .await
            .map_err(StoreBulkError::ReleaseSessions)?;
        stored
    }

    /// Stores `sessions` of `tenant` by `storage` with one statement under a generation drawn now,
    /// after dequeuing their entries queued below it. Returns why the statement failed, if it did.
    async fn store_bulk_statement(
        &self,
        stores: &Stores,
        storage: &SessionStorage,
        tenant: TenantId,
        sessions: &[SessionId],
    ) -> Result<Result<(), StoreSessionsError>, StoreBulkError> {
        let Stores {
            clickhouse,
            postgres,
        } = stores;
        let consumer = self.id();
        let batch = postgres
            .draw_consumer_batch(tenant, consumer.clone(), self.version(), sessions.into())
            .await
            .map_err(StoreBulkError::DrawGeneration)?;
        // An entry queued before the generation was drawn names rows the batch holds; settling it
        // would land an older batch after this one, which no delete removes. Dequeued before the
        // batch lands, so no failure after its headers leaves one.
        postgres
            .dequeue_superseded(tenant, consumer, sessions, batch.generation())
            .await
            .map_err(|source| StoreBulkError::DequeueSuperseded {
                consumer: consumer.clone(),
                source,
            })?;
        let stored = clickhouse
            .store_sessions(&batch, &storage.rule(), async |days| {
                queue_slow_threshold_days(postgres, tenant, days).await
            })
            .await;
        // A stalled mutation blocks the whole table. Retrying every session alone would make
        // startup wait another minute per session.
        if let Err(StoreSessionsError::WaitForRowRemovals(error)) = stored {
            return Err(StoreBulkError::WaitForRowRemovals(error));
        }
        if stored.is_ok() {
            self.usage_changed(postgres, tenant, sessions.iter().copied())
                .await
                .map_err(StoreBulkError::Usage)?;
        }
        Ok(stored)
    }

    async fn usage_changed(
        &self,
        postgres: &Postgres,
        tenant: TenantId,
        sessions: impl Iterator<Item = SessionId>,
    ) -> Result<(), PostgresError> {
        let (Self::CallLines(consumer) | Self::SessionFacts(consumer)) = self else {
            return Ok(());
        };
        let counter = consumer.counters.get(tenant);
        if let Some(counter) = &counter {
            if matches!(self, Self::CallLines(_)) {
                counter.facts_changed(sessions);
            } else {
                counter.repositories_changed();
            }
        }
        consumer
            .counters
            .advance(postgres, tenant, counter.as_deref())
            .await
    }

    /// The consumer's settle loop, as [`Failures`](crate::failures::Failures) and the lag name it.
    pub(crate) fn settle_loop(&self) -> SettleLoop {
        SettleLoop {
            id: self.id().clone(),
            version: self.version(),
        }
    }

    /// The settle loop's span.
    pub(crate) fn span(&self) -> Span {
        info_span!("settle", linker = %self.id(), version = self.version())
    }

    /// How long the consumer's settle loop waits after a pass: a linker's units wait minutes to
    /// settle, so it looks less often than a scan, and the consumers that store sessions' rows
    /// wait longer still, so each statement stores more sessions. The session facts' and steps'
    /// wait ends at each call lines pass ([`Self::follows_call_lines`]), so theirs is longer than
    /// the time between two.
    pub(crate) fn poll_interval(&self, config: &ServerConfig) -> Duration {
        match self {
            Self::Linker { .. } => config.linker_poll(),
            Self::CallLines(_) | Self::SlowThresholds(_) => config.session_poll,
            Self::SessionFacts(_) | Self::SessionSteps(_) => config.session_poll * 2,
        }
    }

    /// Whether the consumer's settle loop runs after each call lines pass: the session facts and
    /// steps price the lines it stored, so one statement of each then stores its sessions, with
    /// no wait of their own.
    pub(crate) const fn follows_call_lines(&self) -> bool {
        matches!(self, Self::SessionFacts(_) | Self::SessionSteps(_))
    }

    /// What the session facts and steps wait behind: they price the session's call lines and read
    /// its linkers' batches, which queue them again when they land, so each session is stored
    /// once, after them. A call lines entry holds them back once due by the call lines' own rule.
    fn session_inputs(source_idle: Duration, source_wait_max: Duration) -> SessionInputs {
        SessionInputs {
            source: &CALL_LINES_ID,
            source_idle,
            source_wait_max,
            exempt: &CORE_CONSUMER_IDS,
        }
    }

    /// When the consumer's entries are due, and the most it settles in one pass.
    fn settle_rule(&self, config: &ServerConfig, is_watched: bool) -> (SettleRule, usize) {
        // Opening a page can make a whole backlog due. Bound even the per-unit linkers,
        // and keep the daily thresholds on their own schedule.
        if is_watched && !matches!(self, Self::SlowThresholds(_)) {
            let idle = Duration::from_secs(3);
            let wait_max = Duration::from_secs(6);
            let rule = if self.follows_call_lines() {
                SettleRule::AfterInputs {
                    idle,
                    wait_max,
                    inputs: Self::session_inputs(idle, wait_max),
                }
            } else {
                SettleRule::IdleCapped { idle, wait_max }
            };
            return (rule, SESSIONS_PER_PASS);
        }
        let (idle, wait_max) = (config.call_lines_idle, config.call_lines_wait_max);
        match self {
            Self::Linker { linker, .. } => {
                let idle = config.idle;
                let wait_max = match linker.related() {
                    // Other turns' spans requeue the unit for as long as its trace runs.
                    Related::CodexSpanTraces => Some(config.codex_span_wait_max),
                    Related::SessionAncestors
                    | Related::MessagesSinceLastAssistant
                    | Related::Nothing => linker.wait_max(),
                };
                let rule = match wait_max {
                    Some(wait_max) => SettleRule::IdleCapped { idle, wait_max },
                    None => SettleRule::Idle(idle),
                };
                (rule, usize::MAX)
            }
            Self::CallLines(_) => (SettleRule::IdleCapped { idle, wait_max }, SESSIONS_PER_PASS),
            Self::SessionFacts(_) => (
                SettleRule::AfterInputs {
                    idle: config.session_facts_idle,
                    wait_max: config.session_facts_wait_max,
                    inputs: Self::session_inputs(idle, wait_max),
                },
                SESSIONS_PER_PASS,
            ),
            Self::SessionSteps(_) => (
                SettleRule::AfterInputs {
                    idle: config.session_steps_idle,
                    wait_max: config.session_steps_wait_max,
                    inputs: Self::session_inputs(idle, wait_max),
                },
                SESSIONS_PER_PASS,
            ),
            Self::SlowThresholds(_) => (
                SettleRule::IdleCapped {
                    idle: config.slow_thresholds_idle,
                    wait_max: config.slow_thresholds_wait_max,
                },
                DAYS_PER_PASS,
            ),
        }
    }

    /// Runs a single pass under the configured background rules.
    #[cfg(test)]
    pub(crate) async fn settle(
        self: &Arc<Self>,
        stores: &Arc<Stores>,
        config: &ServerConfig,
    ) -> Result<Progress, PassError> {
        self.settle_pass(stores, config, false).await
    }

    /// Links due entries still queued and of no session a replay is rewriting, live ones
    /// first and at most `backfill_limit` backfill ones; the consumers that store sessions' rows
    /// settle at most [`SESSIONS_PER_PASS`] entries ([`Self::settle_sessions`]). A failed or
    /// panicked entry stays queued for the next pass and fails this pass once the rest are
    /// linked; one that failed alone is postponed behind the entries that waited longer. The slow
    /// thresholds store their due days instead ([`Self::settle_days`]). A linker's pass is idle
    /// afterwards, so its backfill drains at its cap per poll; one that stored as many sessions
    /// or days as it may is behind, and the next follows after a quarter of `session_poll`.
    pub(crate) async fn settle_pass(
        self: &Arc<Self>,
        stores: &Arc<Stores>,
        config: &ServerConfig,
        is_watched: bool,
    ) -> Result<Progress, PassError> {
        let (rule, limit) = self.settle_rule(config, is_watched);
        let progress_after = |settled_count: usize| {
            if settled_count >= limit.min(config.backfill_limit.get()) {
                Progress::Behind(config.session_poll / 4)
            } else {
                Progress::Idle
            }
        };
        // Its own statement, committed before any unit is read, so a row that lands after it moves
        // the entry's generation and the entry stays queued.
        let read_due = async || {
            stores
                .postgres
                .due(
                    self.id(),
                    self.version(),
                    now(),
                    rule,
                    limit,
                    config.backfill_limit.get(),
                )
                .await
                .map_err(PassError::Due)
        };
        match &**self {
            Self::Linker { linker, .. } => {
                let due = read_due().await?;
                let due_count = due.len();
                Self::link_units(linker, stores, due)
                    .await?
                    .into_result(due_count)
            }
            Self::CallLines(consumer)
            | Self::SessionFacts(consumer)
            | Self::SessionSteps(consumer) => {
                let due = read_due().await?;
                let due_count = due.len();
                self.settle_sessions(stores, consumer, due)
                    .await?
                    .into_result(due_count)?;
                Ok(progress_after(due_count))
            }
            Self::SlowThresholds(consumer) => self
                .settle_days(stores, consumer, rule, limit)
                .await
                .map(progress_after),
        }
    }

    /// Stores the slow thresholds of the due days, at most `limit` by `rule`, with one statement
    /// per tenant and run of days spanning under [`DAYS_PER_PASS`] days ([`month_runs`]), returns
    /// how many were due, and fails the pass with the last that failed once the rest are stored; a failed statement's
    /// days are postponed behind the days that waited longer. The consumer's first pass
    /// of each UTC date, its first after a start included, first queues every day of every tenant
    /// ([`queue_every_day`]), which stores a new version's thresholds and catches a day no batch
    /// queued.
    async fn settle_days(
        &self,
        stores: &Stores,
        consumer: &SlowThresholdsConsumer,
        rule: SettleRule,
        limit: usize,
    ) -> Result<usize, PassError> {
        let Stores { postgres, .. } = stores;
        let started = now();
        let today = started.date_naive();
        if !consumer.has_queued_every_day_on(today) {
            queue_every_day(stores, started)
                .await
                .map_err(PassError::QueueEveryDay)?;
            consumer.mark_every_day_queued_on(today);
        }

        let due = postgres
            .due_days(self.id(), self.version(), started, rule, limit)
            .await
            .map_err(PassError::Due)?;
        let due_count = due.len();
        let mut by_tenant: BTreeMap<TenantId, Vec<DayEntry>> = BTreeMap::new();
        for entry in due {
            by_tenant.entry(entry.tenant_id()).or_default().push(entry);
        }
        let mut failed_count = 0;
        let mut last_failure = None;
        for entries in by_tenant.into_values().flat_map(month_runs) {
            let Some(last_day) = entries.last().map(DayEntry::day) else {
                continue;
            };
            // The store takes the entries, and the copy postpones them if it fails.
            let Err(error) = Self::store_days(stores, entries.clone()).await else {
                continue;
            };
            for entry in &entries {
                postgres
                    .postpone_day(entry, now())
                    .await
                    .map_err(PassError::Postpone)?;
            }
            failed_count += entries.len();
            if let Some((day, error)) = last_failure.replace((last_day, error)) {
                debug!(%day, error = &error as &dyn Error, "days not stored");
            }
        }
        match last_failure {
            None => Ok(due_count),
            Some((last_day, last_error)) => Err(PassError::StoreDays {
                failed_count,
                due_count,
                last_day,
                last_error,
            }),
        }
    }

    /// Stores the slow thresholds of `entries`, one tenant's days, with one statement under a
    /// generation drawn now, then dequeues each entry no enqueue moved meanwhile.
    async fn store_days(stores: &Stores, entries: Vec<DayEntry>) -> Result<(), StoreDaysError> {
        let Stores {
            clickhouse,
            postgres,
        } = stores;
        let settle_pass = postgres
            .draw_days_settle_pass(entries)
            .await
            .map_err(StoreDaysError::DrawSettlePass)?;
        let held = postgres
            .share_settle_passes()
            .await
            .map_err(StoreDaysError::HoldSettlePasses)?;
        let stored = clickhouse
            .settle_days(settle_pass)
            .await
            .map_err(StoreDaysError::Settle);
        held.release()
            .await
            .map_err(StoreDaysError::HoldSettlePasses)?;
        let stored = stored?;
        for day in stored {
            postgres
                .dequeue_day(day)
                .await
                .map_err(StoreDaysError::Dequeue)?;
        }
        Ok(())
    }

    /// Links each of `due` in turn, each under its own hold of the settle passes' lock, so a
    /// replay that marks a session waits for one entry, not the pass, and returns the entries that
    /// failed.
    async fn link_units(
        linker: &Arc<dyn Linker>,
        stores: &Arc<Stores>,
        due: Vec<QueueEntry>,
    ) -> Result<UnitFailures, PassError> {
        let mut failures = UnitFailures::default();
        for entry in due {
            // Held while the entry settles, so a replay that marks its session meanwhile waits
            // for this entry alone before it rewrites the session's rows; taken after the mark,
            // it finds the session marked, and the entry stays queued. The task takes the entry,
            // and the hold's copy keeps its key to postpone it if the task fails.
            let Some(held) = stores
                .postgres
                .lock_settle_entries(vec![entry.clone()])
                .await
                .map_err(PassError::LockSettleEntries)?
            else {
                continue;
            };
            // Its own task, so a panic in the linker fails this entry and not the rest.
            let unit = entry.unit();
            let (linker, task_stores) = (Arc::clone(linker), Arc::clone(stores));
            let linked =
                AbortOnDropHandle::new(tokio::spawn(
                    async move {
                        Self::link_unit(&*linker, &task_stores, entry, ReadBounds::LOOP).await
                    }
                    .instrument(Span::current()),
                ));
            let error = match linked.await {
                Ok(Ok(())) => None,
                Ok(Err(err)) => Some(err),
                Err(err) => {
                    // The panic's message stays out of the pass's error, so only this log has it.
                    debug!(
                        unit = %unit.id(),
                        error = &err as &dyn Error,
                        "linking a unit panicked"
                    );
                    Some(LinkUnitError::Panicked)
                }
            };
            if let Some(error) = error {
                failures
                    .postpone_failed(&stores.postgres, held.entries(), error)
                    .await?;
            }
            held.release()
                .await
                .map_err(PassError::ReleaseSettleEntries)?;
        }
        Ok(failures)
    }

    /// Reads the unit's rows after its generation, links them, inserts the batch, then
    /// dequeues the entry if no enqueue moved its generation meanwhile.
    pub(crate) async fn link_unit(
        linker: &dyn Linker,
        stores: &Stores,
        entry: QueueEntry,
        bounds: ReadBounds,
    ) -> Result<(), LinkUnitError> {
        let Stores {
            clickhouse,
            postgres,
        } = stores;
        let (tenant, unit, pass) = (entry.tenant_id(), entry.unit(), entry.pass());
        let rows = Self::read_unit_rows(clickhouse, linker, tenant, unit).await?;
        // `None` once a session's related rows pass their cap, which makes every linker's raw
        // lines over bound, whatever streams it names.
        let related = match linker.related() {
            Related::Nothing | Related::CodexSpanTraces => Some(Vec::new()),
            Related::SessionAncestors => Some(
                clickhouse
                    .read_session_ancestors(tenant, unit.session())
                    .await
                    .map_err(LinkUnitError::ReadAncestors)?,
            ),
            Related::MessagesSinceLastAssistant => {
                Self::read_messages_since_last_assistant(clickhouse, tenant, &rows, bounds).await?
            }
        };
        let streams = linker.raw_line_streams();
        let raw = match &related {
            None => None,
            Some(_) if streams.is_empty() => Some(RawLinesRead::default()),
            Some(related) => {
                Self::read_raw_lines(clickhouse, tenant, streams, &rows, related, bounds).await?
            }
        };
        let related = related.unwrap_or_default();
        let (raw_lines, read_marks) = match &raw {
            Some(read) => (RawLines::Read(&read.lines), read.marks.as_slice()),
            None => (RawLines::OverBound, [].as_slice()),
        };
        let mut links = linker.link(&LinkInput {
            unit,
            rows: &rows,
            related: &related,
            raw: raw_lines,
        });
        links.extend_from_slice(read_marks);
        let settled = entry.settle(rows.iter().chain(&related));
        let inserted = clickhouse
            .insert_links(settled, &links)
            .await
            .map_err(LinkUnitError::InsertLinks)?;
        // A turn linker that links its turn in every session that names it links each of them;
        // any other links its unit's session, whatever sessions its rows name (a Codex trace's
        // spans).
        let sessions: BTreeSet<SessionId> =
            if matches!(unit, Unit::Turn { .. }) && linker.links_turn_in_every_session() {
                rows.iter()
                    .filter_map(CoreRow::session_id)
                    .chain([unit.session()])
                    .collect()
            } else {
                BTreeSet::from([unit.session()])
            };
        Self::queue_core_consumers(postgres, tenant, &sessions, unit, pass).await?;
        postgres
            .dequeue(inserted)
            .await
            .map_err(LinkUnitError::Dequeue)
    }

    /// The rows of `unit` in the tables `linker` reads; for a turn of a linker that
    /// [links a turn in every session](Linker::links_turn_in_every_session), the turn's rows in
    /// each session that can name it, read by the key's set of those sessions.
    async fn read_unit_rows(
        clickhouse: &ClickHouse,
        linker: &dyn Linker,
        tenant: TenantId,
        unit: Unit,
    ) -> Result<Vec<CoreRow>, LinkUnitError> {
        let (Unit::Turn { session, turn }, true) = (unit, linker.links_turn_in_every_session())
        else {
            return clickhouse
                .read_unit(tenant, unit, linker.reads())
                .await
                .map_err(LinkUnitError::ReadUnit);
        };
        let sessions = clickhouse
            .read_turn_sessions(tenant, session)
            .await
            .map_err(LinkUnitError::ReadTurnSessions)?;
        clickhouse
            .read_turn_in_sessions(tenant, &sessions, turn, linker.reads())
            .await
            .map_err(LinkUnitError::ReadUnit)
    }

    /// For each session of `rows`' messages with a file offset, its messages from its latest
    /// `assistant` message before its first one there ([`Related::MessagesSinceLastAssistant`]);
    /// `None` when a session's messages pass `bounds.messages_max`.
    async fn read_messages_since_last_assistant(
        clickhouse: &ClickHouse,
        tenant: TenantId,
        rows: &[CoreRow],
        bounds: ReadBounds,
    ) -> Result<Option<Vec<CoreRow>>, LinkUnitError> {
        // Each session's first message of the unit, by its offset in the session's file.
        let mut firsts: BTreeMap<SessionId, u64> = BTreeMap::new();
        for row in rows {
            if let CoreRow::Message(message) = row
                && let Some(offset) = message.source_offset
            {
                let first = firsts.entry(message.session_id).or_insert(offset);
                *first = (*first).min(offset);
            }
        }
        let mut related = Vec::new();
        for (session, first) in firsts {
            let messages = clickhouse
                .read_messages_since_last_assistant(tenant, session, first, bounds.messages_max)
                .await
                .map_err(LinkUnitError::ReadMessagesSinceLastAssistant)?;
            let Some(messages) = messages else {
                return Ok(None);
            };
            related.extend(messages);
        }
        Ok(Some(related))
    }

    /// The raw lines of each session of `rows`' and `related`'s messages of `streams`
    /// ([`Linker::raw_line_streams`]): every record of its file under each path its messages'
    /// records name, in file order and one per offset, from its related `assistant` message (the file's first line when it has none)
    /// through its last message of `rows`, and a mark for each session read again without its
    /// read-time window. A range from the file's start may lack opening lines that write no row.
    /// `None` once they pass `bounds`' bytes, which the linker gets as [`RawLines::OverBound`]. A
    /// message whose own record the read lacks, or doesn't keep for its line, fails the unit, so a
    /// linker never reads part of its lines, nor another record in place of one.
    ///
    /// A session's lines are first read within a read-time window, which only speeds the read:
    /// the lines it returns stand only when they hold every byte of the range, from the first
    /// line read for a range from the file's start, and every message's own record
    /// ([`Self::read_range_lines`]); else the range is read again by its blocks alone, and the
    /// session's first line of the unit is marked with why ([`WindowGap::mark`]), so a clock that
    /// stepped back costs a read, never a line.
    async fn read_raw_lines(
        clickhouse: &ClickHouse,
        tenant: TenantId,
        streams: &[StreamName],
        rows: &[CoreRow],
        related: &[CoreRow],
        bounds: ReadBounds,
    ) -> Result<Option<RawLinesRead>, LinkUnitError> {
        // Each session's messages of the streams that came from a file line.
        let mut files: BTreeMap<SessionId, FileMessages<'_>> = BTreeMap::new();
        let own = rows.iter().map(|row| (row, true));
        for (row, is_own) in own.chain(related.iter().map(|row| (row, false))) {
            let CoreRow::Message(message) = row else {
                continue;
            };
            let header = &message.header;
            let Some(offset) = message.source_offset else {
                continue;
            };
            if header.raw_ref.table != RawTable::Logs || !streams.contains(&header.stream) {
                continue;
            }
            let file = files.entry(message.session_id).or_default();
            file.messages.push(message);
            if is_own {
                file.add_own(message, offset);
            } else if message.role == MessageRole::Assistant {
                file.assistant_offset = file.assistant_offset.max(Some(offset));
            }
        }

        // A range from the file's start has no message there when the file opens with lines that
        // write none, which may sit in earlier blocks and read times than its first message; the
        // session's row may come from them, as a fork's from its first copied line.
        let from_start: Vec<SessionId> = files
            .iter()
            .filter(|(_, file)| file.assistant_offset.is_none() && file.own.is_some())
            .map(|(session, _)| *session)
            .collect();
        if !from_start.is_empty() {
            let records = clickhouse
                .read_session_first_records(tenant, &from_start, streams)
                .await
                .map_err(LinkUnitError::ReadSessionFirstRecords)?;
            for (session, record) in records {
                if let Some(file) = files.get_mut(&session) {
                    file.session_record = Some(record);
                }
            }
        }

        let mut budget = bounds.raw_bytes_max;
        let (mut lines, mut marks) = (Vec::new(), Vec::new());
        for (session, file) in files {
            // A session with no message of the unit has nothing to link.
            let Some(OwnMessages {
                first: first_own,
                last_offset,
            }) = file.own
            else {
                continue;
            };
            // The range lies within the blocks its messages span, and from the file's first line
            // its session row's earliest record's too. Its window is the read times of its end
            // records (`FileMessages::ends`), the raw key's third column: the agent reads a file
            // in order and stamps each pass's lines with its time.
            let blocks = file.blocks();
            // The paths are its messages' records': a file renamed mid-range keeps its offsets
            // under each path it had, and the session row's record may be another file's.
            let window = clickhouse
                .read_raw_file_window(
                    tenant,
                    &first_own.header.stream,
                    &file.positions(),
                    &file.ends(),
                    blocks,
                )
                .await
                .map_err(LinkUnitError::ReadRawLines)?
                .ok_or(LinkUnitError::MissingRawLine {
                    raw_ref: first_own.header.raw_ref,
                })?;
            let range = FileRange {
                stream: &first_own.header.stream,
                paths: &window.paths,
                offsets: file.assistant_offset.unwrap_or(0)..=last_offset,
            };
            let read = Self::read_range_lines(
                clickhouse,
                tenant,
                session,
                &file,
                &range,
                ReadTimes::Within(window.read_times),
                budget,
            )
            .await?;
            let Some(read) = read else {
                return Ok(None);
            };
            budget = budget.saturating_sub(read.streamed_bytes);
            if let Some(gap) = read.gap {
                marks.push(Link::Mark {
                    kind: gap.mark(),
                    child: first_own.header.event_id,
                });
            }
            lines.push(read.lines);
        }
        Ok(Some(RawLinesRead { lines, marks }))
    }

    /// `file`'s session's lines in `range`, first within `read_times`, then again by the
    /// messages' blocks alone when the window's lines don't stand ([`FileMessages::window_gap`]).
    /// `None` when a read streams more than `budget_bytes`. A message whose own record the second
    /// read doesn't keep fails the unit.
    async fn read_range_lines(
        clickhouse: &ClickHouse,
        tenant: TenantId,
        session: SessionId,
        file: &FileMessages<'_>,
        range: &FileRange<'_>,
        read_times: ReadTimes,
        budget_bytes: usize,
    ) -> Result<Option<RangeLines>, LinkUnitError> {
        let blocks = file.blocks();
        let read = clickhouse
            .read_raw_file_range(tenant, range, &read_times, blocks, budget_bytes)
            .await
            .map_err(LinkUnitError::ReadRawLines)?;
        let Some(read) = read else {
            return Ok(None);
        };
        let lines = file.lines(session, read.records);
        let Some(gap) = file.window_gap(&lines, *range.offsets.end()) else {
            return Ok(Some(RangeLines {
                lines,
                gap: None,
                streamed_bytes: read.streamed_bytes,
            }));
        };

        // The window's lines go before the second read, so the two never take memory together
        // and the second gets the whole budget.
        drop(lines);
        let read = clickhouse
            .read_raw_file_range(tenant, range, &ReadTimes::Any, blocks, budget_bytes)
            .await
            .map_err(LinkUnitError::ReadRawLines)?;
        let Some(read) = read else {
            return Ok(None);
        };
        let lines = file.lines(session, read.records);
        if let Some(message) = file.unkept_message(&lines) {
            return Err(LinkUnitError::MissingRawLine {
                raw_ref: message.header.raw_ref,
            });
        }
        Ok(Some(RangeLines {
            lines,
            gap: Some(gap),
            streamed_bytes: read.streamed_bytes,
        }))
    }

    /// Stores the sessions of `due` by `consumer`'s storage, and returns the entries that failed:
    /// one statement per tenant for the sessions stored together, then one per session it isolates,
    /// each under a generation drawn after the due read and under a hold of the settle passes'
    /// lock of its own, so a replay that marks a session waits for one statement, not the pass. A
    /// statement that fails isolates its sessions, so the next passes retry each alone, and a
    /// session that fails alone is postponed, so one that keeps failing holds no other back; a
    /// session stored alone leaves the set. An entry that isn't a session fails alone.
    async fn settle_sessions(
        &self,
        stores: &Stores,
        consumer: &SessionConsumer,
        due: Vec<QueueEntry>,
    ) -> Result<UnitFailures, PassError> {
        let Stores {
            clickhouse,
            postgres,
        } = stores;
        let SessionConsumer {
            storage,
            isolated,
            live,
            ..
        } = consumer;
        let mut failures = UnitFailures::default();

        // Group the sessions: one statement per tenant, and one per isolated session.
        let mut together: BTreeMap<TenantId, Vec<QueueEntry>> = BTreeMap::new();
        let mut entry_groups = Vec::new();
        for entry in due {
            match entry.unit() {
                Unit::Turn { .. } => {
                    failures
                        .postpone_failed(postgres, &[entry], LinkUnitError::NotSession)
                        .await?;
                }
                Unit::Session(session) if isolated.contains(entry.tenant_id(), session) => {
                    entry_groups.push(vec![entry]);
                }
                Unit::Session(_) => together.entry(entry.tenant_id()).or_default().push(entry),
            }
        }
        entry_groups.splice(0..0, together.into_values());

        for entries in entry_groups {
            // Held while the statement settles, so a replay that marks one of its sessions
            // meanwhile waits for this statement alone; taken after the mark, it leaves that
            // session's entry queued. The statement takes a copy of the entries the hold kept,
            // and the hold's stay to isolate or postpone if it fails.
            let Some(held) = postgres
                .lock_settle_entries(entries)
                .await
                .map_err(PassError::LockSettleEntries)?
            else {
                continue;
            };
            let stored = self
                .store_statement(stores, storage, held.entries().to_vec())
                .await;
            let stored_entries = match (stored, held.entries()) {
                (Ok(()), stored_entries) => {
                    isolated.remove(stored_entries);
                    stored_entries.to_vec()
                }
                // Isolating the sessions cannot help a table-wide stall.
                (
                    Err(LinkUnitError::StoreSessions(StoreSessionsError::WaitForRowRemovals(
                        error,
                    ))),
                    _,
                ) => {
                    return Err(PassError::WaitForRowRemovals(error));
                }
                // Failing alone, it is at fault, so it goes behind the entries that waited longer.
                (Err(error), failed_entry @ [_]) => {
                    isolated.insert(failed_entry);
                    failures
                        .postpone_failed(postgres, failed_entry, error)
                        .await?;
                    Vec::new()
                }
                // Each may have failed only beside another, so each keeps its place and its
                // longest wait, and runs alone in the next pass.
                (Err(error), failed_entries) => {
                    isolated.insert(failed_entries);
                    failures.record(failed_entries, error);
                    Vec::new()
                }
            };
            let released = held.release().await;
            // After the release, so a replay that marks one of the sessions waits for no read of
            // their trees, and whether or not it failed, since their entries left the queue.
            if let Some(live) = live {
                self.announce(clickhouse, live, &stored_entries).await;
            }
            released.map_err(PassError::ReleaseSettleEntries)?;
        }
        Ok(failures)
    }

    /// Tells `live` the sessions of `entries`, one tenant's, whose part this consumer stored. A
    /// session the live cursor queued names its tree in its facts, which every page of the tree
    /// reads; a backfill session or a failed lookup of the trees leaves them out, so only the
    /// sessions' own pages follow.
    async fn announce(
        &self,
        clickhouse: &ClickHouse,
        live: &broadcast::Sender<LiveEvent>,
        entries: &[QueueEntry],
    ) {
        let Some(tenant_id) = entries.first().map(QueueEntry::tenant_id) else {
            return;
        };
        let queued: Vec<(SessionId, CursorPass)> = entries
            .iter()
            .filter_map(|entry| match entry.unit() {
                Unit::Session(session) => Some((session, entry.pass())),
                Unit::Turn { .. } => None,
            })
            .collect();
        let sessions: Vec<SessionId> = queued.iter().map(|&(session, _)| session).collect();
        let parts = match self {
            Self::CallLines(_) => vec![SessionPart::Costs; sessions.len()],
            Self::SessionSteps(_) => vec![SessionPart::Steps; sessions.len()],
            Self::SessionFacts(_) => {
                // Backfill settles history, which no page follows as it changes, so only the
                // live cursor's sessions spend a read on their trees.
                let live_sessions: Vec<SessionId> = queued
                    .iter()
                    .filter(|&&(_, pass)| pass == CursorPass::Live)
                    .map(|&(session, _)| session)
                    .collect();
                let trees: BTreeMap<SessionId, SessionId> = if live_sessions.is_empty() {
                    BTreeMap::new()
                } else {
                    match clickhouse
                        .fetch(&session_roots(tenant_id, &live_sessions))
                        .await
                    {
                        Ok(members) => members
                            .into_iter()
                            .map(|member| (member.id, member.root_id))
                            .collect(),
                        Err(error) => {
                            debug!(%error, "the stored sessions' trees weren't read");
                            BTreeMap::new()
                        }
                    }
                };
                sessions
                    .iter()
                    .map(|session| SessionPart::Facts {
                        tree_id: trees.get(session).copied(),
                    })
                    .collect()
            }
            Self::Linker { .. } | Self::SlowThresholds(_) => return,
        };
        for (session_id, part) in sessions.into_iter().zip(parts) {
            // No subscriber is fine: the event is only for live views.
            let _ = live.send(LiveEvent::SessionChanged(SessionChange {
                tenant_id,
                session_id,
                part,
            }));
        }
    }

    /// Stores the sessions of `entries`, one tenant's, with one statement under a generation
    /// drawn now, queues the session facts and steps of new call lines and the slow thresholds of
    /// the days the stored rows change, then dequeues each entry no enqueue moved meanwhile.
    async fn store_statement(
        &self,
        stores: &Stores,
        storage: &SessionStorage,
        entries: Vec<QueueEntry>,
    ) -> Result<(), LinkUnitError> {
        let Stores {
            clickhouse,
            postgres,
        } = stores;
        // The session facts and steps price the session's stored call lines, so new lines store
        // them again at once rather than after another idle wait, unless the session's next call
        // lines entry is already due (`SettleRule::AfterInputs`).
        let priced_by_pass: Vec<(CursorPass, Enqueue)> = if matches!(self, Self::CallLines(_)) {
            entries
                .iter()
                .map(|entry| {
                    let enqueue = Enqueue {
                        tenant_id: entry.tenant_id(),
                        unit: entry.unit(),
                        seen_at: now(),
                        ended: true,
                    };
                    (entry.pass(), enqueue)
                })
                .collect()
        } else {
            Vec::new()
        };
        let settle_pass = postgres
            .draw_sessions_settle_pass(entries)
            .await
            .map_err(LinkUnitError::DrawSettlePass)?;
        let tenant = settle_pass.batch().tenant_id();
        let inserted = clickhouse
            .settle_sessions(settle_pass, &storage.rule(), async |days| {
                queue_slow_threshold_days(postgres, tenant, days).await
            })
            .await
            .map_err(LinkUnitError::StoreSessions)?;
        // Even if a later enqueue or dequeue fails, the new class is already readable.
        self.usage_changed(
            postgres,
            tenant,
            priced_by_pass
                .iter()
                .filter_map(|(_, entry)| match entry.unit {
                    Unit::Session(session) => Some(session),
                    Unit::Turn { .. } => None,
                }),
        )
        .await
        .map_err(LinkUnitError::Usage)?;
        for pass in [CursorPass::Live, CursorPass::Backfill] {
            let of_pass: Vec<Enqueue> = priced_by_pass
                .iter()
                .filter(|(of, _)| *of == pass)
                .map(|(_, enqueue)| enqueue.clone())
                .collect();
            if !of_pass.is_empty() {
                postgres
                    .enqueue(&SESSION_FACTS_ID, SESSION_FACTS_VERSION, pass, &of_pass)
                    .await
                    .map_err(LinkUnitError::EnqueueSessionFacts)?;
                postgres
                    .enqueue(&SESSION_STEPS_ID, SESSION_STEPS_VERSION, pass, &of_pass)
                    .await
                    .map_err(LinkUnitError::EnqueueSessionSteps)?;
            }
        }
        for entry in inserted {
            postgres
                .dequeue(entry)
                .await
                .map_err(LinkUnitError::Dequeue)?;
        }
        Ok(())
    }

    /// Queues `sessions`, the ones the unit's batch links, for core's consumers after a linker's
    /// batch of it: its links are what they read beside the rows.
    async fn queue_core_consumers(
        postgres: &Postgres,
        tenant: TenantId,
        sessions: &BTreeSet<SessionId>,
        unit: Unit,
        pass: CursorPass,
    ) -> Result<(), LinkUnitError> {
        let entries: Vec<Enqueue> = sessions
            .iter()
            .map(|&session| Enqueue {
                tenant_id: tenant,
                unit: Unit::Session(session),
                seen_at: now(),
                ended: false,
            })
            .collect();
        // The call lines read their session's current `codex.tier` and `claude-code.retry`
        // links and its turns' `codex.span` links, so any batch queues the sessions it holds: a
        // late sampling span reaches its call only through its turn's new batch.
        postgres
            .enqueue(&CALL_LINES_ID, CALL_LINES_VERSION, pass, &entries)
            .await
            .map_err(LinkUnitError::EnqueueCallLines)?;
        // The session facts read the session's current `root_session` links and its
        // waits' `end_of` links, which a turn's batch can hold, so any batch queues the
        // sessions it holds. A session's batch can move it to another tree, whose page reads
        // it by its stored root, so it stores the facts at once.
        let ended = matches!(unit, Unit::Session(_));
        let facts: Vec<Enqueue> = entries
            .iter()
            .map(|entry| Enqueue {
                tenant_id: entry.tenant_id,
                unit: entry.unit,
                seen_at: entry.seen_at,
                ended,
            })
            .collect();
        postgres
            .enqueue(&SESSION_FACTS_ID, SESSION_FACTS_VERSION, pass, &facts)
            .await
            .map_err(LinkUnitError::EnqueueSessionFacts)?;
        // The steps read the session's current `attempt_of`, `tier_of` and
        // `parent_tool_call` links and its waits' units' `end_of` and `parent_tool_call`
        // links, which a turn's batch can hold, so any batch queues the sessions it holds.
        postgres
            .enqueue(&SESSION_STEPS_ID, SESSION_STEPS_VERSION, pass, &entries)
            .await
            .map_err(LinkUnitError::EnqueueSessionSteps)?;
        Ok(())
    }

    /// The units `rows` touch for this consumer, of its unit kind: a linker's from rows its
    /// owner wrote, core's consumers' from every row.
    fn enqueues(&self, rows: &[CoreRow], seen_at: DateTime<Utc>) -> Vec<Enqueue> {
        let Some(kind) = self.unit() else {
            return Vec::new();
        };
        let owner = match self {
            Self::Linker { owner, .. } => Some(owner),
            Self::CallLines(_)
            | Self::SessionFacts(_)
            | Self::SessionSteps(_)
            | Self::SlowThresholds(_) => None,
        };
        rows.iter()
            .filter(|row| owner.is_none_or(|owner| owner.writes(&row.header().stream)))
            .filter(|row| !matches!(self, Self::CallLines(_)) || !is_read_by_no_call_line(row))
            .filter_map(|row| {
                Some(Enqueue {
                    tenant_id: row.header().tenant_id,
                    unit: row.unit(kind)?,
                    seen_at,
                    ended: self.settles_at_once(row) || self.is_first_call(row, seen_at),
                })
            })
            .collect()
    }

    /// Whether `row`, read at `seen_at`, is a model call just made in a session the call lines
    /// consumer queued none of yet ([`Self::note_calls`]). It settles the session's call lines
    /// at once, and by them its facts and steps: a session that keeps working would otherwise
    /// show no model or cost before its longest wait. History, as a replay or a backfill reads
    /// it, settles by its idle time, once its other rows are in.
    fn is_first_call(&self, row: &CoreRow, seen_at: DateTime<Utc>) -> bool {
        let Self::CallLines(consumer) = self else {
            return false;
        };
        let (CoreRow::LlmCall(_) | CoreRow::LlmCallOtel(_), Some(session)) =
            (row, row.session_id())
        else {
            return false;
        };
        seen_at - row.header().ts < LIVE_CALL
            && !consumer.called.contains(row.header().tenant_id, session)
    }

    /// Records the sessions of the `queued` entries that settle at once, whose later calls wait
    /// as any other row. Only once they are queued, so a pass that failed queues them the same
    /// way again.
    fn note_calls(&self, queued: &[Enqueue]) {
        let Self::CallLines(consumer) = self else {
            return;
        };
        let settling = queued.iter().filter(|entry| entry.ended);
        consumer
            .called
            .extend(settling.map(|entry| (entry.tenant_id, entry.unit.session())));
    }

    /// Whether `row` settles its unit at once: its unit's end fact, or, for the session facts, the
    /// session's own row, so a new session is stored before its first idle wait.
    fn settles_at_once(&self, row: &CoreRow) -> bool {
        let Some(kind) = self.unit() else {
            return false;
        };
        match self {
            Self::Linker { .. } | Self::CallLines(_) | Self::SessionSteps(_) => ends(row, kind),
            // A Codex billing facet stands in for the session row of a run no rollout holds.
            Self::SessionFacts(_) => {
                ends(row, kind) || matches!(row, CoreRow::Session(_) | CoreRow::SessionBilling(_))
            }
            Self::SlowThresholds(_) => false,
        }
    }

    /// The units related to `rows` that this consumer queues besides their own: the sessions
    /// below a late ancestor for a linker that reads them, the sessions whose call lines a quota
    /// sample, a call's other half, the turn their calls name or a subagent's call changes, the
    /// sessions whose last activity or steps a call's other half changes, or the sessions below one
    /// whose tool call started a Claude Code Workflow run, whose agents' facts name that call.
    async fn read_related(
        &self,
        clickhouse: &ClickHouse,
        rows: &[CoreRow],
        seen_at: DateTime<Utc>,
    ) -> Result<Vec<Enqueue>, PassError> {
        match self {
            Self::Linker { linker, owner } => match linker.related() {
                Related::SessionAncestors => {
                    // Every harness's session rows count, because a delegate chain can cross
                    // harnesses.
                    let sessions = rows
                        .iter()
                        .filter_map(|row| match row {
                            CoreRow::Session(session) => {
                                Some((session.header.tenant_id, session.id()))
                            }
                            _ => None,
                        })
                        .collect();
                    Self::read_descendants(clickhouse, owner, sessions, seen_at).await
                }
                Related::CodexSpanTraces => {
                    Self::read_codex_trace_turns(clickhouse, owner, rows, seen_at).await
                }
                Related::MessagesSinceLastAssistant | Related::Nothing => Ok(Vec::new()),
            },
            Self::CallLines(_) => {
                let mut related = Self::read_sample_sessions(clickhouse, rows, seen_at).await?;
                related.extend(Self::read_call_sessions(clickhouse, rows, seen_at).await?);
                related.extend(Self::read_sessions_naming_turns(clickhouse, rows, seen_at).await?);
                related.extend(totalling_sessions(rows, seen_at));
                // A stop line, iteration or refusal can arrive in a different batch from the
                // call itself. Those rows carry the subagent's session but lack its root.
                for (tenant_id, sessions) in possible_subagents(rows) {
                    let roots = clickhouse
                        .read_subagent_roots(tenant_id, &sessions)
                        .await
                        .map_err(|source| PassError::ReadCallSessions { tenant_id, source })?;
                    related.extend(related_sessions(tenant_id, roots, seen_at));
                }
                Ok(related)
            }
            Self::SessionFacts(_) => {
                let mut related = Self::read_call_sessions(clickhouse, rows, seen_at).await?;
                let owner = ExtId::from(&HarnessKind::ClaudeCode);
                let launchers = workflow_launchers(rows);
                related
                    .extend(Self::read_descendants(clickhouse, &owner, launchers, seen_at).await?);
                Ok(related)
            }
            Self::SessionSteps(_) => {
                let mut related = Self::read_call_sessions(clickhouse, rows, seen_at).await?;
                related.extend(Self::read_tool_call_sessions(clickhouse, rows, seen_at).await?);
                Ok(related)
            }
            Self::SlowThresholds(_) => Ok(Vec::new()),
        }
    }

    /// The actual turns whose canonical Codex spans share a trace with an owned span in `rows`.
    async fn read_codex_trace_turns(
        clickhouse: &ClickHouse,
        owner: &ExtId,
        rows: &[CoreRow],
        seen_at: DateTime<Utc>,
    ) -> Result<Vec<Enqueue>, PassError> {
        let mut traces: BTreeMap<TenantId, BTreeSet<&TraceId>> = BTreeMap::new();
        for row in rows {
            let CoreRow::CodexLlmCallSpan(span) = row else {
                continue;
            };
            if owner.writes(&span.header.stream) {
                traces
                    .entry(span.header.tenant_id)
                    .or_default()
                    .insert(&span.trace_id);
            }
        }
        let mut entries = Vec::new();
        for (tenant_id, traces) in traces {
            let turns = clickhouse
                .read_codex_trace_turns(tenant_id, owner, traces)
                .await
                .map_err(|source| PassError::ReadCodexTraceTurns { tenant_id, source })?;
            entries.extend(turns.into_iter().map(|unit| Enqueue {
                tenant_id,
                unit,
                seen_at,
                ended: false,
            }));
        }
        Ok(entries)
    }

    /// The sessions with a call on the account of each quota sample in `rows` that names one,
    /// from the account's sample before its previous one to the reach after its fetch: the calls
    /// whose billing kind it can change, so a sample that arrives after them stores their sessions
    /// again. A sample that names only its session queues that session as its row. Samples of one
    /// account within the reach of each other are read together, since their spans of calls meet:
    /// a replay writes thousands of them.
    async fn read_sample_sessions(
        clickhouse: &ClickHouse,
        rows: &[CoreRow],
        seen_at: DateTime<Utc>,
    ) -> Result<Vec<Enqueue>, PassError> {
        // A fetch writes one row per window, which share its time.
        let mut fetches: BTreeMap<_, BTreeMap<DateTime<Utc>, EventId>> = BTreeMap::new();
        for row in rows {
            let CoreRow::QuotaSample(sample) = row else {
                continue;
            };
            let Some(account) = &sample.account else {
                continue;
            };
            fetches
                .entry((sample.header.tenant_id, &sample.harness, &**account))
                .or_default()
                .insert(sample.fetched_at, sample.header.event_id);
        }
        let mut entries = Vec::new();
        for ((tenant_id, harness, account), fetches) in fetches {
            let fetches = Vec::from_iter(fetches);
            for run in
                fetches.chunk_by(|(earlier, _), (later, _)| *later - *earlier <= SAMPLE_REACH)
            {
                let Some((&(first, sample), &(last, _))) = run.first().zip(run.last()) else {
                    continue;
                };
                let sessions = clickhouse
                    .read_account_sessions(tenant_id, harness, account, first..=last, SAMPLE_REACH)
                    .await
                    .map_err(|source| PassError::ReadSampleSessions { sample, source })?;
                entries.extend(related_sessions(tenant_id, sessions, seen_at));
            }
        }
        Ok(entries)
    }

    /// The sessions with a row of either call table that shares an `event_id` with a call, an
    /// OTel facet or a Claude Code end fact in `rows`: a facet's call can sit in another session
    /// than the facet, and each changes the other's stored call lines, facts and steps.
    async fn read_call_sessions(
        clickhouse: &ClickHouse,
        rows: &[CoreRow],
        seen_at: DateTime<Utc>,
    ) -> Result<Vec<Enqueue>, PassError> {
        let mut calls: BTreeMap<TenantId, Vec<EventId>> = BTreeMap::new();
        for row in rows {
            if matches!(
                row,
                CoreRow::LlmCall(_) | CoreRow::LlmCallOtel(_) | CoreRow::ClaudeCodeLlmCallEnd(_)
            ) {
                let header = row.header();
                calls
                    .entry(header.tenant_id)
                    .or_default()
                    .push(header.event_id);
            }
        }
        let mut entries = Vec::new();
        for (tenant_id, calls) in calls {
            let sessions = clickhouse
                .read_call_sessions(tenant_id, &calls)
                .await
                .map_err(|source| PassError::ReadCallSessions { tenant_id, source })?;
            entries.extend(related_sessions(tenant_id, sessions, seen_at));
        }
        Ok(entries)
    }

    /// The sessions of the tool calls the tool call facts in `rows` name
    /// ([`CoreRow::tool_call_id`]): a fact can sit in another session than its call, as a Claude
    /// Code subagent's OTel records name its root's session and a subagent call's end can sit in
    /// the subagent's, and each changes its call's stored step.
    async fn read_tool_call_sessions(
        clickhouse: &ClickHouse,
        rows: &[CoreRow],
        seen_at: DateTime<Utc>,
    ) -> Result<Vec<Enqueue>, PassError> {
        let mut calls: BTreeMap<TenantId, Vec<EventId>> = BTreeMap::new();
        for row in rows {
            if let Some(call) = row.tool_call_id() {
                calls.entry(row.header().tenant_id).or_default().push(call);
            }
        }
        let mut entries = Vec::new();
        for (tenant_id, calls) in calls {
            let sessions = clickhouse
                .read_tool_call_sessions(tenant_id, &calls)
                .await
                .map_err(|source| PassError::ReadToolCallSessions { tenant_id, source })?;
            entries.extend(related_sessions(tenant_id, sessions, seen_at));
        }
        Ok(entries)
    }

    /// The sessions under the session of each turn in `rows` as their root that hold a call
    /// naming one of those turns: a Claude Code subagent's calls name the turn of its root
    /// session's prompt, so a turn that arrives after them stores their sessions again.
    async fn read_sessions_naming_turns(
        clickhouse: &ClickHouse,
        rows: &[CoreRow],
        seen_at: DateTime<Utc>,
    ) -> Result<Vec<Enqueue>, PassError> {
        let mut turns_by_tenant: BTreeMap<TenantId, (BTreeSet<SessionId>, BTreeSet<TurnId>)> =
            BTreeMap::new();
        for row in rows {
            if let CoreRow::Turn(turn) = row
                && let Some(turn_id) = row.turn_id()
            {
                let (roots, turns) = turns_by_tenant.entry(turn.header.tenant_id).or_default();
                roots.insert(turn.step.session_id);
                turns.insert(turn_id);
            }
        }
        let mut entries = Vec::new();
        for (tenant_id, (roots, turns)) in turns_by_tenant {
            let sessions = clickhouse
                .read_sessions_naming_turns(tenant_id, roots, turns)
                .await
                .map_err(|source| PassError::ReadSessionsNamingTurns { tenant_id, source })?;
            entries.extend(related_sessions(tenant_id, sessions, seen_at));
        }
        Ok(entries)
    }

    /// The sessions `owner` wrote below each of `sessions`, which a late row of theirs queues
    /// again.
    async fn read_descendants(
        clickhouse: &ClickHouse,
        owner: &ExtId,
        sessions: BTreeSet<(TenantId, SessionId)>,
        seen_at: DateTime<Utc>,
    ) -> Result<Vec<Enqueue>, PassError> {
        let mut entries = Vec::new();
        for (tenant_id, session) in sessions {
            let below = clickhouse
                .read_session_descendants(tenant_id, session, owner)
                .await
                .map_err(|source| PassError::ReadDescendants { session, source })?;
            entries.extend(related_sessions(tenant_id, below, seen_at));
        }
        Ok(entries)
    }
}

/// The sessions, each with its tenant, whose tool calls' ends in `rows` name a Claude Code Workflow
/// run they started.
fn workflow_launchers(rows: &[CoreRow]) -> BTreeSet<(TenantId, SessionId)> {
    rows.iter()
        .filter_map(|row| match row {
            CoreRow::ToolCallEnd(end)
                if end
                    .header
                    .attributes
                    .contains_key(CLAUDE_CODE_WORKFLOW_RUN_ID_ATTRIBUTE) =>
            {
                Some((end.header.tenant_id, end.session_id))
            }
            _ => None,
        })
        .collect()
}

/// The queue entries for `tenant_id`'s `sessions` that a pass found related to its rows, each
/// queued unended at the pass's `seen_at`.
fn related_sessions(
    tenant_id: TenantId,
    sessions: impl IntoIterator<Item = SessionId>,
    seen_at: DateTime<Utc>,
) -> impl Iterator<Item = Enqueue> {
    sessions.into_iter().map(move |session| Enqueue {
        tenant_id,
        unit: Unit::Session(session),
        seen_at,
        ended: false,
    })
}

/// The root sessions of the Claude Code calls in `rows` that a subagent made: what the root's running
/// total holds past its tree's listed calls is a line of its own, which each of them changes.
fn totalling_sessions(
    rows: &[CoreRow],
    seen_at: DateTime<Utc>,
) -> impl Iterator<Item = Enqueue> + '_ {
    let claude_code = ExtId::from(&HarnessKind::ClaudeCode);
    let roots: BTreeSet<(TenantId, SessionId)> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::LlmCall(call) if claude_code.writes(&call.header.stream) => {
                Some((call.header.tenant_id, call.step.root_session_id?))
            }
            // A session can arrive after its calls. Only now does the tree include them.
            CoreRow::Session(session)
                if session.relation == Some(scry_schema::Relation::Subagent)
                    && claude_code.writes(&session.header.stream) =>
            {
                Some((session.header.tenant_id, session.root_session_id?))
            }
            _ => None,
        })
        .collect();
    roots
        .into_iter()
        .flat_map(move |(tenant_id, root)| related_sessions(tenant_id, [root], seen_at))
}

/// Sessions whose rows can change a root's remainder without naming the root.
fn possible_subagents(rows: &[CoreRow]) -> BTreeMap<TenantId, BTreeSet<SessionId>> {
    let claude = ExtId::from(&HarnessKind::ClaudeCode);
    let mut sessions = BTreeMap::<_, BTreeSet<_>>::new();
    for row in rows {
        if matches!(
            row,
            CoreRow::ClaudeCodeLlmCallEnd(_)
                | CoreRow::ClaudeCodeLlmCallIteration(_)
                | CoreRow::ToolCallEnd(_)
                | CoreRow::UncountedRecord(_)
                | CoreRow::LlmCallOtel(_)
        ) && claude.writes(&row.header().stream)
            && !is_read_by_no_call_line(row)
            && let Some(session) = row.session_id()
        {
            sessions
                .entry(row.header().tenant_id)
                .or_default()
                .insert(session);
        }
    }
    sessions
}

/// Whether no call line reads `row`, though lines read others of its table: a point of a metric other
/// than Claude Code's running total, such as the time a session was worked in, which arrives every
/// minute, or a record that isn't a reply left out for its counts.
fn is_read_by_no_call_line(row: &CoreRow) -> bool {
    match row {
        CoreRow::SessionMetric(point) => point.metric.as_str() != CLAUDE_CODE_SESSION_TOKENS_METRIC,
        CoreRow::ToolCallEnd(end) => end.spawned_session_id.is_none(),
        CoreRow::UncountedRecord(record) => record.reason != UncountedReason::ImplausibleTokens,
        _ => false,
    }
}

/// One tenant's due day `entries` in day order, cut into runs that each span under
/// [`DAYS_PER_PASS`] days, so one statement reads at most a month of calls however far apart the
/// pass's days lie.
fn month_runs(mut entries: Vec<DayEntry>) -> Vec<Vec<DayEntry>> {
    entries.sort_by_key(DayEntry::day);
    let mut runs: Vec<Vec<DayEntry>> = Vec::new();
    for entry in entries {
        let in_last_run = runs
            .last()
            .and_then(|run| run.first())
            .and_then(|first| usize::try_from((entry.day() - first.day()).num_days()).ok())
            .is_some_and(|span| span < DAYS_PER_PASS);
        match runs.last_mut() {
            Some(run) if in_last_run => run.push(entry),
            _ => runs.push(vec![entry]),
        }
    }
    runs
}

/// Queues for the slow thresholds the days whose thresholds count a call on one of `days`, of
/// `tenant`: the days a stored batch's rows, its superseded batches' included, cover, so a call
/// moved or removed changes its old day's too.
async fn queue_slow_threshold_days(
    postgres: &Postgres,
    tenant: TenantId,
    days: &BTreeSet<NaiveDate>,
) -> Result<(), PostgresError> {
    postgres
        .enqueue_days(
            &SLOW_THRESHOLDS_ID,
            SLOW_THRESHOLDS_VERSION,
            tenant,
            &days_counting(days),
            now(),
            false,
        )
        .await
}

/// The days whose slow thresholds count a call on one of `days`: the
/// [`SLOW_THRESHOLD_WINDOW_DAYS`] after each.
fn days_counting(days: &BTreeSet<NaiveDate>) -> BTreeSet<NaiveDate> {
    days.iter()
        .flat_map(|day| day.iter_days().skip(1).take(SLOW_THRESHOLD_WINDOW_DAYS))
        .collect()
}

/// Queues for the slow thresholds, each due at once, every day through tomorrow of every tenant
/// whose thresholds can change: the [`SLOW_THRESHOLD_WINDOW_DAYS`] after each day that holds a
/// stored call, each day that holds a stored threshold, whose calls may all be gone, and
/// tomorrow, which `now`'s calls count toward. A day with neither a call in its window nor a
/// threshold has none to store or remove, so one stray old call queues its own week, not every
/// day since.
pub(crate) async fn queue_every_day(
    stores: &Stores,
    now: DateTime<Utc>,
) -> Result<(), QueueEveryDayError> {
    let tenant_days = stores
        .clickhouse
        .read_slow_threshold_days()
        .await
        .map_err(QueueEveryDayError::ReadDays)?;
    let today = now.date_naive();
    let tomorrow = today.succ_opt().unwrap_or(today);
    for (tenant_id, SlowThresholdDays { calls, thresholds }) in tenant_days {
        let days: BTreeSet<NaiveDate> = days_counting(&calls)
            .into_iter()
            .chain(thresholds)
            .chain([tomorrow])
            .filter(|&day| day <= tomorrow)
            .collect();
        stores
            .postgres
            .enqueue_days(
                &SLOW_THRESHOLDS_ID,
                SLOW_THRESHOLDS_VERSION,
                tenant_id,
                &days,
                now,
                true,
            )
            .await
            .map_err(|source| QueueEveryDayError::Enqueue { tenant_id, source })?;
    }
    Ok(())
}

/// Queuing every day for the slow thresholds failed, at the step the variant names.
#[derive(Debug, Error)]
pub(crate) enum QueueEveryDayError {
    /// Reading each tenant's days with a stored call or threshold failed.
    #[error("cannot read each tenant's days with a stored call or threshold")]
    ReadDays(#[source] ClickHouseError),
    /// Queuing the days of `tenant_id` failed.
    #[error("cannot queue the days of tenant {tenant_id}")]
    Enqueue {
        /// The tenant whose days were queued.
        tenant_id: TenantId,
        /// The Postgres error.
        #[source]
        source: PostgresError,
    },
}

/// What the slow thresholds consumer holds besides its triggers: the UTC date of its pass that
/// last queued every day. Kept in memory, so a start queues every day again.
#[derive(Debug, Default)]
pub(crate) struct SlowThresholdsConsumer(Mutex<Option<NaiveDate>>);

impl SlowThresholdsConsumer {
    /// Whether a pass of `today`'s queued every day.
    fn has_queued_every_day_on(&self, today: NaiveDate) -> bool {
        *self.held() == Some(today)
    }

    /// Records that a pass of `today`'s queued every day.
    fn mark_every_day_queued_on(&self, today: NaiveDate) {
        *self.held() = Some(today);
    }

    fn held(&self) -> MutexGuard<'_, Option<NaiveDate>> {
        // Nothing panics while holding it, and a date left unset only queues every day again.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Whether `row` is the end fact of its unit of `kind`, which settles the unit at once.
const fn ends(row: &CoreRow, kind: UnitKind) -> bool {
    match kind {
        UnitKind::Session => matches!(row, CoreRow::SessionEnd(_)),
        UnitKind::Turn => matches!(row, CoreRow::TurnEnd(_)),
    }
}

/// How one of core's consumers stores each settled session's rows: the storage half of the
/// consumer, one value of the same shape for each of the three, while its triggers (when it
/// settles, what else it queues) stay with [`LinkConsumer`]'s variants.
pub(crate) struct SessionStorage {
    /// Its rule's `INSERT … SELECT` over scry-query's `SESSIONS_PARAM_SQL`.
    sql: LazyLock<String>,
    /// The query that has no row when the rule would store none ([`SessionRule`]'s `source`).
    source: Option<LazyLock<String>>,
    /// The table that keeps each batch's rows apart by generation, whose older batches each
    /// statement deletes once its headers land; none when a merge keeps only the newest row.
    superseded: Option<PurgedTable>,
    /// How it stores sessions in bulk, at startup and after a price edit; none when its rows wait
    /// for the queue.
    bulk: Option<SessionBulk>,
}

impl SessionStorage {
    /// The rule the store runs for a batch of sessions.
    pub(crate) fn rule(&self) -> SessionRule<'_> {
        SessionRule {
            sql: &self.sql,
            source: self.source.as_deref().map(String::as_str),
            superseded: self.superseded,
        }
    }
}

/// What [`LinkConsumer::store_in_bulk`] did: how many sessions it stored, and how it ended.
#[derive(Debug)]
pub(crate) struct BulkOutcome {
    /// The sessions it stored, those stored before a failure included.
    pub(crate) stored_count: usize,
    /// Whether it stored every session it listed, or the step that failed.
    pub(crate) ended: Result<(), StoreBulkError>,
}

/// How a consumer stores sessions in bulk, at startup and after a price edit
/// ([`LinkConsumer::store_in_bulk`]).
struct SessionBulk {
    /// The most sessions one statement stores, which bounds its memory.
    sessions_per_statement: usize,
    /// The sessions whose stored rows no longer match what they were derived from, as `tenant`
    /// and `session` columns; none when nothing but the queue changes them. A re-price stores
    /// again the rows of every consumer that has one ([`LinkConsumer::can_go_stale`]).
    stale: Option<&'static LazyLock<String>>,
    /// Where a new version's backfill cursors start: finished when the bulk lists every session
    /// the consumer stores, so the backfill would queue nothing the bulk doesn't store.
    backfill: BackfillStart,
}

/// Storing a consumer's sessions in bulk, at startup or after a price edit, failed, at the step the
/// variant names.
#[derive(Debug, Error)]
pub enum StoreBulkError {
    /// A pending mutation prevented a bulk batch's delete.
    #[error("cannot wait for the mutations that remove rows")]
    WaitForRowRemovals(#[source] ClickHouseError),
    /// Recording changes to the session's usage failed.
    #[error("cannot record the stored usage")]
    Usage(#[source] PostgresError),
    /// Reading the sessions the consumer stores in bulk failed.
    #[error("cannot read the sessions {consumer} stores in bulk")]
    ReadSessions {
        /// The consumer.
        consumer: LinkerId,
        /// The read's error.
        #[source]
        source: ClickHouseError,
    },
    /// Reading which of a bulk batch's sessions a session purge left to store failed.
    #[error("cannot read which of a bulk batch's sessions {consumer} can still store")]
    ReadExistingSessions {
        /// The consumer.
        consumer: LinkerId,
        /// The read's error.
        #[source]
        source: ClickHouseError,
    },
    /// Taking the settle passes' lock for a bulk batch failed.
    #[error("cannot take the settle passes' lock for a bulk batch")]
    LockSessions(#[source] PostgresError),
    /// Drawing a generation for a bulk batch failed.
    #[error("cannot draw a generation for a bulk batch")]
    DrawGeneration(#[source] PostgresError),
    /// Dequeuing the entries a bulk batch of the consumer's sessions superseded failed.
    #[error("cannot dequeue the entries a bulk batch of {consumer}'s sessions superseded")]
    DequeueSuperseded {
        /// The consumer.
        consumer: LinkerId,
        /// The dequeue's error.
        #[source]
        source: PostgresError,
    },
    /// Storing some of the consumer's sessions failed, each with a statement of its own, after
    /// the rest were stored.
    #[error("cannot store {failed_count} of {consumer}'s sessions in bulk")]
    Store {
        /// The consumer.
        consumer: LinkerId,
        /// The sessions whose statement failed alone.
        failed_count: usize,
        /// The step of the first failed statement's store that failed.
        #[source]
        source: StoreSessionsError,
    },
    /// Releasing the settle passes' lock after a bulk batch failed.
    #[error("cannot release the settle passes' lock after a bulk batch")]
    ReleaseSessions(#[source] PostgresError),
}

/// What a consumer that stores sessions' rows holds besides its triggers, which stay on its
/// [`LinkConsumer`] variant: how it stores them, and the sessions it isolates.
pub(crate) struct SessionConsumer {
    counters: crate::counter::Counters,
    storage: &'static SessionStorage,
    isolated: IsolatedSessions,
    /// Empty for the consumers other than the call lines.
    called: CalledSessions,
    /// Where it tells open pages which sessions it stored; none tells no page.
    live: Option<broadcast::Sender<LiveEvent>>,
}

impl SessionConsumer {
    fn new(storage: &'static SessionStorage) -> Self {
        Self {
            storage,
            counters: crate::counter::Counters::default(),
            isolated: IsolatedSessions::default(),
            called: CalledSessions::default(),
            live: None,
        }
    }
}

/// The sessions of a consumer that stores sessions' rows whose last statement failed: its passes
/// store each with a statement of its own until one succeeds, so a session that keeps failing
/// holds no other back. Kept in memory, so a restart forgets them at the cost of one more failed
/// statement.
#[derive(Debug, Default)]
struct IsolatedSessions(Mutex<BTreeSet<(TenantId, SessionId)>>);

impl IsolatedSessions {
    fn contains(&self, tenant: TenantId, session: SessionId) -> bool {
        self.held().contains(&(tenant, session))
    }

    /// Isolates the sessions of `entries`.
    fn insert(&self, entries: &[QueueEntry]) {
        self.held().extend(entries.iter().filter_map(session_key));
    }

    /// Lets the sessions of `entries` be stored with others again.
    fn remove(&self, entries: &[QueueEntry]) {
        let mut held = self.held();
        for key in entries.iter().filter_map(session_key) {
            held.remove(&key);
        }
    }

    fn held(&self) -> MutexGuard<'_, BTreeSet<(TenantId, SessionId)>> {
        // Nothing panics while holding it, and a set left half-updated only isolates too few.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The sessions whose first model call settled at once ([`LinkConsumer::is_first_call`]). Kept in
/// memory, so a restart settles each session still working once more at once, and never pruned: a
/// session takes about 50 bytes.
#[derive(Debug, Default)]
struct CalledSessions(Mutex<BTreeSet<(TenantId, SessionId)>>);

impl CalledSessions {
    fn contains(&self, tenant: TenantId, session: SessionId) -> bool {
        self.held().contains(&(tenant, session))
    }

    fn extend(&self, sessions: impl Iterator<Item = (TenantId, SessionId)>) {
        self.held().extend(sessions);
    }

    fn held(&self) -> MutexGuard<'_, BTreeSet<(TenantId, SessionId)>> {
        // Nothing panics while holding it.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The tenant and session of a session's entry; `None` for a turn's.
fn session_key(entry: &QueueEntry) -> Option<(TenantId, SessionId)> {
    match entry.unit() {
        Unit::Session(session) => Some((entry.tenant_id(), session)),
        Unit::Turn { .. } => None,
    }
}

/// The units a settle pass failed to link, which stay queued.
#[derive(Default)]
struct UnitFailures {
    failed_count: usize,
    last: Option<(Unit, LinkUnitError)>,
}

impl UnitFailures {
    /// Records that `entries` failed with `error`. The pass returns the last failure, so each
    /// earlier one is logged here.
    fn record(&mut self, entries: &[QueueEntry], error: LinkUnitError) {
        let Some(last) = entries.last() else {
            return;
        };
        self.failed_count += entries.len();
        if let Some((unit, error)) = self.last.replace((last.unit(), error)) {
            debug!(unit = %unit.id(), error = &error as &dyn Error, "unit not linked");
        }
    }

    /// Records that `entries` failed with `error` ([`Self::record`]) and postpones them in the
    /// queue, behind the entries that waited longer, which restarts their longest wait.
    async fn postpone_failed(
        &mut self,
        postgres: &Postgres,
        entries: &[QueueEntry],
        error: LinkUnitError,
    ) -> Result<(), PassError> {
        self.record(entries, error);
        for entry in entries {
            postgres
                .postpone(entry, now())
                .await
                .map_err(PassError::Postpone)?;
        }
        Ok(())
    }

    /// The pass's result: idle, or the last failure of the `due_count` entries it read.
    fn into_result(self, due_count: usize) -> Result<Progress, PassError> {
        match self.last {
            None => Ok(Progress::Idle),
            Some((last_unit, last_error)) => Err(PassError::LinkUnits {
                failed_count: self.failed_count,
                due_count,
                last_unit,
                last_error,
            }),
        }
    }
}

/// One of a consumer version's two cursors over one core table it reads.
pub(crate) struct LinkCursor {
    consumer: Arc<LinkConsumer>,
    table: CoreTable,
    key: CursorKey,
}

impl LinkCursor {
    /// The live and backfill cursor over each table the consumer reads.
    pub(crate) fn for_consumer(consumer: &Arc<LinkConsumer>) -> impl Iterator<Item = Self> {
        consumer.reads().iter().flat_map(move |&table| {
            [CursorPass::Live, CursorPass::Backfill].map(|pass| Self {
                consumer: Arc::clone(consumer),
                table,
                key: CursorKey::Linker {
                    id: consumer.id().clone(),
                    version: consumer.version(),
                    table,
                    pass,
                },
            })
        })
    }

    /// The cursor this loop runs.
    pub(crate) const fn key(&self) -> &CursorKey {
        &self.key
    }

    /// The loop's span.
    pub(crate) fn span(&self) -> Span {
        let consumer = &self.consumer;
        info_span!(
            "link_cursor",
            linker = %consumer.id(),
            version = consumer.version(),
            table = %self.table,
            pass = self.key.pass().as_str(),
        )
    }

    /// Queues the units of the next range, or of a saved plan's range exactly. A backfill
    /// cursor plans only while its linker has fewer than `backfill_queue` backfill entries.
    pub(crate) async fn pass(
        &self,
        stores: &Stores,
        heads: &CachedHeads,
        config: &ServerConfig,
    ) -> Result<Progress, PassError> {
        let Stores {
            clickhouse,
            postgres,
        } = stores;
        let consumer = &*self.consumer;
        let pass = self.key.pass();

        let Some(head) = heads.read_for(stores, &self.key).await? else {
            return Ok(Progress::Idle);
        };
        // Lock the cursor, then rerun its saved plan or plan the next range.
        let locked = postgres
            .lock_linker_cursor(
                consumer.id(),
                consumer.version(),
                self.table,
                pass,
                head.uuid,
            )
            .await
            .map_err(PassError::LockCursor)?;
        let plan = match locked {
            LockedLinkerCursor::Current(LockedCursor::Planned(plan)) => plan,
            LockedLinkerCursor::TableRecreated => {
                postgres
                    .open_linker_cursors(
                        consumer.id(),
                        consumer.version(),
                        self.table,
                        head,
                        consumer.backfill_start(),
                    )
                    .await
                    .map_err(PassError::ReopenCursors)?;
                return Ok(Progress::Advanced);
            }
            LockedLinkerCursor::Current(LockedCursor::Idle(idle)) => {
                let paused = match pass {
                    CursorPass::Live => false,
                    CursorPass::Backfill => {
                        idle.finished()
                            || postgres
                                .backfill_queued(consumer.id(), consumer.version())
                                .await
                                .map_err(PassError::CountBackfill)?
                                >= config.backfill_queue.get()
                    }
                };
                if paused {
                    idle.release().await.map_err(PassError::Release)?;
                    return Ok(Progress::Idle);
                }
                let Some(hi) = head.block_max else {
                    idle.release().await.map_err(PassError::Release)?;
                    return Ok(Progress::Idle);
                };
                let planned = idle
                    .plan(hi, config.backfill_blocks)
                    .await
                    .map_err(PassError::PlanRange)?;
                match planned {
                    Plan::Planned(plan) => plan,
                    Plan::UpToDate(idle) => {
                        idle.release().await.map_err(PassError::Release)?;
                        heads.note_caught_up(&self.key, head).await;
                        return Ok(Progress::Idle);
                    }
                }
            }
        };

        // Queue the units the range's rows touch, and the related ones: the sessions below a late
        // ancestor, or the sessions whose calls a quota sample can bill.
        let rows = clickhouse
            .read_core(self.table, plan.range())
            .await
            .map_err(PassError::ReadCore)?;
        let seen_at = now();
        let mut entries = consumer.enqueues(&rows, seen_at);
        entries.extend(consumer.read_related(clickhouse, &rows, seen_at).await?);
        if !entries.is_empty() {
            postgres
                .enqueue(consumer.id(), consumer.version(), pass, &entries)
                .await
                .map_err(PassError::Enqueue)?;
            consumer.note_calls(&entries);
        }

        // Mark the plan done.
        plan.finish()
            .await
            .map_err(PassError::Finish)?
            .release()
            .await
            .map_err(PassError::Release)?;
        Ok(Progress::Advanced)
    }
}

/// Checks and prepares the link tables before any loop runs: refuses a newer linker version in
/// `core_link`, raises the generation sequence above every stored batch, opens a cursor pair over
/// each table a consumer reads, stores in bulk every session a consumer that stores sessions has
/// never stored at its version and every session whose stored row it lists as stale, then retires
/// every cursor not in `running` and every queue entry of no consumer in `consumers`.
pub(crate) async fn prepare(
    stores: &Stores,
    consumers: &[Arc<LinkConsumer>],
    running: &[CursorKey],
) -> Result<(), ServerError> {
    let Stores {
        clickhouse,
        postgres,
    } = stores;

    // Refuse to run against a newer version's batches.
    let stored = clickhouse
        .linker_versions()
        .await
        .map_err(ServerError::LinkerVersions)?;
    let newer = newer_linkers(stored, consumers);
    if !newer.is_empty() {
        return Err(ServerError::NewerLinkers(newer));
    }

    // Include unmarked facts, which replace by generation even when their headers failed.
    let floor = clickhouse
        .max_link_generation()
        .await
        .map_err(ServerError::LinkGeneration)?;
    postgres
        .raise_generation(floor)
        .await
        .map_err(|source| ServerError::RaiseGeneration { floor, source })?;

    // Open each consumer table's pair; a no-op where a current pair exists.
    let heads = clickhouse
        .read_heads()
        .await
        .map_err(ServerError::ReadHeads)?;
    for consumer in consumers {
        let backfill = consumer.backfill_start();
        for &table in consumer.reads() {
            let head = heads
                .get(SourceTable::Core(table))
                .ok_or(ServerError::MissingTable(table))?;
            postgres
                .open_linker_cursors(consumer.id(), consumer.version(), table, head, backfill)
                .await
                .map_err(|source| ServerError::OpenCursors {
                    linker: consumer.id().clone(),
                    table,
                    source,
                })?;
        }
    }

    // Store each session a consumer has never stored, or stored stale, before any loop or the
    // API reads.
    for consumer in consumers {
        consumer
            .store_in_bulk(stores)
            .await
            .ended
            .map_err(ServerError::StoreBulk)?;
    }

    // Retire older versions' and gone consumers' rows, only after the refusal above.
    let running_consumers: Vec<(LinkerId, u32)> = consumers
        .iter()
        .map(|consumer| (consumer.id().clone(), consumer.version()))
        .collect();
    postgres
        .retire_stale(running, &running_consumers)
        .await
        .map_err(ServerError::RetireStale)
}

/// The consumers in `consumers` whose `stored` version in `core_link` is above the running one;
/// a stored consumer this server doesn't run is ignored.
fn newer_linkers(
    stored: Vec<(LinkerId, u32)>,
    consumers: &[Arc<LinkConsumer>],
) -> Box<[NewerLinker]> {
    stored
        .into_iter()
        .filter_map(|(id, stored)| {
            let running = consumers
                .iter()
                .find(|consumer| consumer.id() == &id)?
                .version();
            (stored > running).then_some(NewerLinker {
                linker: id,
                stored,
                running,
            })
        })
        .collect()
}

/// Stores the call lines of `tenant`'s `session` from its rows as they are now, marked as kept, for
/// a purge that leaves them. The caller keeps the session out of every settle pass.
pub(crate) async fn store_kept_call_lines(
    stores: &Stores,
    tenant: TenantId,
    session: SessionId,
) -> Result<(), StoreCallLinesError> {
    LinkConsumer::call_lines()
        .store_bulk_statement(stores, &KEPT_CALL_LINES_STORAGE, tenant, &[session])
        .await
        .map_err(StoreCallLinesError::Queue)?
        .map_err(StoreCallLinesError::Store)
}

/// Storing one session's call lines failed, at the step the variant names.
#[derive(Debug, Error)]
pub(crate) enum StoreCallLinesError {
    /// Drawing the batch's generation or dequeuing the session's older entries failed.
    #[error("cannot begin the session's batch of call lines")]
    Queue(#[source] StoreBulkError),
    /// The batch's statement failed.
    #[error("cannot store the session's call lines")]
    Store(#[source] StoreSessionsError),
}

/// The server's clock for link queue entries' `seen_at` and for settling; no row's content
/// depends on it.
#[expect(
    clippy::disallowed_methods,
    reason = "the idle timeout needs the server's clock"
)]
pub(crate) fn now() -> DateTime<Utc> {
    Utc::now()
}

#[cfg(test)]
mod tests {
    use scry_pipeline::envelope::OFFSET;
    use scry_schema::{
        EventId, MetricPoint, PointValue, SessionId, SessionMetricRow, StepStatus, TenantId,
        TokenBuckets, TurnEndRow, TurnId, UncountedRecordRow,
    };

    use super::*;
    use crate::fixtures::{RowOrigin, SessionLinker, transcript_record};

    fn consumer() -> Arc<LinkConsumer> {
        Arc::new(LinkConsumer::Linker {
            linker: Arc::new(SessionLinker {
                id: "synthetic.root_session".parse().expect("valid id"),
                related: Related::Nothing,
            }),
            owner: "synthetic".parse().expect("valid id"),
        })
    }

    /// Rows of tenant 1 that `harness` wrote at the epoch.
    fn origin(harness: &str) -> RowOrigin {
        RowOrigin {
            tenant_id: TenantId::from_uuid(uuid::Uuid::from_u128(1)),
            harness: harness.parse().expect("valid kind"),
            ts: DateTime::<Utc>::UNIX_EPOCH,
        }
    }

    fn session_id(n: u8) -> SessionId {
        SessionId::from_bytes([n; 16])
    }

    fn turn_end(origin: &RowOrigin, session: u8, turn: u8) -> CoreRow {
        CoreRow::TurnEnd(Box::new(TurnEndRow {
            header: origin.header(EventId::from_bytes([turn; 16])),
            session_id: session_id(session),
            turn_id: Some(TurnId::from_bytes([turn; 16])),
            end_time: origin.ts,
            status: StepStatus::Ok,
            claude_code_fast_mode_state: None,
            codex_ttft_ms: None,
        }))
    }

    #[test]
    fn queues_only_its_harness_rows_and_marks_end_facts() {
        let at = DateTime::<Utc>::UNIX_EPOCH;
        let (synthetic, other) = (origin("synthetic"), origin("other"));
        let rows = [
            synthetic.session_end(session_id(1)),
            other.session_end(session_id(2)),
            synthetic.session(session_id(3), None),
        ];
        let entries = consumer().enqueues(&rows, at);
        let enqueue = |session: u8, ended: bool| Enqueue {
            tenant_id: TenantId::from_uuid(uuid::Uuid::from_u128(1)),
            unit: Unit::Session(session_id(session)),
            seen_at: at,
            ended,
        };
        assert_eq!(entries, [enqueue(1, true), enqueue(3, false)]);
    }

    #[test]
    fn only_the_end_fact_of_the_units_kind_ends_it() {
        let synthetic = origin("synthetic");
        for (row, kind, ended) in [
            (
                synthetic.session_end(session_id(1)),
                UnitKind::Session,
                true,
            ),
            (synthetic.session_end(session_id(1)), UnitKind::Turn, false),
            (turn_end(&synthetic, 1, 2), UnitKind::Turn, true),
            (turn_end(&synthetic, 1, 2), UnitKind::Session, false),
            (
                synthetic.session(session_id(1), None),
                UnitKind::Session,
                false,
            ),
            (
                synthetic.session(session_id(1), None),
                UnitKind::Turn,
                false,
            ),
        ] {
            assert_eq!(ends(&row, kind), ended, "{} as {kind:?}", row.table());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_page_wakes_the_loop_and_the_last_restores_the_background_rule() {
        use crate::repeat::{IdleWait, repeat};
        use tokio::time::sleep;
        use tokio_util::sync::CancellationToken;

        let config = ServerConfig::default();
        let consumer = LinkConsumer::call_lines();
        let background = SettleRule::IdleCapped {
            idle: Duration::from_mins(1),
            wait_max: Duration::from_mins(4),
        };
        let watched = SettleRule::IdleCapped {
            idle: Duration::from_secs(3),
            wait_max: Duration::from_secs(6),
        };
        let cancel = CancellationToken::new();
        let (pages, open_pages) = tokio::sync::watch::channel(0);
        let count = pages.subscribe();
        let (send, mut passes) = tokio::sync::mpsc::channel(1);
        let looped = tokio::spawn(repeat(
            cancel.clone(),
            consumer.poll_interval(&config),
            IdleWait::Settle {
                open_pages,
                after: None,
            },
            move || {
                let (rule, _) = consumer.settle_rule(&config, *count.borrow() > 0);
                send.try_send(rule).expect("one pass at a time");
                async { Ok::<_, PassError>(Progress::Idle) }
            },
            |_| (),
        ));
        sleep(Duration::from_secs(59)).await;
        assert_eq!(passes.try_recv(), Ok(background));
        sleep(Duration::from_millis(1200)).await;
        assert_eq!(passes.try_recv(), Ok(background));

        pages.send_replace(1);
        sleep(Duration::from_millis(100)).await;
        assert_eq!(passes.try_recv(), Ok(watched), "interrupts even a new wait");
        pages.send_replace(2);
        sleep(Duration::from_secs(1)).await;
        pages.send_replace(1);
        sleep(Duration::from_secs(1)).await;
        assert!(passes.is_empty());
        sleep(Duration::from_secs(1)).await;
        assert_eq!(passes.try_recv(), Ok(watched));

        pages.send_replace(0);
        sleep(Duration::from_secs(1)).await;
        pages.send_replace(1);
        sleep(Duration::from_secs(1)).await;
        assert!(passes.is_empty(), "a reconnect doesn't buy an extra pass");
        sleep(Duration::from_secs(1)).await;
        assert_eq!(passes.try_recv(), Ok(watched));
        pages.send_replace(0);
        sleep(Duration::from_secs(59)).await;
        assert!(passes.is_empty());
        sleep(Duration::from_secs(1)).await;
        assert_eq!(passes.try_recv(), Ok(background));
        cancel.cancel();
        looped.await.expect("stops");
    }

    #[test]
    fn a_page_caps_linkers_and_session_batches_and_keeps_their_input_order() {
        let config = ServerConfig::default();
        let idle = Duration::from_secs(3);
        let wait_max = Duration::from_secs(6);
        let capped = (SettleRule::IdleCapped { idle, wait_max }, SESSIONS_PER_PASS);
        assert_eq!(consumer().settle_rule(&config, true), capped);
        assert_eq!(
            LinkConsumer::call_lines().settle_rule(&config, true),
            capped
        );
        for consumer in [LinkConsumer::session_facts(), LinkConsumer::session_steps()] {
            assert_eq!(
                consumer.settle_rule(&config, true),
                (
                    SettleRule::AfterInputs {
                        idle,
                        wait_max,
                        inputs: SessionInputs {
                            source: &CALL_LINES_ID,
                            source_idle: idle,
                            source_wait_max: wait_max,
                            exempt: &CORE_CONSUMER_IDS,
                        },
                    },
                    SESSIONS_PER_PASS
                ),
            );
        }
        let days = LinkConsumer::slow_thresholds();
        assert_eq!(
            days.settle_rule(&config, true),
            days.settle_rule(&config, false)
        );
    }

    #[test]
    fn only_a_linker_of_codex_span_traces_caps_its_wait_in_the_background() {
        let config = ServerConfig::default();
        let idle = SettleRule::Idle(config.idle);
        let capped = SettleRule::IdleCapped {
            idle: config.idle,
            wait_max: config.codex_span_wait_max,
        };
        for (related, rule) in [
            (Related::Nothing, idle),
            (Related::SessionAncestors, idle),
            (Related::CodexSpanTraces, capped),
        ] {
            let consumer = LinkConsumer::Linker {
                linker: Arc::new(SessionLinker {
                    id: "synthetic.root_session".parse().expect("valid id"),
                    related,
                }),
                owner: "synthetic".parse().expect("valid id"),
            };
            assert_eq!(
                consumer.settle_rule(&config, false),
                (rule, usize::MAX),
                "{related:?}"
            );
        }
    }

    #[test]
    fn the_session_facts_and_steps_wait_for_due_call_lines_and_ended_linker_entries() {
        let seconds = Duration::from_secs;
        let config = ServerConfig {
            call_lines_idle: seconds(1),
            call_lines_wait_max: seconds(2),
            session_facts_idle: seconds(3),
            session_facts_wait_max: seconds(4),
            session_steps_idle: seconds(5),
            session_steps_wait_max: seconds(6),
            slow_thresholds_idle: seconds(7),
            slow_thresholds_wait_max: seconds(8),
            ..ServerConfig::default()
        };
        let after_inputs = |idle, wait_max| SettleRule::AfterInputs {
            idle: seconds(idle),
            wait_max: seconds(wait_max),
            inputs: SessionInputs {
                source: &CALL_LINES_ID,
                source_idle: seconds(1),
                source_wait_max: seconds(2),
                exempt: &CORE_CONSUMER_IDS,
            },
        };
        let capped = |idle, wait_max| SettleRule::IdleCapped {
            idle: seconds(idle),
            wait_max: seconds(wait_max),
        };
        for (consumer, rule) in [
            (
                LinkConsumer::call_lines(),
                (capped(1, 2), SESSIONS_PER_PASS),
            ),
            (
                LinkConsumer::session_facts(),
                (after_inputs(3, 4), SESSIONS_PER_PASS),
            ),
            (
                LinkConsumer::session_steps(),
                (after_inputs(5, 6), SESSIONS_PER_PASS),
            ),
            (
                LinkConsumer::slow_thresholds(),
                (capped(7, 8), DAYS_PER_PASS),
            ),
        ] {
            assert_eq!(
                consumer.settle_rule(&config, false),
                rule,
                "{}",
                consumer.id()
            );
        }
        let exempt: Vec<&LinkerId> = CORE_CONSUMER_IDS.iter().collect();
        assert_eq!(
            exempt,
            [
                &*CALL_LINES_ID,
                &*SESSION_FACTS_ID,
                &*SESSION_STEPS_ID,
                &*SLOW_THRESHOLDS_ID
            ],
            "core's consumers' ended entries hold no entry back"
        );
    }

    #[test]
    fn only_the_priced_consumers_can_go_stale() {
        let stale: Vec<LinkerId> = LinkConsumer::core()
            .into_iter()
            .filter(LinkConsumer::can_go_stale)
            .map(|consumer| consumer.id().clone())
            .collect();
        assert_eq!(stale, [SESSION_FACTS_ID.clone(), SESSION_STEPS_ID.clone()]);
    }

    #[test]
    fn only_the_session_facts_settle_a_session_at_once_on_its_own_row() {
        let synthetic = origin("synthetic");
        for (row, call_lines, session_facts, session_steps) in [
            (synthetic.session(session_id(1), None), false, true, false),
            (synthetic.session_end(session_id(1)), true, true, true),
            (turn_end(&synthetic, 1, 2), false, false, false),
        ] {
            assert_eq!(
                (
                    LinkConsumer::call_lines().settles_at_once(&row),
                    LinkConsumer::session_facts().settles_at_once(&row),
                    LinkConsumer::session_steps().settles_at_once(&row)
                ),
                (call_lines, session_facts, session_steps),
                "{}",
                row.table()
            );
        }
    }

    #[test]
    fn a_late_tool_result_can_identify_a_missing_subagent() {
        assert!(
            LinkConsumer::call_lines()
                .reads()
                .contains(&CoreTable::ToolCallEnd)
        );
    }

    #[test]
    fn a_late_subagent_session_changes_which_calls_the_root_subtracts() {
        let mut row = origin("claude-code").session(session_id(3), Some(session_id(2)));
        if let CoreRow::Session(session) = &mut row {
            session.root_session_id = Some(session_id(2));
            session.relation = Some(scry_schema::Relation::Subagent);
        }
        let roots: Vec<_> = totalling_sessions(&[row], DateTime::UNIX_EPOCH)
            .map(|entry| entry.unit)
            .collect();
        assert_eq!(roots, [Unit::Session(session_id(2))]);
    }

    #[test]
    fn a_claude_code_subagents_call_queues_the_root_whose_running_total_counts_it() {
        let at = DateTime::<Utc>::UNIX_EPOCH;
        let call = |harness: &str, root: Option<u8>| {
            let mut row = origin(harness).llm_call(
                EventId::from_bytes([1; 16]),
                session_id(1),
                None,
                TokenBuckets::default(),
            );
            if let CoreRow::LlmCall(call) = &mut row {
                call.step.root_session_id = root.map(session_id);
            }
            row
        };
        let rows = [
            call("claude-code", Some(2)),
            call("claude-code", Some(2)),
            call("claude-code", None),
            call("codex", Some(3)),
        ];
        let roots: Vec<Unit> = totalling_sessions(&rows, at)
            .map(|entry| entry.unit)
            .collect();
        assert_eq!(roots, [Unit::Session(session_id(2))]);
    }

    #[test]
    fn a_running_totals_point_and_a_refused_reply_queue_their_sessions_call_lines() {
        let claude_code = origin("claude-code");
        let uncounted = |reason| {
            CoreRow::UncountedRecord(Box::new(UncountedRecordRow {
                header: claude_code.header(EventId::from_bytes([1; 16])),
                session_id: Some(session_id(1)),
                record_kind: None,
                llm_call_id: None,
                reason,
                file: None,
                line: None,
                source_offset: None,
            }))
        };
        let point = |metric: &str| {
            CoreRow::SessionMetric(Box::new(SessionMetricRow {
                header: claude_code.header(EventId::from_bytes([1; 16])),
                session_id: session_id(1),
                metric: metric.parse().expect("a valid name"),
                point: MetricPoint::Gauge,
                value: PointValue(1.0),
                metric_attributes: BTreeMap::new(),
            }))
        };
        let queued = |row: CoreRow| {
            LinkConsumer::call_lines()
                .enqueues(&[row], DateTime::UNIX_EPOCH)
                .len()
        };
        assert_eq!(queued(point(CLAUDE_CODE_SESSION_TOKENS_METRIC)), 1);
        assert_eq!(queued(point("claude_code.active_time.total")), 0);
        assert_eq!(queued(uncounted(UncountedReason::ImplausibleTokens)), 1);
        assert_eq!(queued(uncounted(UncountedReason::Damaged)), 0);
        let children = possible_subagents(&[uncounted(UncountedReason::ImplausibleTokens)]);
        assert_eq!(
            children.values().flatten().copied().collect::<Vec<_>>(),
            [session_id(1)]
        );
        assert!(possible_subagents(&[uncounted(UncountedReason::Damaged)]).is_empty());
    }

    #[test]
    fn only_a_sessions_first_call_settles_its_call_lines_at_once() {
        let synthetic = origin("synthetic");
        let call = |session: u8, call: u8| {
            synthetic.llm_call(
                EventId::from_bytes([call; 16]),
                session_id(session),
                None,
                TokenBuckets::default(),
            )
        };
        let consumer = LinkConsumer::call_lines();
        let made = call(1, 1).header().ts;
        let queue = |consumer: &LinkConsumer, rows: &[CoreRow], seen_at| -> Vec<bool> {
            let entries = consumer.enqueues(rows, seen_at);
            let again = consumer.enqueues(rows, seen_at);
            assert_eq!(entries, again, "a pass that failed queues the same");
            consumer.note_calls(&entries);
            entries.iter().map(|entry| entry.ended).collect()
        };
        let rows = [turn_end(&synthetic, 1, 2), call(1, 1), call(1, 2)];
        assert_eq!(queue(&consumer, &rows, made), [false, true, true]);
        assert_eq!(
            queue(&consumer, &[call(1, 3), call(2, 4)], made),
            [false, true]
        );
        let replayed_at = made + TimeDelta::days(1);
        assert_eq!(queue(&consumer, &[call(3, 5)], replayed_at), [false]);
        for other in [LinkConsumer::session_facts(), LinkConsumer::session_steps()] {
            assert_eq!(
                queue(&other, &[call(4, 6)], made),
                [false],
                "{}",
                other.id()
            );
        }
    }

    #[test]
    fn slow_threshold_runs_span_at_most_31_days_from_their_first_day() {
        let entry = |days| DayEntry::for_test(NaiveDate::default() + TimeDelta::days(days));
        let due = [31, 61, 30, 0, 90].map(entry);
        assert_eq!(
            month_runs(due.into()),
            [
                vec![entry(0), entry(30)],
                vec![entry(31), entry(61)],
                vec![entry(90)],
            ]
        );
    }

    #[test]
    fn a_calls_day_counts_toward_the_7_days_after_it_and_no_other() {
        let day = |text: &str| -> NaiveDate { text.parse().expect("a date") };
        let counted: Vec<NaiveDate> = days_counting(&[day("2026-11-01")].into())
            .into_iter()
            .collect();
        assert_eq!(
            counted,
            [
                "2026-11-02",
                "2026-11-03",
                "2026-11-04",
                "2026-11-05",
                "2026-11-06",
                "2026-11-07",
                "2026-11-08"
            ]
            .map(day)
        );
        // Two days a week apart count toward the days after each, once.
        let counted = days_counting(&[day("2026-11-01"), day("2026-11-08")].into());
        assert_eq!(
            (counted.first(), counted.last(), counted.len()),
            (Some(&day("2026-11-02")), Some(&day("2026-11-15")), 14)
        );
    }

    #[test]
    fn only_the_first_pass_of_a_utc_date_queues_every_day() {
        let consumer = SlowThresholdsConsumer::default();
        let (today, tomorrow) = (
            "2026-11-11".parse().expect("a date"),
            "2026-11-12".parse().expect("a date"),
        );
        assert!(
            !consumer.has_queued_every_day_on(today),
            "a start queues them"
        );
        consumer.mark_every_day_queued_on(today);
        assert!(consumer.has_queued_every_day_on(today));
        assert!(!consumer.has_queued_every_day_on(tomorrow));
    }

    #[test]
    fn the_slow_thresholds_read_no_row_and_store_no_session() {
        let thresholds = LinkConsumer::slow_thresholds();
        let row = origin("synthetic").session_end(session_id(1));
        assert_eq!(thresholds.reads(), []);
        assert!(thresholds.storage().is_none());
        assert_eq!(thresholds.enqueues(&[row], DateTime::UNIX_EPOCH), []);
    }

    #[test]
    fn each_core_consumer_uses_the_version_of_its_storage_rule() {
        assert_eq!(LinkConsumer::call_lines().version(), CALL_LINES_VERSION);
        assert_eq!(
            LinkConsumer::session_facts().version(),
            SESSION_FACTS_VERSION
        );
        assert_eq!(
            LinkConsumer::session_steps().version(),
            SESSION_STEPS_VERSION
        );
        assert_eq!(
            LinkConsumer::slow_thresholds().version(),
            SLOW_THRESHOLDS_VERSION
        );
    }

    #[test]
    fn refuses_only_a_stored_version_above_a_running_linkers() {
        let linker = |id: &str| -> LinkerId { id.parse().expect("valid id") };
        let running = linker("synthetic.root_session");
        // The fake runs version 1.
        for (stored, newer) in [
            (vec![(running.clone(), 2)], vec![(running.clone(), 2)]),
            (vec![(running.clone(), 1)], vec![]),
            (vec![(running, 0)], vec![]),
            (vec![(linker("other.root_session"), 5)], vec![]),
        ] {
            let expected: Vec<NewerLinker> = newer
                .into_iter()
                .map(|(linker, stored)| NewerLinker {
                    linker,
                    stored,
                    running: 1,
                })
                .collect();
            assert_eq!(*newer_linkers(stored, &[consumer()]), *expected);
        }
    }

    #[test]
    fn the_refusal_names_each_newer_linker_and_both_versions() {
        let newer = |id: &str, stored| NewerLinker {
            linker: id.parse().expect("valid id"),
            stored,
            running: 1,
        };
        let refusal = ServerError::NewerLinkers(Box::new([
            newer("synthetic.root_session", 3),
            newer("other.turns", 2),
        ]));
        assert_eq!(
            refusal.to_string(),
            "core_link holds newer linker versions than this server runs: \
             synthetic.root_session 3 (runs 1), other.turns 2 (runs 1)"
        );
    }

    #[test]
    fn two_cursors_per_table_read() {
        let keys: Vec<(CoreTable, CursorPass)> = LinkCursor::for_consumer(&consumer())
            .map(|cursor| (cursor.table, cursor.key().pass()))
            .collect();
        assert_eq!(
            keys,
            [
                (CoreTable::Session, CursorPass::Live),
                (CoreTable::Session, CursorPass::Backfill),
                (CoreTable::SessionEnd, CursorPass::Live),
                (CoreTable::SessionEnd, CursorPass::Backfill),
            ]
        );
    }

    /// The message of `id` at `offset` in its file, whose own record is at `raw_ref`.
    fn message_at(id: u8, offset: u64, raw_ref: RawRef) -> MessageRow {
        let mut header = origin("synthetic").header(EventId::from_bytes([id; 16]));
        header.raw_ref = raw_ref;
        crate::stored_tests::transcript_message(
            header,
            session_id(1),
            None,
            MessageRole::User,
            &format!("m-{id}"),
            offset,
        )
    }

    #[test]
    fn the_window_keeps_the_first_own_record_at_the_least_offset() {
        let record = |block| RawRef {
            table: RawTable::Logs,
            block,
            offset: 0,
        };
        // File order and arrival order differ, and the first own line landed twice.
        let related = message_at(1, 10, record(4));
        let own = [
            message_at(2, 50, record(1)),
            message_at(3, 20, record(3)),
            message_at(3, 20, record(2)),
            message_at(4, 60, record(5)),
            message_at(5, 40, record(6)),
        ];
        let mut file = FileMessages {
            messages: vec![&related],
            assistant_offset: None,
            session_record: Some(record(7)),
            own: None,
        };
        for message in &own {
            file.messages.push(message);
            file.add_own(message, message.source_offset.expect("a file message"));
        }
        let bounds = file.own.expect("the unit has messages");
        assert_eq!(bounds.first.header.raw_ref, record(3));
        assert_eq!(bounds.last_offset, 60);
        assert_eq!(
            file.ends(),
            [1, 3, 4, 5, 6, 7].map(|block| RawPosition::from(record(block)))
        );
    }

    // An empty URL fails before any network I/O, so the error identifies the first read.
    fn offline_clickhouse() -> ClickHouse {
        use scry_store::{ClickHouseConfig, DatabaseName, Password, Target};

        ClickHouse::new(
            &ClickHouseConfig {
                url: String::new(),
                user: String::new(),
                password: Password::new(""),
                reader_password: Password::new(""),
                feature_password: Password::new(""),
                postgres_host: String::new(),
                postgres_port: 0,
            },
            DatabaseName::for_target(&Target::Install),
        )
    }

    fn file_message(id: u8, offset: u64) -> MessageRow {
        let record = RawRef {
            table: RawTable::Logs,
            block: 1,
            offset: u64::from(id),
        };
        message_at(id, offset, record)
    }

    #[tokio::test]
    async fn a_shared_turn_needs_its_sessions_before_its_rows() {
        use scry_pipeline::Harness as _;

        let clickhouse = offline_clickhouse();
        let tenant = origin("synthetic").tenant_id;
        let session = session_id(1);
        let unit = Unit::Turn {
            session,
            turn: TurnId::from_bytes([2; 16]),
        };
        let shared = scry_harness_claude_code::ClaudeCode::default()
            .linkers()
            .into_iter()
            .find(|linker| linker.id().as_str() == scry_schema::CLAUDE_CODE_RUN_HASH_LINKER)
            .expect("the run-hash linker");
        assert!(matches!(
            LinkConsumer::read_unit_rows(&clickhouse, &*shared, tenant, unit).await,
            Err(LinkUnitError::ReadTurnSessions(_))
        ));
        let LinkConsumer::Linker { linker, .. } = &*consumer() else {
            unreachable!("the synthetic session linker");
        };
        assert!(matches!(
            LinkConsumer::read_unit_rows(&clickhouse, &**linker, tenant, Unit::Session(session))
                .await,
            Err(LinkUnitError::ReadUnit(_))
        ));
    }

    #[tokio::test]
    async fn a_failed_range_read_fails_the_unit_instead_of_reporting_a_byte_limit() {
        let message = file_message(1, 10);
        let file = FileMessages {
            messages: vec![&message],
            assistant_offset: None,
            session_record: None,
            own: None,
        };
        let range = FileRange {
            stream: &message.header.stream,
            paths: &["transcript.jsonl".parse().expect("valid path")],
            offsets: 0..=10,
        };
        let read = LinkConsumer::read_range_lines(
            &offline_clickhouse(),
            message.header.tenant_id,
            message.session_id,
            &file,
            &range,
            ReadTimes::Within(DateTime::UNIX_EPOCH..=DateTime::UNIX_EPOCH),
            ReadBounds::LOOP.raw_bytes_max,
        )
        .await;
        assert!(matches!(read, Err(LinkUnitError::ReadRawLines(_))));
    }

    #[tokio::test]
    async fn only_messages_with_file_offsets_need_assistant_context() {
        let clickhouse = offline_clickhouse();
        let tenant = origin("synthetic").tenant_id;
        let mut message = file_message(1, 10);
        message.source_offset = None;
        let without_offset = [CoreRow::Message(Box::new(message))];
        let with_offset = [CoreRow::Message(Box::new(file_message(2, 10)))];
        let read = |rows| {
            LinkConsumer::read_messages_since_last_assistant(
                &clickhouse,
                tenant,
                rows,
                ReadBounds::LOOP,
            )
        };
        let related = read(&without_offset).await.expect("no lookup needed");
        assert_eq!(related.expect("within bounds"), []);
        assert!(matches!(
            read(&with_offset).await,
            Err(LinkUnitError::ReadMessagesSinceLastAssistant(_))
        ));
    }

    #[tokio::test]
    async fn raw_reads_start_at_the_file_unless_an_assistant_precedes_the_unit() {
        let clickhouse = offline_clickhouse();
        let tenant = origin("synthetic").tenant_id;
        let streams = ["synthetic.transcript".parse().expect("valid stream")];
        let other = ["other.transcript".parse().expect("valid stream")];
        let own = [CoreRow::Message(Box::new(file_message(2, 20)))];
        let user = [CoreRow::Message(Box::new(file_message(1, 10)))];
        let mut message = file_message(1, 10);
        message.role = MessageRole::Assistant;
        let assistant = [CoreRow::Message(Box::new(message))];
        let read = |selected, rows, related| {
            LinkConsumer::read_raw_lines(
                &clickhouse,
                tenant,
                selected,
                rows,
                related,
                ReadBounds::LOOP,
            )
        };
        for empty in [
            read(&streams, &[], &user).await,
            read(&other, &own, &[]).await,
        ] {
            let read = empty
                .expect("no matching unit message")
                .expect("within bounds");
            assert_eq!(read.lines, []);
            assert_eq!(read.marks, []);
        }
        assert!(matches!(
            read(&streams, &own, &user).await,
            Err(LinkUnitError::ReadSessionFirstRecords(_))
        ));
        assert!(matches!(
            read(&streams, &own, &assistant).await,
            Err(LinkUnitError::ReadRawLines(_))
        ));
    }

    // A message's line stands only when the record kept at its offset is its own: another
    // record there, as another host's line at the same path in an earlier block, or none fails,
    // while a message stored twice, from a line captured twice, needs one of its records kept.
    #[test]
    fn a_messages_line_stands_only_when_its_own_record_is_kept() {
        let object = r#"{"a":1}"#;
        let at = |block, offset: u64| {
            let mut record = transcript_record(
                offset,
                1,
                DateTime::UNIX_EPOCH,
                object,
                &[(OFFSET, &offset.to_string())],
            );
            record.block = block;
            record
        };
        let raw_ref = |block, offset| RawRef {
            table: RawTable::Logs,
            block,
            offset,
        };
        let (own, earlier) = (at(2, 10), at(1, 10));
        let cases = [
            (
                "its own record",
                vec![own.clone()],
                vec![message_at(1, 10, raw_ref(2, 10))],
                None,
            ),
            (
                "another record before its own",
                vec![earlier.clone(), own.clone()],
                vec![message_at(1, 10, raw_ref(2, 10))],
                Some(raw_ref(2, 10)),
            ),
            (
                "no record",
                Vec::new(),
                vec![message_at(1, 10, raw_ref(2, 10))],
                Some(raw_ref(2, 10)),
            ),
            (
                "a message stored from each capture",
                vec![earlier, own],
                vec![
                    message_at(1, 10, raw_ref(2, 10)),
                    message_at(1, 10, raw_ref(1, 10)),
                ],
                None,
            ),
        ];
        for (case, records, messages, unkept) in cases {
            let file = FileMessages {
                messages: messages.iter().collect(),
                ..FileMessages::default()
            };
            let lines = SessionLines::new(session_id(1), records);
            assert_eq!(
                file.unkept_message(&lines)
                    .map(|message| message.header.raw_ref),
                unkept,
                "{case}"
            );
        }
    }

    /// Whether the file lines `records` hold every line of `range` ([`check_contiguous`]).
    fn check(records: Vec<RawRecord>, range: &RangeInclusive<u64>) -> Result<(), WindowGap> {
        let session = SessionId::from_bytes([1; 16]);
        check_contiguous(SessionLines::new(session, records).lines(), range)
    }

    // Lines that hold every byte of their range, each a JSON object, stand; any gap, a range
    // whose ends they miss, or a line whose length its record doesn't tell, fails the check.
    #[test]
    fn a_windowed_reads_lines_stand_only_when_they_hold_every_byte_of_the_range() {
        // `{"a":1}` is 7 bytes, so with its newline the next line starts 8 bytes on.
        let object = r#"{"a":1}"#;
        let lines = [
            transcript_record(10, 1, DateTime::UNIX_EPOCH, object, &[(OFFSET, "10")]),
            transcript_record(18, 1, DateTime::UNIX_EPOCH, object, &[(OFFSET, "18")]),
            transcript_record(26, 1, DateTime::UNIX_EPOCH, object, &[(OFFSET, "26")]),
        ];
        assert_eq!(check(lines.to_vec(), &(10..=26)), Ok(()));

        let cases: [(&str, Vec<RawRecord>, RangeInclusive<u64>, WindowGap); 7] = [
            (
                "a line missing between",
                vec![
                    transcript_record(10, 1, DateTime::UNIX_EPOCH, object, &[(OFFSET, "10")]),
                    transcript_record(26, 1, DateTime::UNIX_EPOCH, object, &[(OFFSET, "26")]),
                ],
                10..=26,
                WindowGap::NotContiguous,
            ),
            (
                "a blank line between",
                vec![
                    transcript_record(10, 1, DateTime::UNIX_EPOCH, object, &[(OFFSET, "10")]),
                    transcript_record(19, 1, DateTime::UNIX_EPOCH, object, &[(OFFSET, "19")]),
                ],
                10..=19,
                WindowGap::NotContiguous,
            ),
            (
                "the range's first line missing",
                lines[1..].to_vec(),
                10..=26,
                WindowGap::NotContiguous,
            ),
            (
                "the range's last line missing",
                lines[..2].to_vec(),
                10..=26,
                WindowGap::NotContiguous,
            ),
            ("no line", Vec::new(), 10..=26, WindowGap::NotContiguous),
            (
                "an oversized line's placeholder",
                vec![
                    transcript_record(
                        10,
                        1,
                        DateTime::UNIX_EPOCH,
                        "",
                        &[(OFFSET, "10"), (OVERSIZED, "9000000")],
                    ),
                    transcript_record(18, 1, DateTime::UNIX_EPOCH, object, &[(OFFSET, "18")]),
                ],
                10..=18,
                WindowGap::LengthUnknown,
            ),
            // A line that isn't UTF-8 is stored base64-encoded, which holds no `{`.
            (
                "a base64 body",
                vec![
                    transcript_record(10, 1, DateTime::UNIX_EPOCH, "eyJhIjox", &[(OFFSET, "10")]),
                    transcript_record(19, 1, DateTime::UNIX_EPOCH, object, &[(OFFSET, "19")]),
                ],
                10..=19,
                WindowGap::LengthUnknown,
            ),
        ];
        for (case, lines, range, gap) in cases {
            assert_eq!(check(lines, &range), Err(gap), "{case}");
        }
    }

    // Each fallback mark names its own cause: a byte gap, a line of unknown length, or a record
    // at a message's offset that isn't the message's own, the lines contiguous.
    #[test]
    fn a_windows_lines_fall_back_with_the_mark_of_their_own_cause() {
        let object = r#"{"a":1}"#;
        let at = |block, offset: u64, body: &str, attributes: &[(&str, &str)]| {
            let offset_text = offset.to_string();
            let attributes = [&[(OFFSET, offset_text.as_str())][..], attributes].concat();
            let mut record = transcript_record(offset, 1, DateTime::UNIX_EPOCH, body, &attributes);
            record.block = block;
            record
        };
        let raw_ref = |offset| RawRef {
            table: RawTable::Logs,
            block: 2,
            offset,
        };
        let messages = [
            message_at(1, 10, raw_ref(10)),
            message_at(2, 26, raw_ref(26)),
        ];
        let cases = [
            (
                "its own lines, contiguous",
                vec![
                    at(2, 10, object, &[]),
                    at(2, 18, object, &[]),
                    at(2, 26, object, &[]),
                ],
                None,
            ),
            (
                "a byte gap",
                vec![at(2, 10, object, &[]), at(2, 26, object, &[])],
                Some(MarkKind::RawLinesNotContiguous),
            ),
            (
                "a line of unknown length",
                vec![
                    at(2, 10, object, &[]),
                    at(2, 18, "", &[(OVERSIZED, "9000000")]),
                    at(2, 26, object, &[]),
                ],
                Some(MarkKind::RawLinesLengthUnknown),
            ),
            (
                "another record at a message's offset",
                vec![
                    at(1, 10, object, &[]),
                    at(2, 18, object, &[]),
                    at(2, 26, object, &[]),
                ],
                Some(MarkKind::RawLineRecordMismatch),
            ),
            // A message whose own record isn't kept marks the window not contiguous whenever
            // the lines fail the check too, whatever their own failure.
            (
                "a message's line missing beside a line of unknown length",
                vec![
                    at(2, 10, "", &[(OVERSIZED, "9000000")]),
                    at(2, 18, object, &[]),
                ],
                Some(MarkKind::RawLinesNotContiguous),
            ),
            (
                "another record at a message's offset beside a line of unknown length",
                vec![
                    at(1, 10, object, &[]),
                    at(2, 18, "", &[(OVERSIZED, "9000000")]),
                    at(2, 26, object, &[]),
                ],
                Some(MarkKind::RawLinesNotContiguous),
            ),
        ];
        for (case, records, mark) in cases {
            let file = FileMessages {
                messages: messages.iter().collect(),
                assistant_offset: Some(10),
                ..FileMessages::default()
            };
            let lines = SessionLines::new(session_id(1), records);
            assert_eq!(
                file.window_gap(&lines, 26).map(WindowGap::mark),
                mark,
                "{case}"
            );
        }
    }

    // The window holds for JSONL file streams only: a contiguous file whose lines aren't JSON
    // objects never passes the check, so its range is read without the window.
    #[test]
    fn a_file_of_lines_that_arent_json_objects_is_read_without_the_window() {
        let lines = vec![
            transcript_record(0, 1, DateTime::UNIX_EPOCH, "plain text", &[(OFFSET, "0")]),
            transcript_record(11, 1, DateTime::UNIX_EPOCH, "more text", &[(OFFSET, "11")]),
        ];
        assert_eq!(check(lines, &(0..=11)), Err(WindowGap::LengthUnknown));
    }
}
