//! Purge's store calls.
//!
//! A session's rows, a secret's tagged records and matches, and the partitions a purge rewrites
//! in ClickHouse; the purges' audit rows, the matches' places and the partitions to rewrite in
//! Postgres. A purge is a replay run, so its steps and progress are the replay module's.
#![expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse query parameters are spelled {name:Type}"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::Range;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use clickhouse::query::Query;
use clickhouse::{RowOwned, RowRead};
use scry_pipeline::{RawRecord, RawSignal};
use scry_schema::{
    CoreRow, CoreTable, EventId, ExtId, HarnessKind, LinkRow, PipelineRangeRow, RawRef, RawTable,
    SECRET_PREFIX, SessionBlockRow, SessionColumn, SessionId, TenantId,
};
use sqlx::FromRow;
use thiserror::Error;
use uuid::Uuid;

use crate::clickhouse::raw::{self, RawRow};
use crate::clickhouse::{
    BLOCK_RANGE, IDS, IDS_PER_QUERY, SESSIONS, call_sessions_sql, refusal_code,
};
use crate::postgres::{LockKey, XACT_LOCK_SQL};
use crate::server::replay::{
    ListedBlock, ReplayId, ReplayKey, ReplayScope, ReplayStall, ReplayStep, ReplayTrigger,
    ReplayTriggerKind, STEP_COUNTS, StartedReplay, block_steps,
};
use crate::server::{deleted, expiry};
use crate::{BlockRange, ClickHouse, ClickHouseError, Postgres, PostgresError, RawRead};

/// The tables a certified match plan reads whose rows its views join by `event_id` alone, across
/// sessions. Each certificate in scry-server's `monitors::match_history::CERTIFICATES` that pins a
/// view joining another table adds it here.
const MONITOR_MATCH_INPUT_TABLES: [&str; 7] = [
    "core_tool_call",
    "core_tool_call_end",
    "core_codex_tool_call_item",
    "core_codex_tool_call_cell",
    "core_llm_call",
    "core_llm_call_otel",
    "core_claude_code_llm_call_end",
];

/// The byte each byte of a masked match becomes: one ASCII byte, so the field keeps its length
/// and every tag's byte range stays true.
const MASK: char = '*';

/// The most raw records one delete or partition read names: a (block, offset) pair costs about
/// 30 bytes as a form field, so this stays under the server's 128 KiB field cap.
const REFS_PER_QUERY: usize = 2000;

/// The most matches one masking `UPDATE` names. Each nests one `overlay` in its field's
/// expression, and ClickHouse refuses an expression deeper than `max_parser_depth` (1,000), so a
/// field holding thousands of copies is masked over several updates, which compose since
/// masking keeps every byte's place.
const MASKS_PER_UPDATE: usize = 100;

/// The code ClickHouse refuses a read with once it reads more than its `max_bytes_to_read`,
/// `TOO_MANY_BYTES`.
const TOO_MANY_BYTES: u32 = 307;

/// A raw record by its place in its table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RawPlace {
    /// Its `_block_number`.
    pub block: u64,
    /// Its `_block_offset`.
    pub offset: u64,
}

/// `places` as an `Array(Tuple(UInt64, UInt64))` parameter binds them.
fn place_tuples(places: &[RawPlace]) -> Vec<(u64, u64)> {
    places
        .iter()
        .map(|place| (place.block, place.offset))
        .collect()
}

/// A table whose partitions a purge, or the compaction after a replay, rewrites without the dead
/// rows its deletes and masks left.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PurgedTable {
    /// A raw table.
    Raw(RawTable),
    /// A core or content table.
    Core(CoreTable),
    /// The record counts.
    PipelineRange,
    /// The session index.
    SessionBlock,
    /// The link batches.
    Link,
    /// The stored call lines.
    CallLine,
    /// The stored session facts.
    SessionFact,
    /// The stored timeline steps.
    SessionStep,
    /// The stored slow thresholds.
    SlowThreshold,
}

/// What a session purge does with the session's stored call lines and the header that makes them
/// count: they hold its tokens, cost and models, and none of its text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoredUsage {
    /// They stay, so the session's tokens and cost stay in every total.
    Kept,
    /// They go with the session's other rows.
    Deleted,
}

/// A table a link queue's consumer derives from a session's rows, with that consumer.
#[derive(Clone, Copy, Debug)]
pub struct DerivedTable {
    /// The table.
    pub table: PurgedTable,
    /// The consumer's id.
    pub consumer: &'static str,
    /// The consumer's version.
    pub version: u32,
}

impl PurgedTable {
    /// The tables the link queue's consumers derive from a session's rows, keyed by its
    /// `session_id`, each re-stored under a newer batch while its older batches stay in its
    /// parts. A secret purge's step deletes the session's rows of each, so no older batch keeps a
    /// copy of the secret, and the consumer stores the session again from its masked rows.
    pub const DERIVED: [DerivedTable; 3] = [
        DerivedTable {
            table: Self::CallLine,
            consumer: scry_query::CALL_LINES_CONSUMER,
            version: scry_query::CALL_LINES_VERSION,
        },
        DerivedTable {
            table: Self::SessionFact,
            consumer: scry_schema::SESSION_FACTS_CONSUMER,
            version: scry_schema::SESSION_FACTS_VERSION,
        },
        DerivedTable {
            table: Self::SessionStep,
            consumer: scry_query::SESSION_STEPS_CONSUMER,
            version: scry_query::SESSION_STEPS_VERSION,
        },
    ];

    /// The table's name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Raw(table) => table.as_str(),
            Self::Core(table) => table.as_str(),
            Self::PipelineRange => PipelineRangeRow::TABLE,
            Self::SessionBlock => SessionBlockRow::TABLE,
            Self::Link => LinkRow::TABLE,
            Self::CallLine => scry_schema::CALL_LINE_TABLE,
            Self::SessionFact => scry_schema::SESSION_FACT_TABLE,
            Self::SessionStep => scry_schema::SESSION_STEP_TABLE,
            Self::SlowThreshold => scry_schema::SLOW_THRESHOLD_TABLE,
        }
    }
}

impl fmt::Display for PurgedTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PurgedTable {
    type Err = UnknownPurgedTableError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        [
            Self::PipelineRange,
            Self::SessionBlock,
            Self::Link,
            Self::CallLine,
            Self::SessionFact,
            Self::SessionStep,
            Self::SlowThreshold,
        ]
        .into_iter()
        .find(|table| table.as_str() == name)
        .or_else(|| name.parse().ok().map(Self::Raw))
        .or_else(|| name.parse().ok().map(Self::Core))
        .ok_or_else(|| UnknownPurgedTableError(name.to_owned()))
    }
}

/// A stored table name that names no table a purge, or the compaction after a replay, rewrites.
#[derive(Debug, Error)]
#[error("{0:?} names no table a purge or a replay's compaction rewrites")]
pub struct UnknownPurgedTableError(String);

/// A partition of a table, by ClickHouse's `_partition_id`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PartitionId(pub(crate) String);

impl PartitionId {
    /// The id's text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One partition of one table, which a purge or the compaction after a replay rewrites.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TablePartition {
    /// The table.
    pub table: PurgedTable,
    /// The partition.
    pub partition: PartitionId,
}

/// A step that rewrites a partition without its dead rows, in [`Self::ALL`]'s order: applying
/// the patch parts leaves their deletes as masks in the data parts, which applying the deleted
/// mask removes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartitionRewrite {
    /// `APPLY PATCHES`.
    ApplyPatches,
    /// `APPLY DELETED MASK`, or a merge when the mutation would change raw positions.
    ApplyDeletedMask,
}

impl PartitionRewrite {
    /// Both, in the order they run.
    pub const ALL: [Self; 2] = [Self::ApplyPatches, Self::ApplyDeletedMask];

    /// The `ALTER TABLE` command.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::ApplyPatches => "APPLY PATCHES",
            Self::ApplyDeletedMask => "APPLY DELETED MASK",
        }
    }
}

/// Where in a raw record a match sits: a log's body, or an attribute of a log, a span or one of
/// a span's events.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MatchPlace {
    /// A log's body.
    LogBody,
    /// The log attribute of this key.
    LogAttribute(String),
    /// The span attribute of this key.
    SpanAttribute(String),
    /// The attribute `key` of the span's event `event`, counted from 0.
    EventAttribute {
        /// The span event.
        event: u32,
        /// The attribute's key.
        key: String,
    },
}

impl MatchPlace {
    /// The raw table holding a record with this place.
    pub const fn raw_table(&self) -> RawTable {
        self.kind().raw_table()
    }

    const fn kind(&self) -> PlaceKind {
        match self {
            Self::LogBody => PlaceKind::LogBody,
            Self::LogAttribute(_) => PlaceKind::LogAttribute,
            Self::SpanAttribute(_) => PlaceKind::SpanAttribute,
            Self::EventAttribute { .. } => PlaceKind::EventAttribute,
        }
    }

    /// The place as `purge_matches` stores it.
    fn columns(&self) -> PlaceColumns<'_> {
        let (key, event) = match self {
            Self::LogBody => (None, None),
            Self::LogAttribute(key) | Self::SpanAttribute(key) => (Some(key.as_str()), None),
            Self::EventAttribute { event, key } => (Some(key.as_str()), Some(*event)),
        };
        PlaceColumns {
            kind: self.kind(),
            key,
            event,
        }
    }

    /// The place `purge_matches` stores as `kind`, `key` and `event`; `None` when they spell
    /// none.
    fn from_columns(kind: PlaceKind, key: Option<String>, event: Option<u32>) -> Option<Self> {
        match (kind, key, event) {
            (PlaceKind::LogBody, None, None) => Some(Self::LogBody),
            (PlaceKind::LogAttribute, Some(key), None) => Some(Self::LogAttribute(key)),
            (PlaceKind::SpanAttribute, Some(key), None) => Some(Self::SpanAttribute(key)),
            (PlaceKind::EventAttribute, Some(key), Some(event)) => {
                Some(Self::EventAttribute { event, key })
            }
            (
                PlaceKind::LogBody
                | PlaceKind::LogAttribute
                | PlaceKind::SpanAttribute
                | PlaceKind::EventAttribute,
                _,
                _,
            ) => None,
        }
    }
}

/// A [`MatchPlace`]'s kind, as `purge_matches.place` spells it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlaceKind {
    LogBody,
    LogAttribute,
    SpanAttribute,
    EventAttribute,
}

impl PlaceKind {
    const ALL: [Self; 4] = [
        Self::LogBody,
        Self::LogAttribute,
        Self::SpanAttribute,
        Self::EventAttribute,
    ];

    /// The kind's text.
    const fn as_str(self) -> &'static str {
        match self {
            Self::LogBody => "log_body",
            Self::LogAttribute => "log_attribute",
            Self::SpanAttribute => "span_attribute",
            Self::EventAttribute => "event_attribute",
        }
    }

    /// The raw table holding a record with a place of this kind.
    const fn raw_table(self) -> RawTable {
        match self {
            Self::LogBody | Self::LogAttribute => RawTable::Logs,
            Self::SpanAttribute | Self::EventAttribute => RawTable::Traces,
        }
    }
}

impl FromStr for PlaceKind {
    type Err = UnknownPlaceKindError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.as_str() == text)
            .ok_or_else(|| UnknownPlaceKindError(text.to_owned()))
    }
}

/// A stored place kind that names none.
#[derive(Debug, Error)]
#[error("{0:?} names no place a match sits in")]
struct UnknownPlaceKindError(String);

/// A [`MatchPlace`] as `purge_matches` stores it: its kind, its attribute's key and its event.
#[derive(Debug, PartialEq, Eq)]
struct PlaceColumns<'p> {
    kind: PlaceKind,
    key: Option<&'p str>,
    event: Option<u32>,
}

/// A harness or connector that re-derives a raw record once a secret purge has masked it, and in
/// which step.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RecordReader {
    /// The record.
    pub raw: RawRef,
    /// The step that re-derives it.
    pub step: ReaderStep,
}

/// The replay step in which a [`RecordReader`] re-derives its record.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ReaderStep {
    /// The session the record names or the one holding a copy.
    Session {
        /// The harness whose normalizers read the record.
        harness: HarnessKind,
        /// The session.
        session: SessionId,
    },
    /// A block step of `owner`: a harness whose ids place the record in no session, or a
    /// connector, whose records a replay places in no session.
    Blocks {
        /// The harness or connector whose normalizers read the record.
        owner: ExtId,
    },
}

/// One copy of a secret a purge masks, by its place: a byte range of one field of one raw
/// record. Holds no part of the secret.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PurgeMatch {
    /// The record, in the raw table its place names.
    pub record: RawPlace,
    /// Where in the record.
    pub place: MatchPlace,
    /// The copy's byte range in the field.
    pub range: Range<u32>,
}

/// The copies of a secret a purge masks, each once, and who re-derives the records holding
/// them, once per harness or connector that reads one; a record none reads has no reader.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SecretMatches {
    /// The copies.
    pub matches: Vec<PurgeMatch>,
    /// The records' readers.
    pub readers: Vec<RecordReader>,
}

/// A secret purge's matches, with the tenant they belong to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretPurge {
    /// The data owner.
    pub tenant_id: TenantId,
    /// The matches.
    pub matches: SecretMatches,
}

/// A raw record as a secret purge reads it, whether or not a harness can replay it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScannedRecord {
    /// Its place in its table.
    pub record: RawPlace,
    /// The row, which holds its text once.
    pub row: ScannedRow,
}

impl ScannedRecord {
    /// The row at `record` as the find reads it: its record, or its text when it is no record.
    fn new(record: RawPlace, row: Result<RawRecord, RecordText>) -> Self {
        let row = match row {
            Ok(raw) => ScannedRow::Readable(raw),
            Err(text) => ScannedRow::Unreadable(text),
        };
        Self { record, row }
    }

    /// The text a secret can sit in.
    pub fn text(&self) -> RecordTextView<'_> {
        match &self.row {
            ScannedRow::Readable(record) => match &record.signal {
                RawSignal::Log(log) => RecordTextView::Log {
                    body: &log.body,
                    attributes: &log.attributes,
                },
                RawSignal::Span(span) => RecordTextView::Span {
                    attributes: &span.attributes,
                    events: span.events.iter().map(|event| &event.attributes).collect(),
                },
                RawSignal::Metric(metric) => RecordTextView::Metric {
                    attributes: &metric.attributes,
                },
            },
            ScannedRow::Unreadable(RecordText::Log { body, attributes }) => {
                RecordTextView::Log { body, attributes }
            }
            ScannedRow::Unreadable(RecordText::Span { attributes, events }) => {
                RecordTextView::Span {
                    attributes,
                    events: events.iter().collect(),
                }
            }
            ScannedRow::Unreadable(RecordText::Metric { attributes }) => {
                RecordTextView::Metric { attributes }
            }
        }
    }
}

/// Which rows of a block range [`ClickHouse::scan_raw`] reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawScan<'a> {
    /// Every row, as a secret purge's find reads them.
    Every,
    /// The rows alone carrying a `scry.secret.*` tag of this rule, on a log, a span, one of its
    /// events or the row's resource, as a secret purge's tag check reads them.
    TaggedBy(&'a str),
}

impl RawScan<'_> {
    /// What a query of `R`'s rows in a block range adds to its conditions to keep the rows this
    /// scan reads, naming the parameters [`Self::bind`] binds; empty for every row.
    fn condition<R: TaggableRow>(self) -> String {
        let Self::TaggedBy(_) = self else {
            return String::new();
        };
        let tagged = |map: &str| {
            format!(
                "mapExists((k, v) -> startsWith(k, {{prefix:String}}) \
                 AND startsWith(v, {{tag:String}}), {map})"
            )
        };
        format!(
            " AND ({} OR {})",
            R::any_tagged(tagged),
            tagged("ResourceAttributes")
        )
    }

    /// `query` with the parameters [`Self::condition`] names bound: `prefix`, the tags' key
    /// prefix, and `tag`, the rule and a space, which starts each tag of the rule.
    fn bind(self, query: Query) -> Query {
        match self {
            Self::Every => query,
            Self::TaggedBy(rule) => query
                .param("prefix", SECRET_PREFIX)
                .param("tag", format!("{rule} ")),
        }
    }
}

/// A raw row a secret purge reads the `scry.secret.*` tags of: a log, or a span with its events. A
/// metric row carries tags in its resource alone, where a purge masks nothing, so
/// [`ClickHouse::scan_raw`] reads no row of the metrics tables.
trait TaggableRow: RawRow {
    /// The condition that some map of the row's own attributes, its resource's aside, holds a tag,
    /// from `tagged`, the condition that one map does.
    fn any_tagged(tagged: impl Fn(&str) -> String) -> String;
}

impl TaggableRow for raw::Log {
    fn any_tagged(tagged: impl Fn(&str) -> String) -> String {
        tagged("LogAttributes")
    }
}

impl TaggableRow for raw::Span {
    fn any_tagged(tagged: impl Fn(&str) -> String) -> String {
        format!(
            "({} OR arrayExists(m -> {}, `Events.Attributes`))",
            tagged("SpanAttributes"),
            tagged("m")
        )
    }
}

/// A scanned row: the record a replay reads, or its text alone when no harness can replay it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScannedRow {
    /// A record a harness may replay.
    Readable(RawRecord),
    /// A row whose stream isn't a valid name or whose span's trace or span id is malformed.
    Unreadable(RecordText),
}

/// The text of a raw record a tag can name, borrowed from its row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordTextView<'a> {
    /// A log's.
    Log {
        /// Its body.
        body: &'a str,
        /// Its attributes.
        attributes: &'a BTreeMap<String, String>,
    },
    /// A span's.
    Span {
        /// Its attributes.
        attributes: &'a BTreeMap<String, String>,
        /// Each of its events' attributes, in event order.
        events: Vec<&'a BTreeMap<String, String>>,
    },
    /// A metric point's, whose only text is its attributes.
    Metric {
        /// Its attributes.
        attributes: &'a BTreeMap<String, String>,
    },
}

/// The fields of a raw record that hold text a tag can name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordText {
    /// A log's.
    Log {
        /// Its body.
        body: String,
        /// Its attributes.
        attributes: BTreeMap<String, String>,
    },
    /// A span's.
    Span {
        /// Its attributes.
        attributes: BTreeMap<String, String>,
        /// Each of its events' attributes, in event order.
        events: Vec<BTreeMap<String, String>>,
    },
    /// A metric point's, whose only text is its attributes.
    Metric {
        /// Its attributes.
        attributes: BTreeMap<String, String>,
    },
}

/// What a session purge deletes: rows per table, and the partitions they sit in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PurgedRows {
    /// Rows per table.
    pub counts: BTreeMap<PurgedTable, u64>,
    /// The partitions holding them.
    pub partitions: BTreeSet<TablePartition>,
}

impl PurgedRows {
    /// Adds `other`'s rows and partitions.
    pub fn merge(&mut self, other: Self) {
        for (table, count) in other.counts {
            *self.counts.entry(table).or_default() += count;
        }
        self.partitions.extend(other.partitions);
    }

    /// Adds `count` rows of `table`, none when 0, and `partitions`, the partitions of `table`
    /// holding them.
    pub fn add(
        &mut self,
        table: PurgedTable,
        count: u64,
        partitions: impl IntoIterator<Item = PartitionId>,
    ) {
        if count > 0 {
            *self.counts.entry(table).or_default() += count;
        }
        self.partitions.extend(
            partitions
                .into_iter()
                .map(|partition| TablePartition { table, partition }),
        );
    }
}

/// A purge, as the API shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Purge {
    /// Its run's key.
    pub key: ReplayKey,
    /// Its row's id, which orders the purges newest first and which a page token names.
    pub row_id: u64,
    /// Who asked.
    pub requested_by: String,
    /// When.
    pub requested_at: DateTime<Utc>,
    /// When its last step was done and its partitions rewritten, so no old byte is left but the
    /// raw rows a full disk keeps masked ([`ClickHouse::submit_rewrite`]); `None` until then.
    pub ended_at: Option<DateTime<Utc>>,
    /// Its steps done.
    pub steps_done: u64,
    /// Its steps; `None` until it has listed them.
    pub steps_total: Option<u64>,
    /// Why it stopped advancing; `None` while it advances.
    pub stall: Option<ReplayStall>,
    /// What it removes.
    pub target: PurgeTarget,
}

/// What a purge removes, with what it has removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PurgeTarget {
    /// One session.
    Session {
        /// The session.
        session_id: SessionId,
        /// Its rows deleted per table; empty until the purge has counted them.
        deleted: Vec<TableRowCount>,
    },
    /// One secret.
    Secret {
        /// The sanitizer rule that tagged it.
        rule: String,
        /// The sessions whose content it re-derives.
        session_count: u64,
        /// The copies of the secret it masks.
        masked_match_count: u64,
        /// Its raw records masked per raw table.
        masked: Vec<TableRowCount>,
    },
}

/// Rows of one table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableRowCount {
    /// The table.
    pub table: PurgedTable,
    /// Its rows.
    pub row_count: u64,
}

/// A purge whose run has done its last step and whose partitions aren't rewritten yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnrewrittenPurge {
    /// Its run.
    pub replay: ReplayId,
    /// Its run's key.
    pub key: ReplayKey,
    /// The partitions its writes touched.
    pub partitions: BTreeSet<TablePartition>,
}

/// The last block of one raw table each session purge reached, by tenant and session, as
/// [`Postgres::read_purge_reach`] reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PurgeReach {
    blocks: BTreeMap<TenantId, BTreeMap<SessionId, u64>>,
    listed: BTreeMap<TenantId, scry_pipeline::Listed>,
}

impl PurgeReach {
    /// The reach of `tenant`'s `sessions`, by session.
    pub fn for_tenant(tenant: TenantId, sessions: BTreeMap<SessionId, u64>) -> Self {
        Self {
            blocks: BTreeMap::from([(tenant, sessions)]),
            listed: BTreeMap::new(),
        }
    }

    /// Shares the install's snapshot for the batch, without copying every deleted session.
    pub fn withhold(&mut self, tenant: TenantId, listed: scry_pipeline::Listed) {
        self.listed.insert(tenant, listed);
    }

    /// Adds the reach of `other`'s tenants, replacing any this holds of the same tenant.
    pub fn merge(&mut self, other: Self) {
        self.blocks.extend(other.blocks);
        self.listed.extend(other.listed);
    }

    /// The harness of a listed session, including when its only new record is a connector's.
    pub fn withheld(&self, tenant: TenantId, session: SessionId) -> Option<&HarnessKind> {
        Some(&self.listed.get(&tenant)?.get(session)?.harness)
    }

    fn last_block(&self, tenant: TenantId, session: SessionId) -> Option<u64> {
        if self.withheld(tenant, session).is_some() {
            return Some(u64::MAX);
        }
        self.blocks.get(&tenant)?.get(&session).copied()
    }

    /// Whether `tenant`'s `session` was purged.
    pub fn has(&self, tenant: TenantId, session: SessionId) -> bool {
        self.last_block(tenant, session).is_some()
    }

    /// Whether a session purge removed `row`, a connector's row.
    ///
    /// That is a row of its tenant's purged session, of a record at or before the block the
    /// purge reached. A row of a record past it is the session's again.
    pub fn is_purged(&self, row: &CoreRow) -> bool {
        let header = row.header();
        row.session_id()
            .and_then(|session| self.last_block(header.tenant_id, session))
            .is_some_and(|reach| header.raw_ref.block <= reach)
    }
}

/// The steps that replay the records `readers` read, of `tenant`, once they are masked.
///
/// One per session, then the records that name none, a connector's included, per owner and raw
/// table in groups of blocks as a run of every session lists them.
pub fn secret_purge_steps(tenant: TenantId, readers: &[RecordReader]) -> Vec<ReplayStep> {
    let mut sessions = BTreeSet::new();
    let mut sessionless: BTreeMap<&ExtId, BTreeSet<(RawTable, u64)>> = BTreeMap::new();
    for reader in readers {
        match &reader.step {
            ReaderStep::Session { harness, session } => {
                sessions.insert((harness, *session));
            }
            ReaderStep::Blocks { owner } => {
                sessionless
                    .entry(owner)
                    .or_default()
                    .insert((reader.raw.table, reader.raw.block));
            }
        }
    }
    let session_steps = sessions
        .into_iter()
        .map(|(harness, session_id)| ReplayStep::Session {
            tenant_id: tenant,
            harness: harness.clone(),
            session_id,
        });
    let sessionless_steps = sessionless.into_iter().flat_map(|(owner, blocks)| {
        let blocks = blocks
            .into_iter()
            .map(|(raw_table, block)| ListedBlock {
                tenant_id: tenant,
                raw_table,
                block,
            })
            .collect();
        block_steps(owner, blocks)
    });
    session_steps.chain(sessionless_steps).collect()
}

impl ClickHouse {
    /// The rows of `tenant`'s `session` in every core and content table, the session index, the
    /// stored call lines, session facts and timeline steps, and the link batches of `units`,
    /// its units: counted per table as a reader sees them, with the partitions holding any of
    /// them on disk, those an earlier lightweight delete hid included. Leaves out what `usage`
    /// keeps.
    pub async fn read_purged_rows(
        &self,
        tenant: TenantId,
        session: SessionId,
        units: &[EventId],
        usage: StoredUsage,
    ) -> Result<PurgedRows, ClickHouseError> {
        let mut rows = PurgedRows::default();
        let bind = session_params(tenant, session);
        for (table, condition) in session_tables(usage) {
            let condition = format!("tenant_id = {{tenant:UUID}} AND {condition}");
            let count = self.count_rows(table, &condition, &bind).await?;
            let partitions = self.read_partition_ids(table, &condition, &bind).await?;
            rows.add(table, count, partitions);
        }
        let condition = format!("tenant_id = {{tenant:UUID}} AND {}", links_condition(usage));
        for chunk in units.chunks(IDS_PER_QUERY) {
            let ids: Vec<String> = chunk.iter().map(ToString::to_string).collect();
            let bind = |query: Query| query.param("tenant", tenant.to_string()).param("ids", &ids);
            let count = self.count_rows(PurgedTable::Link, &condition, bind).await?;
            let partitions = self
                .read_partition_ids(PurgedTable::Link, &condition, bind)
                .await?;
            rows.add(PurgedTable::Link, count, partitions);
        }
        Ok(rows)
    }

    /// The rows of `table` that `condition`, with the parameters `bind` binds, picks, as a
    /// reader sees them.
    async fn count_rows(
        &self,
        table: PurgedTable,
        condition: &str,
        bind: impl Fn(Query) -> Query + Sync,
    ) -> Result<u64, ClickHouseError> {
        let sql = format!("SELECT count() FROM {table} WHERE {condition}");
        self.retry_transient(|| bind(self.client.query(&sql)).fetch_one())
            .await
    }

    /// The partitions of `table` holding a row `condition`, with the parameters `bind` binds,
    /// picks, read past patches and deleted masks: a row an earlier lightweight update or delete
    /// changed or hid keeps its old bytes in its part until the partition is rewritten.
    async fn read_partition_ids(
        &self,
        table: PurgedTable,
        condition: &str,
        bind: impl Fn(Query) -> Query + Sync,
    ) -> Result<Vec<PartitionId>, ClickHouseError> {
        let sql = format!("SELECT DISTINCT _partition_id FROM {table} WHERE {condition}");
        let partitions: Vec<String> = self
            .retry_transient(|| {
                bind(self.client.query(&sql))
                    .with_setting("apply_patch_parts", "0")
                    .with_setting("apply_deleted_mask", "0")
                    .fetch_all()
            })
            .await?;
        Ok(partitions.into_iter().map(PartitionId).collect())
    }

    /// Deletes every row [`Self::read_purged_rows`] counts, as the replay's swap deletes, and
    /// empties the staging tables, which may hold the session's rows from an earlier replay. The
    /// link batches go first: a retry finds the session's turns, and so its units, only while
    /// its rows remain.
    pub async fn delete_session_rows(
        &self,
        tenant: TenantId,
        session: SessionId,
        units: &[EventId],
        usage: StoredUsage,
    ) -> Result<(), ClickHouseError> {
        let sql = format!(
            "DELETE FROM {} WHERE tenant_id = {{tenant:UUID}} AND {}",
            PurgedTable::Link,
            links_condition(usage)
        );
        for chunk in units.chunks(IDS_PER_QUERY) {
            let ids: Vec<String> = chunk.iter().map(ToString::to_string).collect();
            self.retry_transient(|| {
                self.lightweight_delete(&sql)
                    .param("tenant", tenant.to_string())
                    .param("ids", &ids)
                    .execute()
            })
            .await?;
        }
        for (table, condition) in session_tables(usage) {
            self.delete_rows_matching(table, &condition, tenant, session)
                .await?;
        }
        self.clear_staging().await
    }

    /// `tenant`'s rows of no session that came from `records` of `table`, lines that name none of a
    /// session being purged, as [`Self::read_purged_rows`] counts a session's.
    pub async fn read_sessionless_rows(
        &self,
        table: RawTable,
        tenant: TenantId,
        records: &[RawPlace],
    ) -> Result<PurgedRows, ClickHouseError> {
        let mut rows = PurgedRows::default();
        let condition = format!("tenant_id = {{tenant:UUID}} AND {SESSIONLESS_ROWS}");
        for core in sessionless_tables() {
            for chunk in records.chunks(REFS_PER_QUERY) {
                let bind = records_params(table, tenant, chunk);
                let count = self.count_rows(core, &condition, &bind).await?;
                let partitions = self.read_partition_ids(core, &condition, &bind).await?;
                rows.add(core, count, partitions);
            }
        }
        Ok(rows)
    }

    /// Deletes every row [`Self::read_sessionless_rows`] counts. It runs before the records go,
    /// since a retry finds the rows by them.
    pub async fn delete_sessionless_rows(
        &self,
        table: RawTable,
        tenant: TenantId,
        records: &[RawPlace],
    ) -> Result<(), ClickHouseError> {
        for core in sessionless_tables() {
            let sql = format!(
                "DELETE FROM {core} WHERE tenant_id = {{tenant:UUID}} AND {SESSIONLESS_ROWS}"
            );
            for chunk in records.chunks(REFS_PER_QUERY) {
                let bind = records_params(table, tenant, chunk);
                self.retry_transient(|| bind(self.lightweight_delete(&sql)).execute())
                    .await?;
            }
        }
        Ok(())
    }

    /// Deletes `tenant`'s rows of `session` that `condition`, with the `{session:String}`
    /// parameter, picks from `table`, as the replay's swap deletes.
    async fn delete_rows_matching(
        &self,
        table: PurgedTable,
        condition: &str,
        tenant: TenantId,
        session: SessionId,
    ) -> Result<(), ClickHouseError> {
        let sql = format!("DELETE FROM {table} WHERE tenant_id = {{tenant:UUID}} AND {condition}");
        let bind = session_params(tenant, session);
        self.retry_transient(|| bind(self.lightweight_delete(&sql)).execute())
            .await
    }

    /// The partitions of `table` holding `tenant`'s `records`, read past patches and deleted
    /// masks, so a row a replay deleted still counts.
    pub async fn read_raw_partitions(
        &self,
        table: RawTable,
        tenant: TenantId,
        records: &[RawPlace],
    ) -> Result<BTreeSet<PartitionId>, ClickHouseError> {
        let condition = "tenant_id = {tenant:UUID} \
             AND (_block_number, _block_offset) IN {records:Array(Tuple(UInt64, UInt64))}";
        let mut partitions = BTreeSet::new();
        for chunk in records.chunks(REFS_PER_QUERY) {
            let bind = |query: Query| {
                query
                    .param("tenant", tenant.to_string())
                    .param("records", place_tuples(chunk))
            };
            partitions.extend(
                self.read_partition_ids(PurgedTable::Raw(table), condition, bind)
                    .await?,
            );
        }
        Ok(partitions)
    }

    /// Deletes `tenant`'s `records` from `table`, as the replay's swap deletes.
    pub async fn delete_raw(
        &self,
        table: RawTable,
        tenant: TenantId,
        records: &[RawPlace],
    ) -> Result<(), ClickHouseError> {
        let sql = format!(
            "DELETE FROM {table} WHERE tenant_id = {{tenant:UUID}} \
             AND (_block_number, _block_offset) IN {{records:Array(Tuple(UInt64, UInt64))}}"
        );
        for chunk in records.chunks(REFS_PER_QUERY) {
            self.retry_transient(|| {
                self.lightweight_delete(&sql)
                    .param("tenant", tenant.to_string())
                    .param("records", place_tuples(chunk))
                    .execute()
            })
            .await?;
        }
        Ok(())
    }

    /// The blocks from the least to the greatest `_block_number` of `table`'s active parts, read
    /// from metadata, so no column is scanned; `None` when it has no active part.
    pub async fn read_block_extent(
        &self,
        table: RawTable,
    ) -> Result<Option<BlockRange>, ClickHouseError> {
        // On one non-replicated `MergeTree` a merge keeps the range of its parts, so the active
        // parts' bounds bound every row's `_block_number`.
        let bounds: Option<(u64, u64)> = self
            .retry_transient(|| {
                self.client
                    .query(
                        "SELECT toUInt64(min(min_block_number)), toUInt64(max(max_block_number)) \
                         FROM system.parts WHERE database = currentDatabase() \
                         AND table = {table:String} AND active GROUP BY table",
                    )
                    .param("table", table.as_str())
                    .fetch_optional()
            })
            .await?;
        bounds
            .map(|(lo, hi)| BlockRange::new(lo, hi).map_err(|e| self.error(e)))
            .transpose()
    }

    /// What `find` keeps of each row of `tenant` in `blocks` of `table` that `scan` reads, whether
    /// or not a harness can replay it, read from only the parts that overlap `blocks`. `None` once
    /// the rows it streams, kept or not, take more than `budget_bytes` once read, as
    /// [`Self::read_raw`] bounds a pass's read, or, for [`RawScan::TaggedBy`], once ClickHouse
    /// reads more than `budget_bytes` to filter them; a single block is read whole. A secret
    /// purge matches its secret in the server from these rows, so the secret never reaches
    /// ClickHouse. The logs and traces tables alone hold text a purge masks: a metrics table's
    /// tags name text in resources, so no row of one is read.
    pub async fn scan_raw<T>(
        &self,
        table: RawTable,
        blocks: BlockRange,
        tenant: TenantId,
        scan: RawScan<'_>,
        find: &(dyn Fn(ScannedRecord) -> Option<T> + Sync),
        budget_bytes: usize,
    ) -> Result<Option<RawRead<T>>, ClickHouseError> {
        match table {
            RawTable::Logs => {
                self.scan_rows(blocks, tenant, scan, raw::Log::place, find, budget_bytes)
                    .await
            }
            RawTable::Traces => {
                self.scan_rows(blocks, tenant, scan, raw::Span::place, find, budget_bytes)
                    .await
            }
            RawTable::MetricsSum
            | RawTable::MetricsGauge
            | RawTable::MetricsHistogram
            | RawTable::MetricsExponentialHistogram
            | RawTable::MetricsSummary => Ok(Some(RawRead {
                records: Vec::new(),
                streamed_bytes: 0,
            })),
        }
    }

    /// [`Self::scan_raw`] of `R`'s table, whose rows `place` places.
    async fn scan_rows<R: TaggableRow + RowOwned + RowRead, T>(
        &self,
        blocks: BlockRange,
        tenant: TenantId,
        scan: RawScan<'_>,
        place: fn(&R) -> RawPlace,
        find: &(dyn Fn(ScannedRecord) -> Option<T> + Sync),
        budget_bytes: usize,
    ) -> Result<Option<RawRead<T>>, ClickHouseError> {
        let sql = format!(
            "SELECT {} FROM {} WHERE {BLOCK_RANGE} AND tenant_id = {{tenant:UUID}}{}",
            R::COLUMNS,
            R::TABLE,
            scan.condition::<R>()
        );
        // `None` for a single block, which is read whole.
        let limit_bytes = (blocks.lo() != blocks.hi()).then_some(budget_bytes);
        // Each try keeps from its own rows, so a retry after part of a stream keeps none twice.
        self.retry_transient(|| async {
            let mut query = scan.bind(
                self.client
                    .query(&sql)
                    .with_setting("max_threads", "1")
                    .param("lo", blocks.lo())
                    .param("hi", blocks.hi())
                    .param("tenant", tenant.to_string()),
            );
            // A filtered read streams only the rows it keeps, so ClickHouse bounds what it reads
            // to filter them too. ClickHouse reads a limit of 0 as none, and a row takes a byte.
            if let (RawScan::TaggedBy(_), Some(limit_bytes)) = (scan, limit_bytes) {
                query = query
                    .with_setting("max_bytes_to_read", limit_bytes.max(1).to_string())
                    .with_setting("read_overflow_mode", "throw");
            }
            let read = async {
                let mut cursor = query.fetch::<R>()?;
                let (mut kept, mut streamed_bytes) = (Vec::new(), 0_usize);
                while let Some(row) = cursor.next().await? {
                    streamed_bytes = streamed_bytes.saturating_add(row.size_bytes());
                    if limit_bytes.is_some_and(|limit| streamed_bytes > limit) {
                        return Ok(None);
                    }
                    kept.extend(find(ScannedRecord::new(place(&row), row.try_into_record())));
                }
                Ok(Some(RawRead {
                    records: kept,
                    streamed_bytes,
                }))
            };
            match read.await {
                Err(error) if refusal_code(&error) == Some(TOO_MANY_BYTES) => Ok(None),
                streamed => streamed,
            }
        })
        .await
    }

    /// Masks `matches` in `tenant`'s raw records with lightweight updates, each naming a bounded
    /// number of matches of one record: each byte of each match becomes `*`. An update names
    /// places, lengths and attribute keys alone, never the bytes masked, so no query text or
    /// parameter holds them; masking a match twice writes the same bytes.
    pub async fn mask_raw_matches(
        &self,
        tenant: TenantId,
        matches: &[PurgeMatch],
    ) -> Result<(), ClickHouseError> {
        // Sorted so a record's copies sit together.
        let mut copies: Vec<&PurgeMatch> = matches.iter().collect();
        copies.sort_by_key(|found| (found.place.raw_table(), found.record));
        for of_record in copies
            .chunk_by(|a, b| (a.place.raw_table(), a.record) == (b.place.raw_table(), b.record))
        {
            let [first, ..] = of_record else {
                continue;
            };
            let (table, record) = (first.place.raw_table(), first.record);
            let places: Vec<(&MatchPlace, Range<u32>)> = of_record
                .iter()
                .map(|found| (&found.place, found.range.clone()))
                .collect();
            for batch in places.chunks(MASKS_PER_UPDATE) {
                let MaskAssignments {
                    assignments,
                    keys,
                    numbers,
                } = MaskAssignments::new(batch);
                let sql = format!(
                    "UPDATE {table} SET {assignments} WHERE tenant_id = {{tenant:UUID}} \
                     AND _block_number = {{block:UInt64}} AND _block_offset = {{offset:UInt64}}"
                );
                self.retry_transient(|| {
                    let mut query = self
                        .client
                        .query(&sql)
                        .param("tenant", tenant.to_string())
                        .param("block", record.block)
                        .param("offset", record.offset);
                    for (i, key) in keys.iter().enumerate() {
                        query = query.param(&format!("k{i}"), key.as_str());
                    }
                    for (i, number) in numbers.iter().enumerate() {
                        query = query.param(&format!("n{i}"), number);
                    }
                    query.execute()
                })
                .await?;
            }
        }
        Ok(())
    }

    /// The partitions of each core table holding `scope`'s rows, read past patches and deleted
    /// masks, so a row a replay deleted still counts.
    pub async fn read_scope_partitions(
        &self,
        scope: &ReplayScope,
    ) -> Result<BTreeSet<TablePartition>, ClickHouseError> {
        let mut partitions = BTreeSet::new();
        for table in scope.tables() {
            let condition = format!("tenant_id = {{tenant:UUID}} AND {}", scope.condition(table));
            let bind = |query: Query| {
                scope
                    .bind(query)
                    .param("tenant", scope.tenant_id().to_string())
            };
            let table = PurgedTable::Core(table);
            let found = self.read_partition_ids(table, &condition, bind).await?;
            partitions.extend(
                found
                    .into_iter()
                    .map(|partition| TablePartition { table, partition }),
            );
        }
        Ok(partitions)
    }

    /// The partitions of each derived table ([`PurgedTable::DERIVED`]) holding `tenant`'s rows of
    /// any of `sessions`, read past patches and deleted masks.
    pub async fn read_derived_partitions(
        &self,
        tenant: TenantId,
        sessions: &[SessionId],
    ) -> Result<BTreeSet<TablePartition>, ClickHouseError> {
        let condition = format!("tenant_id = {{tenant:UUID}} AND session_id IN {SESSIONS}");
        let mut partitions = BTreeSet::new();
        for chunk in sessions.chunks(IDS_PER_QUERY) {
            let bind = sessions_params(tenant, chunk);
            for DerivedTable { table, .. } in PurgedTable::DERIVED {
                let found = self.read_partition_ids(table, &condition, &bind).await?;
                partitions.extend(
                    found
                        .into_iter()
                        .map(|partition| TablePartition { table, partition }),
                );
            }
        }
        Ok(partitions)
    }

    /// Deletes `tenant`'s rows of any of `sessions` from each derived table
    /// ([`PurgedTable::DERIVED`]), one delete per table for every [`IDS_PER_QUERY`] sessions, as
    /// the replay's swap deletes.
    pub async fn delete_derived_session_rows(
        &self,
        tenant: TenantId,
        sessions: &[SessionId],
    ) -> Result<(), ClickHouseError> {
        for chunk in sessions.chunks(IDS_PER_QUERY) {
            let bind = sessions_params(tenant, chunk);
            for DerivedTable { table, .. } in PurgedTable::DERIVED {
                let sql = format!(
                    "DELETE FROM {table} WHERE tenant_id = {{tenant:UUID}} AND session_id IN {SESSIONS}"
                );
                self.retry_transient(|| bind(self.lightweight_delete(&sql)).execute())
                    .await?;
            }
        }
        Ok(())
    }

    /// `tenant`'s sessions besides `sessions` with a row of either call table that shares an
    /// `event_id` with one of theirs, in order, read past patches and deleted masks, so a row a
    /// swap replaced still counts: a Claude Code call and its OTel facet can sit in two sessions,
    /// and each session's stored call lines read the other's row
    /// ([`ClickHouse::read_call_sessions`]).
    pub async fn read_sessions_sharing_calls(
        &self,
        tenant: TenantId,
        sessions: &[SessionId],
    ) -> Result<Vec<SessionId>, ClickHouseError> {
        let in_sessions = format!("session_id IN {SESSIONS}");
        let calls = format!(
            "(SELECT event_id FROM core_llm_call \
                WHERE tenant_id = {{tenant:UUID}} AND {in_sessions} \
              UNION ALL \
              SELECT event_id FROM core_llm_call_otel \
                WHERE tenant_id = {{tenant:UUID}} AND {in_sessions})"
        );
        let sql = format!(
            "SELECT DISTINCT lower(hex(session_id)) AS session, 'core_llm_call' AS source FROM {} \
             WHERE NOT ({in_sessions}) \
             ORDER BY session",
            call_sessions_sql(&calls)
        );
        self.read_sharing_sessions(&sql, &["core_llm_call"], tenant, sessions)
            .await
    }

    /// `tenant`'s sessions besides `sessions` with a row of a certified match plan's input table
    /// (`MONITOR_MATCH_INPUT_TABLES`) that shares an `event_id` with one of theirs there, in order, read
    /// past patches and deleted masks as [`Self::read_sessions_sharing_calls`] reads: the views
    /// those plans read join such rows by `event_id` alone, so a kept match row of one of these
    /// sessions can hold what the others' records said.
    pub async fn read_sessions_sharing_monitor_match_inputs(
        &self,
        tenant: TenantId,
        sessions: &[SessionId],
    ) -> Result<Vec<SessionId>, ClickHouseError> {
        let rows_where = |condition: &str| {
            MONITOR_MATCH_INPUT_TABLES
                .iter()
                .map(|table| {
                    format!(
                        "SELECT event_id, session_id, '{table}' AS source FROM {table} \
                         WHERE tenant_id = {{tenant:UUID}} AND {condition}"
                    )
                })
                .collect::<Vec<_>>()
                .join(" UNION ALL ")
        };
        let events = format!(
            "(SELECT event_id FROM ({}))",
            rows_where(&format!("session_id IN {SESSIONS}"))
        );
        let sql = format!(
            "SELECT lower(hex(session_id)) AS session, any(source) AS source FROM ({}) \
             WHERE NOT (session_id IN {SESSIONS}) GROUP BY session ORDER BY session",
            rows_where(&format!("event_id IN {events}"))
        );
        self.read_sharing_sessions(&sql, &MONITOR_MATCH_INPUT_TABLES, tenant, sessions)
            .await
    }

    /// The sessions `sql` reads, as `lower(hex(session_id))` in a `session` column, with `tenant`
    /// and `sessions` bound, past patches and deleted masks. Each row's `source` column names the
    /// one of `tables` a session id that doesn't parse is reported against.
    async fn read_sharing_sessions(
        &self,
        sql: &str,
        tables: &[&'static str],
        tenant: TenantId,
        sessions: &[SessionId],
    ) -> Result<Vec<SessionId>, ClickHouseError> {
        let mut sharing = BTreeSet::new();
        for chunk in sessions.chunks(IDS_PER_QUERY) {
            let bind = sessions_params(tenant, chunk);
            let found: Vec<(String, String)> = self
                .retry_transient(|| {
                    bind(self.client.query(sql))
                        .with_setting("apply_patch_parts", "0")
                        .with_setting("apply_deleted_mask", "0")
                        .fetch_all()
                })
                .await?;
            for (id, source) in &found {
                let session = id.parse().map_err(|e| {
                    let table = tables
                        .iter()
                        .find(|table| *table == source)
                        .expect("the query names each row's table from `tables`");
                    self.invalid(table, "session_id", e)
                })?;
                sharing.insert(session);
            }
        }
        // Each query excludes only its own chunk. A shared event can span two chunks.
        for session in sessions {
            sharing.remove(session);
        }
        Ok(sharing.into_iter().collect())
    }

    /// Cancels the pending mutations that remove masked raw rows. An earlier version submitted
    /// them even where they move the surviving rows (`raw_mask_moves_rows`). Hold the
    /// replay pass's lock ([`Postgres::lock_replay_pass`]): a purge ends only after its
    /// mutations, so the one that submitted a pending one runs its rewrite again.
    pub async fn cancel_pending_raw_masks(&self) -> Result<(), ClickHouseError> {
        let tables: Vec<_> = RawTable::ALL.iter().map(|table| table.as_str()).collect();
        self.retry_transient(|| {
            self.client
                .query(
                    "KILL MUTATION WHERE database = currentDatabase() AND NOT is_done \
                     AND table IN {tables:Array(String)} \
                     AND startsWith(command, '(APPLY DELETED MASK IN PARTITION ID ')",
                )
                .param("tables", &tables)
                .execute()
        })
        .await
    }

    /// Whether a mutation that removes `partition`'s masked rows would move a surviving one, and so
    /// every raw reference and secret match naming it. ClickHouse 26.3 stores no `_block_offset` in
    /// a part until a merge, reads it as the row's place in the part, and a mutation doesn't add
    /// it. In such a part no row moves only when the survivors come first: then the greatest
    /// offset is below their count.
    async fn raw_mask_moves_rows(
        &self,
        table: RawTable,
        partition: &PartitionId,
    ) -> Result<bool, ClickHouseError> {
        let sql = format!(
            "SELECT count() FROM (SELECT _part FROM {table} WHERE _part IN (\
               SELECT name FROM system.parts_columns WHERE database = currentDatabase() \
               AND active AND table = {{table:String}} AND partition_id = {{partition:String}} \
               GROUP BY name HAVING countIf(column = '_row_exists') > 0 \
                 AND countIf(column = '_block_offset') = 0) \
             GROUP BY _part HAVING max(_block_offset) >= count())"
        );
        let parts: u64 = self
            .retry_transient(|| {
                self.client
                    .query(&sql)
                    .param("table", table.as_str())
                    .param("partition", partition.as_str())
                    .fetch_one()
            })
            .await?;
        Ok(parts > 0)
    }

    /// The raw partitions holding masked rows that the disk has room to merge away. ClickHouse
    /// 26.3 refuses a forced merge unless more than twice the partition's size is free
    /// (`DISK_USAGE_COEFFICIENT_TO_SELECT`).
    pub async fn read_mergeable_raw_partitions(
        &self,
    ) -> Result<BTreeSet<TablePartition>, ClickHouseError> {
        let tables: Vec<_> = RawTable::ALL.iter().map(|table| table.as_str()).collect();
        let found: Vec<(String, String)> = self
            .retry_transient(|| {
                self.client
                    .query(
                        "SELECT table, partition_id FROM system.parts \
                         WHERE database = currentDatabase() AND active \
                           AND table IN {tables:Array(String)} \
                           AND NOT startsWith(partition_id, 'patch-') \
                         GROUP BY table, partition_id \
                         HAVING max(has_lightweight_delete) AND 2 * sum(bytes_on_disk) < \
                           (SELECT unreserved_space FROM system.disks WHERE name = 'default')",
                    )
                    .param("tables", &tables)
                    .fetch_all()
            })
            .await?;
        found
            .into_iter()
            .map(|(table, partition)| {
                Ok(TablePartition {
                    table: table
                        .parse()
                        .map_err(|e| self.invalid("system.parts", "table", e))?,
                    partition: PartitionId(partition),
                })
            })
            .collect()
    }

    /// Submits `rewrite` of `partition`: a mutation, which runs on after this returns, or the
    /// merge that takes its place ([`PartitionRewrite::ApplyDeletedMask`]), which this waits for.
    /// Without room for the merge, the dead raw rows stay masked, so no query reads them, until
    /// ClickHouse merges their parts or [`Self::read_mergeable_raw_partitions`] lists the
    /// partition. Hold the settle passes off for the tables they write
    /// ([`Postgres::exclude_settle_passes`]).
    pub async fn submit_rewrite(
        &self,
        partition: &TablePartition,
        rewrite: PartitionRewrite,
    ) -> Result<(), ClickHouseError> {
        let target = partition;
        let TablePartition { table, partition } = partition;
        // No part turns unsafe after the check: only the replay pass deletes raw rows, and a
        // merge stores the offsets. A partition is the smallest merge OPTIMIZE can force.
        if let PurgedTable::Raw(raw) = table
            && rewrite == PartitionRewrite::ApplyDeletedMask
            && self.raw_mask_moves_rows(*raw, partition).await?
        {
            if !self.read_mergeable_raw_partitions().await?.contains(target) {
                tracing::info!(
                    %table,
                    partition = partition.as_str(),
                    "too little free disk to merge deleted raw rows away; they stay hidden"
                );
                return Ok(());
            }
            // A merge outlives a caller that stops waiting, so a retry may find the whole day in
            // one part, which needs no second merge. Any other refusal is an error.
            return self
                .client
                .query(&format!(
                    "OPTIMIZE TABLE {table} PARTITION ID {{partition:String}} FINAL"
                ))
                .param("partition", partition.as_str())
                .with_setting("optimize_skip_merged_partitions", "1")
                .with_setting("optimize_throw_if_noop", "1")
                .execute()
                .await
                .map_err(|error| self.error(error));
        }
        let sql = format!(
            "ALTER TABLE {table} {} IN PARTITION ID {{partition:String}}",
            rewrite.as_str()
        );
        // Submitted without `mutations_sync`, so a rewrite longer than an attempt's timeout isn't
        // cancelled; the caller's wait has none.
        self.retry_transient(|| {
            self.client
                .query(&sql)
                .param("partition", partition.as_str())
                .execute()
        })
        .await
    }
}

/// The condition picking a session's rows of a table by its `column`, by the `{session:String}`
/// parameter.
fn session_condition(column: &str) -> String {
    format!("{column} = toFixedString(unhex({{session:String}}), 16)")
}

/// The condition picking the rows of no session that came from the records
/// [`records_params`] binds.
const SESSIONLESS_ROWS: &str = "session_id IS NULL AND raw_ref.table = {raw_table:String} \
     AND (raw_ref.block, raw_ref.offset) IN {records:Array(Tuple(UInt64, UInt64))}";

/// The core tables that hold rows of no session.
fn sessionless_tables() -> impl Iterator<Item = PurgedTable> {
    CoreTable::ALL
        .iter()
        .filter(|table| table.session_column() == SessionColumn::NullableSessionId)
        .map(|&table| PurgedTable::Core(table))
}

/// Binds the `{tenant:UUID}`, `{raw_table:String}` and `{records:…}` parameters to `tenant`'s
/// `records` of `table`, which one parameter carries up to [`REFS_PER_QUERY`] of.
fn records_params(
    table: RawTable,
    tenant: TenantId,
    records: &[RawPlace],
) -> impl Fn(Query) -> Query + Sync {
    let records = place_tuples(records);
    move |query| {
        query
            .param("tenant", tenant.to_string())
            .param("raw_table", table.as_str())
            .param("records", &records)
    }
}

/// Binds the `{tenant:UUID}` and `{session:String}` parameters to `tenant` and `session`.
fn session_params(tenant: TenantId, session: SessionId) -> impl Fn(Query) -> Query + Sync {
    move |query| {
        query
            .param("tenant", tenant.to_string())
            .param("session", session.to_string())
    }
}

/// Binds the `{tenant:UUID}` and `{sessions:Array(String)}` parameters to `tenant` and
/// `sessions`, which one parameter carries up to [`IDS_PER_QUERY`] of.
fn sessions_params(tenant: TenantId, sessions: &[SessionId]) -> impl Fn(Query) -> Query + Sync {
    let sessions: Vec<String> = sessions.iter().map(ToString::to_string).collect();
    move |query| {
        query
            .param("tenant", tenant.to_string())
            .param("sessions", &sessions)
    }
}

/// Each table a session's rows sit in, beside the link batches, with the condition picking the
/// session's rows by the `{session:String}` parameter: every core and content table, whatever
/// stream wrote the row, the session index and the derived tables, without the call lines and copies when
/// `usage` keeps them.
fn session_tables(usage: StoredUsage) -> impl Iterator<Item = (PurgedTable, String)> {
    CoreTable::ALL
        .iter()
        .map(|&table| {
            (
                PurgedTable::Core(table),
                session_condition(table.session_column().name()),
            )
        })
        .chain(
            std::iter::once(PurgedTable::SessionBlock)
                .chain(PurgedTable::DERIVED.map(|derived| derived.table))
                .map(|table| (table, session_condition("session_id"))),
        )
        .filter(move |(table, _)| match usage {
            StoredUsage::Kept => !matches!(
                table,
                PurgedTable::CallLine | PurgedTable::Core(CoreTable::CallCopy)
            ),
            StoredUsage::Deleted => true,
        })
}

/// The condition picking the link batches of the units bound to [`IDS`], without the headers of
/// the call lines when `usage` keeps those.
fn links_condition(usage: StoredUsage) -> String {
    match usage {
        StoredUsage::Kept => format!(
            "unit IN {IDS} AND linker <> '{}'",
            scry_query::CALL_LINES_CONSUMER
        ),
        StoredUsage::Deleted => format!("unit IN {IDS}"),
    }
}

/// One masking `UPDATE`'s `SET` list, with the values it binds: attribute keys as
/// `{k<i>:String}` and offsets, lengths and event numbers as `{n<i>:UInt32}`.
#[derive(Debug, Default, PartialEq, Eq)]
struct MaskAssignments {
    assignments: String,
    keys: Vec<String>,
    numbers: Vec<u32>,
}

impl MaskAssignments {
    /// The assignments masking `places`, all in one record.
    fn new(places: &[(&MatchPlace, Range<u32>)]) -> Self {
        // Ranges by column, then by the map's key, then by span event.
        let mut body: Vec<&Range<u32>> = Vec::new();
        let mut log_attributes: BTreeMap<&str, Vec<&Range<u32>>> = BTreeMap::new();
        let mut span_attributes: BTreeMap<&str, Vec<&Range<u32>>> = BTreeMap::new();
        let mut events: BTreeMap<u32, BTreeMap<&str, Vec<&Range<u32>>>> = BTreeMap::new();
        for (place, range) in places {
            match place {
                MatchPlace::LogBody => body.push(range),
                MatchPlace::LogAttribute(key) => {
                    log_attributes.entry(key).or_default().push(range);
                }
                MatchPlace::SpanAttribute(key) => {
                    span_attributes.entry(key).or_default().push(range);
                }
                MatchPlace::EventAttribute { event, key } => events
                    .entry(*event)
                    .or_default()
                    .entry(key)
                    .or_default()
                    .push(range),
            }
        }

        let mut update = Self::default();
        let mut assignments = Vec::new();
        if !body.is_empty() {
            assignments.push(format!("Body = {}", update.masked("Body", &body)));
        }
        for (column, attributes) in [
            ("LogAttributes", &log_attributes),
            ("SpanAttributes", &span_attributes),
        ] {
            if !attributes.is_empty() {
                let updated = update.map_update(column, attributes);
                assignments.push(format!("{column} = {updated}"));
            }
        }
        if !events.is_empty() {
            // `arrayEnumerate` counts from 1; a span event from 0.
            let branches: Vec<String> = events
                .iter()
                .map(|(&event, fields)| {
                    let index = update.number(event + 1);
                    format!("i = {index}, {}", update.map_update("m", fields))
                })
                .collect();
            assignments.push(format!(
                "`Events.Attributes` = arrayMap((m, i) -> multiIf({}, m), \
                 `Events.Attributes`, arrayEnumerate(`Events.Attributes`))",
                branches.join(", ")
            ));
        }
        update.assignments = assignments.join(", ");
        update
    }

    /// The placeholder binding `key`.
    fn key(&mut self, key: &str) -> String {
        let i = self
            .keys
            .iter()
            .position(|bound| bound == key)
            .unwrap_or_else(|| {
                self.keys.push(key.to_owned());
                self.keys.len() - 1
            });
        format!("{{k{i}:String}}")
    }

    /// The placeholder binding `number`.
    fn number(&mut self, number: u32) -> String {
        self.numbers.push(number);
        format!("{{n{}:UInt32}}", self.numbers.len() - 1)
    }

    /// `map` with each key of `fields` set to its value masked at the key's ranges.
    fn map_update(&mut self, map: &str, fields: &BTreeMap<&str, Vec<&Range<u32>>>) -> String {
        let entries: Vec<String> = fields
            .iter()
            .map(|(field, ranges)| {
                let key = self.key(field);
                let value = self.masked(&format!("{map}[{key}]"), ranges);
                format!("{key}, {value}")
            })
            .collect();
        format!("mapUpdate({map}, map({}))", entries.join(", "))
    }

    /// `text` with each byte of each of `ranges` replaced by [`MASK`]. `overlay` counts bytes
    /// from 1.
    fn masked(&mut self, text: &str, ranges: &[&Range<u32>]) -> String {
        ranges.iter().fold(text.to_owned(), |text, range| {
            let length = self.number(range.end - range.start);
            let start = self.number(range.start + 1);
            format!("overlay({text}, repeat('{MASK}', {length}), {start}, {length})")
        })
    }
}

impl Postgres {
    /// Starts a purge of `tenant`'s `session` of `harness` that `requested_by` asked for: a run
    /// with the session's one step, and its audit row, in one transaction.
    pub async fn start_session_purge(
        &self,
        tenant: TenantId,
        harness: &HarnessKind,
        session: SessionId,
        requested_by: &str,
    ) -> Result<StartedReplay, PostgresError> {
        let mut tx = self.pool.begin().await.map_err(|e| self.error(e))?;
        let trigger = ReplayTrigger::PurgeSession {
            tenant_id: tenant,
            harness: harness.clone(),
            session_id: session,
        };
        let started = self.insert_replay(&mut tx, &trigger).await?;
        let step = ReplayStep::Session {
            tenant_id: tenant,
            harness: harness.clone(),
            session_id: session,
        };
        self.list_steps_in(&mut tx, started.replay, &[step]).await?;
        sqlx::query(
            "INSERT INTO purges (replay_id, tenant_id, requested_by, session_id) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(started.replay.0)
        .bind(tenant.as_uuid())
        .bind(requested_by)
        .bind(session.as_bytes().as_slice())
        .execute(&mut *tx)
        .await
        .map_err(|e| self.error(e))?;
        tx.commit().await.map_err(|e| self.error(e))?;
        Ok(started)
    }

    /// The last block of `raw_table` at `source_table_uuid` each of `tenant`'s sessions' purges
    /// reached: the highest matching head read before its deletes. An unfinished purge or an
    /// unknown captured identity establishes no bound.
    pub async fn read_purge_reach(
        &self,
        tenant: TenantId,
        raw_table: RawTable,
        source_table_uuid: Uuid,
    ) -> Result<PurgeReach, PostgresError> {
        let reach: Vec<(Vec<u8>, i64)> = sqlx::query_as(
            "SELECT p.session_id, max(h.block) FROM purges p \
             CROSS JOIN LATERAL unnest(p.head_tables, p.head_blocks, p.head_uuids) \
                 AS h(raw_table, block, uuid) \
             WHERE p.tenant_id = $1 AND h.raw_table = $2 AND h.uuid = $3 \
             GROUP BY p.session_id ORDER BY p.session_id",
        )
        .bind(tenant.as_uuid())
        .bind(raw_table.as_str())
        .bind(source_table_uuid)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        let sessions = reach
            .into_iter()
            .map(|(session, block)| {
                Ok((
                    self.parse_session_id(session)?,
                    u64::try_from(block).map_err(|e| self.error(e))?,
                ))
            })
            .collect::<Result<_, PostgresError>>()?;
        Ok(PurgeReach::for_tenant(tenant, sessions))
    }

    /// Starts a purge of `rule`'s secret in `tenant`'s `found` copies that `requested_by` asked
    /// for: a run whose steps it lists once it has masked them, its audit row, and the copies'
    /// places and their records' readers, in one transaction.
    pub async fn start_secret_purge(
        &self,
        tenant: TenantId,
        rule: &str,
        requested_by: &str,
        found: &SecretMatches,
    ) -> Result<StartedReplay, PostgresError> {
        let mut tx = self.pool.begin().await.map_err(|e| self.error(e))?;
        let started = self
            .insert_replay(&mut tx, &ReplayTrigger::PurgeSecret)
            .await?;
        sqlx::query(
            "INSERT INTO purges (replay_id, tenant_id, requested_by, rule) VALUES ($1, $2, $3, $4)",
        )
        .bind(started.replay.0)
        .bind(tenant.as_uuid())
        .bind(requested_by)
        .bind(rule)
        .execute(&mut *tx)
        .await
        .map_err(|e| self.error(e))?;

        let mut columns = MatchColumns::default();
        for found in &found.matches {
            columns.push(found).map_err(|e| self.error(e))?;
        }
        let MatchColumns {
            raw_tables,
            blocks,
            offsets,
            places,
            keys,
            events,
            starts,
            ends,
        } = columns;
        sqlx::query(
            "INSERT INTO purge_matches (replay_id, raw_table, block, block_offset, place, \
               attribute_key, event_index, match_start, match_end) \
             SELECT $1, * FROM unnest($2::text[], $3::bigint[], $4::bigint[], $5::text[], \
               $6::text[], $7::integer[], $8::integer[], $9::integer[])",
        )
        .bind(started.replay.0)
        .bind(raw_tables)
        .bind(blocks)
        .bind(offsets)
        .bind(places)
        .bind(keys)
        .bind(events)
        .bind(starts)
        .bind(ends)
        .execute(&mut *tx)
        .await
        .map_err(|e| self.error(e))?;

        let mut columns = ReaderColumns::default();
        for reader in &found.readers {
            columns.push(reader).map_err(|e| self.error(e))?;
        }
        let ReaderColumns {
            raw_tables,
            blocks,
            offsets,
            owners,
            sessions,
        } = columns;
        sqlx::query(
            "INSERT INTO purge_readers (replay_id, raw_table, block, block_offset, owner, \
               session_id) \
             SELECT $1, * FROM unnest($2::text[], $3::bigint[], $4::bigint[], $5::text[], \
               $6::bytea[])",
        )
        .bind(started.replay.0)
        .bind(raw_tables)
        .bind(blocks)
        .bind(offsets)
        .bind(owners)
        .bind(sessions)
        .execute(&mut *tx)
        .await
        .map_err(|e| self.error(e))?;
        tx.commit().await.map_err(|e| self.error(e))?;
        Ok(started)
    }

    /// The copies `replay`, a secret purge's run, masks and their records' readers, with the
    /// tenant they belong to.
    pub async fn read_secret_purge(&self, replay: ReplayId) -> Result<SecretPurge, PostgresError> {
        let tenant: Uuid = sqlx::query_scalar("SELECT tenant_id FROM purges WHERE replay_id = $1")
            .bind(replay.0)
            .fetch_one(&self.pool)
            .await
            .map_err(|e| self.error(e))?;
        let rows: Vec<MatchRow> = sqlx::query_as(
            "SELECT block, block_offset, place, attribute_key, event_index, match_start, \
               match_end \
             FROM purge_matches WHERE replay_id = $1 \
             ORDER BY raw_table, block, block_offset, place, attribute_key, event_index, \
               match_start",
        )
        .bind(replay.0)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        let matches = rows
            .into_iter()
            .map(|row| self.purge_match_from_row(row))
            .collect::<Result<_, _>>()?;
        let rows: Vec<ReaderRow> = sqlx::query_as(
            "SELECT raw_table, block, block_offset, owner, session_id FROM purge_readers \
             WHERE replay_id = $1 ORDER BY raw_table, block, block_offset, owner, session_id",
        )
        .bind(replay.0)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        let readers = rows
            .into_iter()
            .map(|row| self.reader_from_row(row))
            .collect::<Result<_, _>>()?;
        Ok(SecretPurge {
            tenant_id: TenantId::from_uuid(tenant),
            matches: SecretMatches { matches, readers },
        })
    }

    fn purge_match_from_row(&self, row: MatchRow) -> Result<PurgeMatch, PostgresError> {
        let MatchRow {
            block,
            block_offset,
            place,
            attribute_key,
            event_index,
            match_start,
            match_end,
        } = row;
        let event = event_index
            .map(u32::try_from)
            .transpose()
            .map_err(|e| self.error(e))?;
        let kind = place.parse().map_err(|e| self.error(e))?;
        let place = MatchPlace::from_columns(kind, attribute_key, event)
            .ok_or_else(|| self.error(InvalidMatchRowError))?;
        Ok(PurgeMatch {
            record: self.raw_place(block, block_offset)?,
            place,
            range: u32::try_from(match_start).map_err(|e| self.error(e))?
                ..u32::try_from(match_end).map_err(|e| self.error(e))?,
        })
    }

    fn reader_from_row(&self, row: ReaderRow) -> Result<RecordReader, PostgresError> {
        let ReaderRow {
            raw_table,
            block,
            block_offset,
            owner,
            session_id,
        } = row;
        let RawPlace { block, offset } = self.raw_place(block, block_offset)?;
        // A stored session names a harness's session step; a reader without one, a block step.
        let step = match session_id {
            Some(session) => ReaderStep::Session {
                harness: owner.parse().map_err(|e| self.error(e))?,
                session: self.parse_session_id(session)?,
            },
            None => ReaderStep::Blocks {
                owner: owner.parse().map_err(|e| self.error(e))?,
            },
        };
        Ok(RecordReader {
            raw: RawRef {
                table: raw_table.parse().map_err(|e| self.error(e))?,
                block,
                offset,
            },
            step,
        })
    }

    fn raw_place(&self, block: i64, offset: i64) -> Result<RawPlace, PostgresError> {
        Ok(RawPlace {
            block: u64::try_from(block).map_err(|e| self.error(e))?,
            offset: u64::try_from(offset).map_err(|e| self.error(e))?,
        })
    }

    /// Stores `counts`, a session purge's rows per table, unless a try stored them first, so a
    /// retry keeps the counts of what existed when the purge first counted.
    pub async fn record_deleted_counts(
        &self,
        replay: ReplayId,
        counts: &BTreeMap<PurgedTable, u64>,
    ) -> Result<(), PostgresError> {
        let (tables, row_counts): (Vec<&str>, Vec<i64>) = counts
            .iter()
            .map(|(table, &count)| Ok((table.as_str(), i64::try_from(count)?)))
            .collect::<Result<Vec<_>, std::num::TryFromIntError>>()
            .map_err(|e| self.error(e))?
            .into_iter()
            .unzip();
        sqlx::query(
            "UPDATE purges SET counted_tables = $2, row_counts = $3 \
             WHERE replay_id = $1 AND counted_tables IS NULL",
        )
        .bind(replay.0)
        .bind(tables)
        .bind(row_counts)
        .execute(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        Ok(())
    }

    /// Adds `partitions` to those `replay`'s purge rewrites once its last step is done.
    pub async fn add_purge_partitions(
        &self,
        replay: ReplayId,
        partitions: &BTreeSet<TablePartition>,
    ) -> Result<(), PostgresError> {
        let (tables, ids): (Vec<&str>, Vec<&str>) = partitions
            .iter()
            .map(|TablePartition { table, partition }| (table.as_str(), partition.as_str()))
            .unzip();
        sqlx::query(
            "INSERT INTO purge_partitions (replay_id, table_name, partition_id) \
             SELECT $1, * FROM unnest($2::text[], $3::text[]) ON CONFLICT DO NOTHING",
        )
        .bind(replay.0)
        .bind(tables)
        .bind(ids)
        .execute(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        Ok(())
    }

    /// Adds `sessions` to those whose kept match rows `replay`'s purge deletes as it ends.
    pub async fn add_purge_monitor_match_sessions(
        &self,
        replay: ReplayId,
        sessions: &[SessionId],
    ) -> Result<(), PostgresError> {
        let sessions: Vec<&[u8]> = sessions
            .iter()
            .map(|session| session.as_bytes().as_slice())
            .collect();
        sqlx::query(
            "INSERT INTO purge_monitor_match_sessions (replay_id, session_id) \
             SELECT $1, * FROM unnest($2::bytea[]) ON CONFLICT DO NOTHING",
        )
        .bind(replay.0)
        .bind(sessions)
        .execute(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        Ok(())
    }

    /// The purges whose run has done its last step and whose partitions aren't rewritten yet,
    /// oldest first. Expiry's wait until no other of its steps is left but held ones, and those of
    /// sessions that came back do alike, since a batch's sessions share partitions, which one
    /// rewrite then covers.
    pub async fn read_unrewritten_purges(&self) -> Result<Vec<UnrewrittenPurge>, PostgresError> {
        let sql = format!(
            "SELECT p.replay_id, r.run_key, \
               coalesce(array_agg(t.table_name ORDER BY t.table_name, t.partition_id) \
                 FILTER (WHERE t.table_name IS NOT NULL), '{{}}'), \
               coalesce(array_agg(t.partition_id ORDER BY t.table_name, t.partition_id) \
                 FILTER (WHERE t.table_name IS NOT NULL), '{{}}') \
             FROM purges p JOIN replays r USING (replay_id) {STEP_COUNTS} \
             LEFT JOIN purge_partitions t USING (replay_id) \
             WHERE r.ended_at IS NULL AND n.steps_done = n.steps_total \
               AND NOT (p.requested_by = ANY($1) AND EXISTS ( \
                 SELECT FROM purges q JOIN replay_steps s USING (replay_id) \
                 WHERE q.requested_by = p.requested_by AND s.state <> 'done' \
                   AND s.held_at IS NULL)) \
             GROUP BY p.replay_id, r.run_key ORDER BY p.replay_id"
        );
        let rows: Vec<(i64, Uuid, Vec<String>, Vec<String>)> =
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind([expiry::REQUESTED_BY, deleted::REQUESTED_BY])
                .fetch_all(&self.pool)
                .await
                .map_err(|e| self.error(e))?;
        rows.into_iter()
            .map(|(replay, key, tables, ids)| {
                let partitions = tables
                    .into_iter()
                    .zip(ids)
                    .map(|(table, partition)| {
                        Ok(TablePartition {
                            table: table.parse().map_err(|e| self.error(e))?,
                            partition: PartitionId(partition),
                        })
                    })
                    .collect::<Result<_, PostgresError>>()?;
                Ok(UnrewrittenPurge {
                    replay: ReplayId(replay),
                    key: ReplayKey(key),
                    partitions,
                })
            })
            .collect()
    }

    /// Ends `replay`'s purge once its partitions are rewritten, so no old byte of what it removed
    /// is left, in one transaction: deletes the messages about the session it purged; deletes the
    /// kept match rows of every session it recorded,
    /// holding its tenant's monitor-matches lock alone, so a run's write in flight lands first and
    /// loses its rows too; takes the next fence generation, so a run that took an earlier one keeps
    /// no rows; and clears its run's stall. A retry runs the same transaction again, and ending a
    /// purge that has ended does nothing, so two runners that both end it delete only what it
    /// recorded before the first end.
    pub async fn end_purge(&self, replay: ReplayId) -> Result<(), PostgresError> {
        let mut tx = self.pool.begin().await.map_err(|e| self.error(e))?;
        let tenant: Option<Uuid> =
            sqlx::query_scalar("SELECT tenant_id FROM purges WHERE replay_id = $1")
                .bind(replay.0)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| self.error(e))?;
        if let Some(tenant) = tenant {
            sqlx::query(XACT_LOCK_SQL)
                .bind(LockKey::MonitorMatches(TenantId::from_uuid(tenant)).to_string())
                .execute(&mut *tx)
                .await
                .map_err(|e| self.error(e))?;
        }

        // Statements of their own after the lock, so their snapshots see another end that held it
        // first and every run's write that did.
        let has_ended: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM replays WHERE replay_id = $1 AND ended_at IS NOT NULL)",
        )
        .bind(replay.0)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| self.error(e))?;
        if has_ended {
            return tx.commit().await.map_err(|e| self.error(e));
        }
        // A run with no audit row recorded no session, so it has no kept rows to delete.
        if let Some(tenant) = tenant {
            sqlx::query(
                "DELETE FROM monitor_match_rows m USING purge_monitor_match_sessions s \
                 WHERE s.replay_id = $1 AND m.tenant_id = $2 AND m.session_id = s.session_id",
            )
            .bind(replay.0)
            .bind(tenant)
            .execute(&mut *tx)
            .await
            .map_err(|e| self.error(e))?;
            sqlx::query(
                "DELETE FROM notifications n USING purges p \
                 WHERE p.replay_id = $1 AND n.tenant_id = p.tenant_id \
                     AND n.session_id = p.session_id",
            )
            .bind(replay.0)
            .execute(&mut *tx)
            .await
            .map_err(|e| self.error(e))?;
        }
        sqlx::query(
            "WITH ended AS (UPDATE replays SET ended_at = now(), \
                 stalled_since = NULL, stall_kind = NULL, stall_reason = NULL \
               WHERE replay_id = $1 RETURNING replay_id) \
             UPDATE purges SET ended_fence_generation = nextval('monitor_match_fence') \
             WHERE replay_id IN (SELECT replay_id FROM ended)",
        )
        .bind(replay.0)
        .execute(&mut *tx)
        .await
        .map_err(|e| self.error(e))?;
        tx.commit().await.map_err(|e| self.error(e))
    }

    /// Removes every queued entry of `tenant`'s `units`, of every linker.
    pub async fn dequeue_units_of_every_linker(
        &self,
        tenant: TenantId,
        units: &[EventId],
    ) -> Result<(), PostgresError> {
        let units: Vec<&[u8]> = units
            .iter()
            .map(|unit| unit.as_bytes().as_slice())
            .collect();
        sqlx::query("DELETE FROM link_queue WHERE tenant_id = $1 AND unit = ANY($2)")
            .bind(tenant.as_uuid())
            .bind(&units)
            .execute(&self.pool)
            .await
            .map_err(|e| self.error(e))?;
        Ok(())
    }

    /// `tenant`'s purges newest first, at most `limit` of them, those whose row id is below
    /// `before` when given.
    pub async fn read_purges(
        &self,
        tenant: TenantId,
        before: Option<u64>,
        limit: u32,
    ) -> Result<Vec<Purge>, PostgresError> {
        let before = before
            .map(i64::try_from)
            .transpose()
            .map_err(|e| self.error(e))?;
        let sql = purge_query(
            "WHERE p.tenant_id = $1 AND ($2::bigint IS NULL OR p.replay_id < $2) \
             ORDER BY p.replay_id DESC LIMIT $3",
        );
        let rows: Vec<PurgeRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(tenant.as_uuid())
            .bind(before)
            .bind(i64::from(limit))
            .fetch_all(&self.pool)
            .await
            .map_err(|e| self.error(e))?;
        rows.into_iter()
            .map(|row| self.purge_from_row(row))
            .collect()
    }

    /// `tenant`'s purge `key`; `None` when it has none.
    pub async fn read_purge(
        &self,
        tenant: TenantId,
        key: ReplayKey,
    ) -> Result<Option<Purge>, PostgresError> {
        let sql = purge_query("WHERE p.tenant_id = $1 AND r.run_key = $2");
        let row: Option<PurgeRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(tenant.as_uuid())
            .bind(key.0)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| self.error(e))?;
        row.map(|row| self.purge_from_row(row)).transpose()
    }

    fn purge_from_row(&self, row: PurgeRow) -> Result<Purge, PostgresError> {
        let PurgeRow {
            replay_id,
            run_key,
            trigger,
            requested_by,
            started_at,
            ended_at,
            session_id,
            rule,
            steps_done,
            steps_total,
            stalled_since,
            stall_kind,
            stall_reason,
            counted_tables,
            row_counts,
            session_count,
            masked_match_count,
            masked_tables,
            masked_counts,
        } = row;
        let count = |n: i64| u64::try_from(n).map_err(|e| self.error(e));
        let table_counts = |tables: Option<Vec<String>>, counts: Option<Vec<i64>>| {
            tables
                .unwrap_or_default()
                .into_iter()
                .zip(counts.unwrap_or_default())
                .map(|(table, n)| {
                    Ok(TableRowCount {
                        table: table.parse().map_err(|e| self.error(e))?,
                        row_count: count(n)?,
                    })
                })
                .collect::<Result<Vec<_>, PostgresError>>()
        };
        let trigger: ReplayTriggerKind = trigger.parse().map_err(|e| self.error(e))?;
        let target = match (trigger, session_id, rule) {
            (ReplayTriggerKind::PurgeSession, Some(session), None) => PurgeTarget::Session {
                session_id: self.parse_session_id(session)?,
                deleted: table_counts(counted_tables, row_counts)?,
            },
            (ReplayTriggerKind::PurgeSecret, None, Some(rule)) => PurgeTarget::Secret {
                rule,
                session_count: count(session_count)?,
                masked_match_count: count(masked_match_count)?,
                masked: table_counts(masked_tables, masked_counts)?,
            },
            (
                ReplayTriggerKind::VersionBump
                | ReplayTriggerKind::Session
                | ReplayTriggerKind::Owner
                | ReplayTriggerKind::All
                | ReplayTriggerKind::PurgeSession
                | ReplayTriggerKind::PurgeSecret,
                _,
                _,
            ) => return Err(self.error(NotAPurgeError(trigger))),
        };
        // The table's checks set the three together.
        let stall = match (stall_kind, stalled_since, stall_reason) {
            (Some(kind), Some(since), Some(reason)) => Some(ReplayStall {
                kind: kind.parse().map_err(|e| self.error(e))?,
                since,
                reason,
            }),
            _ => None,
        };
        Ok(Purge {
            key: ReplayKey(run_key),
            row_id: count(replay_id)?,
            requested_by,
            requested_at: started_at,
            ended_at,
            steps_done: count(steps_done)?,
            steps_total: steps_total.map(count).transpose()?,
            stall,
            target,
        })
    }
}

/// The statement that selects each purge as [`PurgeRow`] reads it, from `purges p` joined to its
/// run `r`, the counts of its masked copies `m` and its step counts `n` ([`STEP_COUNTS`]),
/// followed by `clauses`: its `WHERE`, and any `ORDER BY` and `LIMIT`.
fn purge_query(clauses: &str) -> String {
    format!(
        "SELECT {PURGE_COLUMNS} FROM purges p JOIN replays r USING (replay_id) \
         LEFT JOIN LATERAL (SELECT array_agg(raw_table ORDER BY raw_table) AS masked_tables, \
            array_agg(n ORDER BY raw_table) AS masked_counts \
            FROM (SELECT raw_table, count(DISTINCT (block, block_offset)) AS n FROM purge_matches \
              WHERE replay_id = p.replay_id GROUP BY raw_table) t) m ON true \
         {STEP_COUNTS} {clauses}"
    )
}

/// The columns [`PurgeRow`] reads from the joins [`purge_query`] makes, with a secret purge's
/// counts of its sessions, copies and records.
const PURGE_COLUMNS: &str = "p.replay_id, r.run_key, r.trigger, p.requested_by, r.started_at, \
     r.ended_at, p.session_id, p.rule, n.steps_done, n.steps_total, r.stalled_since, \
     r.stall_kind, r.stall_reason, p.counted_tables, p.row_counts, \
     (SELECT count(DISTINCT (owner, session_id)) FROM purge_readers \
        WHERE replay_id = p.replay_id AND session_id IS NOT NULL) AS session_count, \
     (SELECT count(*) FROM purge_matches WHERE replay_id = p.replay_id) AS masked_match_count, \
     m.masked_tables, m.masked_counts";

/// A purge as [`purge_query`] selects it.
#[derive(FromRow)]
struct PurgeRow {
    replay_id: i64,
    run_key: Uuid,
    trigger: String,
    requested_by: String,
    started_at: DateTime<Utc>,
    ended_at: Option<DateTime<Utc>>,
    session_id: Option<Vec<u8>>,
    rule: Option<String>,
    steps_done: i64,
    steps_total: Option<i64>,
    stalled_since: Option<DateTime<Utc>>,
    stall_kind: Option<String>,
    stall_reason: Option<String>,
    counted_tables: Option<Vec<String>>,
    row_counts: Option<Vec<i64>>,
    session_count: i64,
    masked_match_count: i64,
    masked_tables: Option<Vec<String>>,
    masked_counts: Option<Vec<i64>>,
}

/// A run read as a purge whose trigger, session and rule are no purge's.
#[derive(Debug, Error)]
#[error("a purge's run has trigger {0:?} with no session or rule of its kind")]
struct NotAPurgeError(ReplayTriggerKind);

/// A stored match whose columns spell no place.
#[derive(Debug, Error)]
#[error("a stored match's columns spell no place")]
struct InvalidMatchRowError;

/// A `purge_matches` row.
#[derive(FromRow)]
struct MatchRow {
    block: i64,
    block_offset: i64,
    place: String,
    attribute_key: Option<String>,
    event_index: Option<i32>,
    match_start: i32,
    match_end: i32,
}

/// A `purge_readers` row.
#[derive(FromRow)]
struct ReaderRow {
    raw_table: String,
    block: i64,
    block_offset: i64,
    owner: String,
    session_id: Option<Vec<u8>>,
}

/// [`PurgeMatch`]es as the columns `start_secret_purge` unnests.
#[derive(Default)]
struct MatchColumns<'m> {
    raw_tables: Vec<&'static str>,
    blocks: Vec<i64>,
    offsets: Vec<i64>,
    places: Vec<&'static str>,
    keys: Vec<Option<&'m str>>,
    events: Vec<Option<i32>>,
    starts: Vec<i32>,
    ends: Vec<i32>,
}

impl<'m> MatchColumns<'m> {
    fn push(&mut self, found: &'m PurgeMatch) -> Result<(), std::num::TryFromIntError> {
        let PurgeMatch {
            record,
            place,
            range,
        } = found;
        let PlaceColumns { kind, key, event } = place.columns();
        self.raw_tables.push(kind.raw_table().as_str());
        self.blocks.push(i64::try_from(record.block)?);
        self.offsets.push(i64::try_from(record.offset)?);
        self.places.push(kind.as_str());
        self.keys.push(key);
        self.events.push(event.map(i32::try_from).transpose()?);
        self.starts.push(i32::try_from(range.start)?);
        self.ends.push(i32::try_from(range.end)?);
        Ok(())
    }
}

/// [`RecordReader`]s as the columns `start_secret_purge` unnests.
#[derive(Default)]
struct ReaderColumns<'r> {
    raw_tables: Vec<&'static str>,
    blocks: Vec<i64>,
    offsets: Vec<i64>,
    owners: Vec<&'r str>,
    sessions: Vec<Option<&'r [u8]>>,
}

impl<'r> ReaderColumns<'r> {
    fn push(&mut self, reader: &'r RecordReader) -> Result<(), std::num::TryFromIntError> {
        let RecordReader { raw, step } = reader;
        let (owner, session) = match step {
            ReaderStep::Session { harness, session } => {
                (harness.as_str(), Some(session.as_bytes().as_slice()))
            }
            ReaderStep::Blocks { owner } => (owner.as_str(), None),
        };
        self.raw_tables.push(raw.table.as_str());
        self.blocks.push(i64::try_from(raw.block)?);
        self.offsets.push(i64::try_from(raw.offset)?);
        self.owners.push(owner);
        self.sessions.push(session);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use scry_schema::{RowHeader, SessionEndRow, StepStatus};

    use super::*;
    use crate::server::replay::STEP_BLOCKS;
    use crate::test_util::header;

    fn found(place: MatchPlace, range: Range<u32>) -> (MatchPlace, Range<u32>) {
        (place, range)
    }

    // A session's row is purged from a record up to the block its purge reached, that block
    // included; a later record's row and another session's row are kept.
    #[test]
    fn a_row_is_purged_up_to_its_sessions_reach_included() {
        let tenant = TenantId::from_uuid(Uuid::from_u128(1));
        let [purged, other] = [1, 2].map(|byte| SessionId::from_bytes([byte; 16]));
        let reach = PurgeReach::for_tenant(tenant, BTreeMap::from([(purged, 10)]));
        let end = |session_id, block| {
            let header = RowHeader {
                raw_ref: RawRef {
                    table: RawTable::Logs,
                    block,
                    offset: 0,
                },
                ..header(tenant, EventId::from_bytes([3; 16]), "test.events")
            };
            CoreRow::SessionEnd(Box::new(SessionEndRow {
                end_time: header.ts,
                header,
                session_id,
                status: StepStatus::Ok,
                reason: None,
            }))
        };
        let cases = [
            (purged, 9, true),
            (purged, 10, true),
            (purged, 11, false),
            (other, 10, false),
        ];
        for (session, block, expected) in cases {
            assert_eq!(
                reach.is_purged(&end(session, block)),
                expected,
                "block {block}"
            );
        }
    }

    #[test]
    fn a_records_matches_mask_in_one_update_binding_places_keys_and_lengths() {
        let prompt = || "gen_ai.prompt".to_owned();
        let places = [
            found(MatchPlace::SpanAttribute(prompt()), 2..5),
            found(MatchPlace::SpanAttribute(prompt()), 9..11),
            found(
                MatchPlace::EventAttribute {
                    event: 1,
                    key: "detail".to_owned(),
                },
                0..4,
            ),
            found(
                MatchPlace::EventAttribute {
                    event: 1,
                    key: prompt(),
                },
                3..4,
            ),
        ];
        let places: Vec<(&MatchPlace, Range<u32>)> = places
            .iter()
            .map(|(place, range)| (place, range.clone()))
            .collect();
        let update = MaskAssignments::new(&places);
        assert_eq!(update.keys, ["gen_ai.prompt", "detail"]);
        assert_eq!(update.numbers, [3, 3, 2, 10, 2, 4, 1, 1, 4]);
        assert_eq!(
            update.assignments,
            "SpanAttributes = mapUpdate(SpanAttributes, map({k0:String}, \
             overlay(overlay(SpanAttributes[{k0:String}], repeat('*', {n0:UInt32}), {n1:UInt32}, \
             {n0:UInt32}), repeat('*', {n2:UInt32}), {n3:UInt32}, {n2:UInt32}))), \
             `Events.Attributes` = arrayMap((m, i) -> multiIf(i = {n4:UInt32}, mapUpdate(m, \
             map({k1:String}, overlay(m[{k1:String}], repeat('*', {n5:UInt32}), {n6:UInt32}, \
             {n5:UInt32}), {k0:String}, overlay(m[{k0:String}], repeat('*', {n7:UInt32}), \
             {n8:UInt32}, {n7:UInt32}))), m), `Events.Attributes`, \
             arrayEnumerate(`Events.Attributes`))"
        );
    }

    #[test]
    fn a_log_body_and_an_attribute_keyed_body_mask_apart() {
        let places = [
            found(MatchPlace::LogBody, 0..3),
            found(MatchPlace::LogAttribute("Body".to_owned()), 1..2),
        ];
        let places: Vec<(&MatchPlace, Range<u32>)> = places
            .iter()
            .map(|(place, range)| (place, range.clone()))
            .collect();
        let update = MaskAssignments::new(&places);
        assert!(update.assignments.starts_with("Body = overlay(Body, "));
        assert!(
            update
                .assignments
                .contains("LogAttributes = mapUpdate(LogAttributes, map({k0:String}"),
            "{}",
            update.assignments
        );
        assert_eq!(update.keys, ["Body"]);
    }

    #[test]
    fn a_stored_place_reads_back_as_itself_and_a_mismatched_one_as_none() {
        for place in [
            MatchPlace::LogBody,
            MatchPlace::LogAttribute("Body".to_owned()),
            MatchPlace::SpanAttribute("k".to_owned()),
            MatchPlace::EventAttribute {
                event: 2,
                key: "k".to_owned(),
            },
        ] {
            let PlaceColumns { kind, key, event } = place.columns();
            assert_eq!(kind.as_str().parse::<PlaceKind>().ok(), Some(kind));
            assert_eq!(
                MatchPlace::from_columns(kind, key.map(str::to_owned), event),
                Some(place)
            );
        }
        for (kind, key, event) in [
            (PlaceKind::LogBody, Some("k"), None),
            (PlaceKind::LogAttribute, None, None),
            (PlaceKind::SpanAttribute, Some("k"), Some(0)),
            (PlaceKind::EventAttribute, Some("k"), None),
        ] {
            assert_eq!(
                MatchPlace::from_columns(kind, key.map(str::to_owned), event),
                None
            );
        }
        assert!("body".parse::<PlaceKind>().is_err());
    }

    #[test]
    fn a_secret_purge_replays_each_session_once_and_records_of_no_session_in_block_steps() {
        let tenant = TenantId::from_uuid(Uuid::from_u128(1));
        let harness: HarnessKind = "test-replay".parse().expect("a valid kind");
        let session = SessionId::from_bytes([7; 16]);
        let at = |block: u64, session: Option<SessionId>| RecordReader {
            raw: RawRef {
                table: RawTable::Logs,
                block,
                offset: 0,
            },
            step: match session {
                Some(session) => ReaderStep::Session {
                    harness: harness.clone(),
                    session,
                },
                None => ReaderStep::Blocks {
                    owner: ExtId::from(&harness),
                },
            },
        };
        // Two records in one session, and two steps and two blocks of records that name none.
        let step = u64::try_from(STEP_BLOCKS).expect("a step's blocks fit");
        let readers: Vec<RecordReader> = [at(1, Some(session)), at(2, Some(session))]
            .into_iter()
            .chain((1..=2 * step + 2).map(|block| at(block, None)))
            .collect();
        let steps: Vec<(Option<SessionId>, Vec<u64>)> = secret_purge_steps(tenant, &readers)
            .into_iter()
            .map(|step| match step {
                ReplayStep::Session { session_id, .. } => (Some(session_id), Vec::new()),
                ReplayStep::Blocks { blocks, .. } => (None, blocks.into_vec()),
            })
            .collect();
        assert_eq!(
            steps,
            [
                (Some(session), Vec::new()),
                (None, (step + 3..=2 * step + 2).collect()),
                (None, (3..=step + 2).collect()),
                (None, vec![1, 2]),
            ]
        );
    }

    #[test]
    fn every_purged_table_parses_back_from_its_name() {
        let tables = RawTable::ALL
            .iter()
            .map(|&table| PurgedTable::Raw(table))
            .chain(CoreTable::ALL.iter().map(|&table| PurgedTable::Core(table)))
            .chain([
                PurgedTable::PipelineRange,
                PurgedTable::SessionBlock,
                PurgedTable::Link,
                PurgedTable::CallLine,
                PurgedTable::SessionFact,
                PurgedTable::SessionStep,
                PurgedTable::SlowThreshold,
            ]);
        for table in tables {
            assert_eq!(table.as_str().parse::<PurgedTable>().ok(), Some(table));
        }
        assert!("core_monitor_run".parse::<PurgedTable>().is_err());
    }

    #[test]
    fn a_metric_points_text_is_its_attributes_and_no_spans() {
        let attributes = BTreeMap::from([("reason".to_owned(), "too_large".to_owned())]);
        let place = RawPlace {
            block: 1,
            offset: 0,
        };
        let point = RawRecord {
            block: 1,
            offset: 0,
            tenant_id: TenantId::from_uuid(Uuid::from_u128(1)),
            stream: "scry.agent".parse().expect("a valid stream"),
            resource: BTreeMap::new(),
            host: None,
            harness_version: None,
            signal: RawSignal::Metric(scry_pipeline::RawMetric {
                name: "scry.agent.dropped_records".to_owned(),
                unit: "{record}".to_owned(),
                time: DateTime::UNIX_EPOCH,
                point: scry_schema::MetricPoint::Gauge,
                value: scry_schema::PointValue(1.0),
                attributes: attributes.clone(),
            }),
        };
        let unreadable = RecordText::Metric {
            attributes: attributes.clone(),
        };
        for row in [Ok(point), Err(unreadable)] {
            assert_eq!(
                ScannedRecord::new(place, row).text(),
                RecordTextView::Metric {
                    attributes: &attributes
                }
            );
        }
    }
}
