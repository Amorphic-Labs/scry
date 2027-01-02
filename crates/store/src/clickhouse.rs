//! The ClickHouse client: raw range reads, core inserts with tokens, and query execution.
#![expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse query parameters are spelled {name:Type}"
)]

pub(crate) mod raw;
pub(crate) mod rows;

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::ops::RangeInclusive;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use backon::{ExponentialBuilder, Retryable as _};
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use clickhouse::query::{BytesCursor, Query};
use clickhouse::serde::chrono::datetime64::nanos;
use clickhouse::{Client, Row, RowOwned, RowRead, RowWrite};
use scry_pipeline::{RawRecord, envelope};
use scry_query::{
    CompiledMetric, CompiledQuery, DAYS_PARAM_SQL, MetricPage, MetricRow,
    PREVIOUS_BRACKETING_SAMPLE_COUNT, PRICE_DICTIONARIES, Param, ParamValue, RelinkedCount,
    SESSIONS_PARAM_SQL, TimeRange,
};
use scry_schema::{
    CALL_LINE_TABLE, CoreRow, CoreTable, EventId, ExtId, HarnessKind, HostPath, Link, LinkBatch,
    LinkerId, PipelineRangeRow, RawRef, RawTable, ReadStats, SESSION_STEP_TABLE,
    SLOW_THRESHOLD_TABLE, SessionColumn, SessionId, StreamName, TableRows, TenantId, TraceId,
    TurnId, Unit,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use thiserror::Error;
use tokio::sync::{OnceCell, OwnedSemaphorePermit, Semaphore};
use tracing::Instrument as _;
use uuid::Uuid;

use crate::clickhouse::raw::RawRow;
use crate::server::mcp::QuerySqlError;
use crate::server::purge::PurgedTable;
use crate::server::replay::{ReplayScope, staging_table};
use crate::token::DedupToken;
use crate::{
    ClickHouseConfig, DatabaseName, DaysSettlePass, Inserted, InvalidStoredValueError, Password,
    PlannedCursor, PostgresError, SessionsSettlePass, SettlePass, StoredDay,
};

/// The most estimated `RowBinary` bytes one normalize insert carries, for every core table. Part of
/// each core insert's token, so a changed budget never reuses a token.
pub(crate) const CORE_INSERT_BUDGET_BYTES: usize = 1 << 20;

/// The most bytes of records one raw read streams, kept or not, before it gives up.
///
/// About what 7 of the largest blocks hold, each one async-insert flush of just under 10 MiB plus
/// one record of up to 8 MiB. Scan passes and a replay's reads read within it; a range or list over
/// it is read again in halves, down to a single block, which is read whole.
///
/// [`PlannedCursor::shrink`] relies on a read that fitted it fitting again on a rerun, so a
/// release that lowers it, or that counts more bytes for the same records (`RawRow::size_bytes`,
/// `RawRecord`'s layout included), is safe only once no saved plan has landed part of its
/// inserts.
pub const RAW_READ_BUDGET_BYTES: usize = 128 << 20;

/// ClickHouse's error codes that pass once other work finishes: `MEMORY_LIMIT_EXCEEDED` (241)
/// and `TOO_MANY_SIMULTANEOUS_QUERIES` (202).
pub(crate) const TRANSIENT_CODES: [u32; 2] = [241, 202];

/// How many more times a request refused with a transient code runs.
const TRANSIENT_RETRIES: usize = 3;

/// The wait before the first retry. Each later wait doubles, and jitter adds up to as much again,
/// so the waits are 100 to 200, 200 to 400 and 400 to 800 ms: a pass holds its permit while it
/// waits.
const TRANSIENT_FIRST_WAIT: Duration = Duration::from_millis(100);

/// How long one attempt may take: far above any range read, existence check or token insert.
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(60);

/// The code ClickHouse refused a request with; `None` for an error that isn't ClickHouse's
/// refusal, or one whose message names no code.
pub(crate) fn refusal_code(error: &clickhouse::error::Error) -> Option<u32> {
    let clickhouse::error::Error::BadResponse(message) = error else {
        return None;
    };
    message_code(message)
}

/// The code an error message of ClickHouse's names. Its text starts `Code: <n>`, followed by
/// ClickHouse's message unless the response had no body.
pub(crate) fn message_code(message: &str) -> Option<u32> {
    let code = message.strip_prefix("Code: ")?;
    code.split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

/// Whether ClickHouse refused a request with one of [`TRANSIENT_CODES`].
pub(crate) fn is_transient(error: &clickhouse::error::Error) -> bool {
    refusal_code(error).is_some_and(|code| TRANSIENT_CODES.contains(&code))
}

/// Whether ClickHouse refused `error`'s request, or one it was caused by, for load, or a query
/// waited out its turn among the readers.
///
/// The codes are `MEMORY_LIMIT_EXCEEDED` (241) and `TOO_MANY_SIMULTANEOUS_QUERIES` (202). Either
/// way the request may pass once other work finishes.
pub fn is_busy(error: &(dyn Error + 'static)) -> bool {
    std::iter::successors(Some(error), |&error| error.source()).any(|error| {
        error
            .downcast_ref::<clickhouse::error::Error>()
            .is_some_and(is_transient)
            || matches!(
                error.downcast_ref::<QuerySqlError>(),
                Some(QuerySqlError::Refused { code: Some(code), .. }) if code.is_load()
            )
            || error.is::<NoReaderTurnError>()
    })
}

/// How many feature and reader queries run at once on the shared turns, every query but a session's
/// reads; the rest wait their turn. A Usage page load starts about 22, each up to 272 MB, and a
/// wave of them can take ClickHouse to its 3 GiB cap: four of those would hold about 1.1 GB
/// (estimated from the one query, not measured together).
const READER_QUERIES_MAX: usize = 4;

/// How many reads of one session (its header, timeline and messages) run at once, on turns of
/// their own: a bulkhead between these small reads keyed by a session and the range reads of
/// metrics and lists, up to 272 MB each, so a wave of range reads doesn't queue a session's
/// first screen, nor session reads a range read. A first screen issues 11 such reads, so eight
/// turns run most of them at once. Each peaks at about 51 MB, so the eight turns hold about
/// 408 MB besides the shared turns.
const SESSION_READER_QUERIES_MAX: usize = 8;

/// The turns a feature or reader query waits for one of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReaderPool {
    /// The 4 turns every query but a session's reads shares.
    Shared,
    /// The 8 turns of a session's reads: its header, timeline and messages.
    Session,
}

/// How long a query waits for a turn of its [`ReaderPool`] before it answers busy. A turn's query
/// runs at most the readers' 60 s `max_execution_time`, so a query that waits this long and then
/// runs to that limit answers within 120 s, under the web client's 180 s request timeout, which
/// leaves a query limit's margin for the answer to arrive. The bound is per query: a request that
/// runs reader queries one after another waits for each.
const READER_TURN_WAIT_MAX: Duration = Duration::from_secs(60);

/// No reader turn freed within the 60 s a query waits for one: the queries ahead of this one
/// would hold it past when its caller gives up. The query left the queue without running.
#[derive(Debug, Error)]
#[error("no reader turn freed within {READER_TURN_WAIT_MAX:?}")]
pub struct NoReaderTurnError;

/// One reader turn of a [`ReaderPool`], held while query `query_id` runs. Dropped before
/// [`Self::end`], as when the request it answers goes away, it kills the query, which dropping the
/// request doesn't stop, and only then lets the next query run. Every path through a query that
/// ran to an answer or an error ends its turn, so only a request that went away kills.
#[must_use = "a turn dropped unended kills its query"]
pub(crate) struct ReaderTurn {
    permit: Option<OwnedSemaphorePermit>,
    client: Client,
    query_id: Uuid,
}

impl ReaderTurn {
    /// Ends the turn of a query that has finished.
    pub(crate) fn end(mut self) {
        self.permit = None;
    }
}

/// Kills query `query_id` as `client`, waiting at most [`KILL_TIMEOUT`] for it to stop.
async fn kill_query(client: &Client, query_id: Uuid) -> Result<(), clickhouse::error::Error> {
    let kill = client
        .query("KILL QUERY WHERE query_id = {query_id:String} SYNC")
        .param("query_id", query_id.to_string())
        .execute();
    tokio::time::timeout(KILL_TIMEOUT, kill)
        .await
        .unwrap_or(Err(clickhouse::error::Error::TimedOut))
}

impl Drop for ReaderTurn {
    fn drop(&mut self) {
        let Some(permit) = self.permit.take() else {
            return;
        };
        let (client, query_id) = (self.client.clone(), self.query_id);
        tokio::spawn(
            async move {
                if let Err(err) = kill_query(&client, query_id).await {
                    tracing::debug!(
                        %query_id,
                        error = &err as &dyn Error,
                        "cannot stop a query whose request went away"
                    );
                }
                drop(permit);
            }
            .in_current_span(),
        );
    }
}

/// `rows` in input order, split into chunks of at most `budget_bytes` estimated bytes. Every
/// chunk holds at least one row, and a chunk above the budget holds exactly one. Fails when a
/// row's size can't be estimated.
fn chunks_within(
    rows: TableRows,
    budget_bytes: usize,
) -> Result<Vec<TableRows>, serde_json::Error> {
    // Greedy in input order, so the boundaries depend only on the rows and the budget.
    let mut ends = Vec::new();
    let mut bytes = 0;
    for (index, row) in rows.rows().iter().enumerate() {
        let size = estimated_core_row_bytes(row)?;
        if index > 0 && bytes + size > budget_bytes {
            ends.push(index);
            bytes = 0;
        }
        bytes += size;
    }
    if ends.is_empty() {
        return Ok(vec![rows]);
    }
    ends.push(rows.rows().len());
    let mut remaining = rows.into_rows().into_iter();
    let mut start = 0;
    let mut chunks = Vec::with_capacity(ends.len());
    for end in ends {
        chunks.extend(TableRows::group(remaining.by_ref().take(end - start)));
        start = end;
    }
    Ok(chunks)
}

/// Where a core insert lands, and which stored rows its existence check finds.
#[derive(Clone, Copy)]
pub(crate) enum CoreTarget<'s> {
    /// The rows' core table: a row whose `event_id` is stored there is left out.
    Core,
    /// The core table's staging copy, for a replay step whose swap replaces `scope`'s rows: a
    /// row whose `event_id` is staged already is left out, and so, for a block step's scope, is
    /// one stored in the core table outside `scope`, as it would be once the swap has deleted
    /// `scope`'s rows. A sessions scope's check reads staging alone.
    Staging(&'s ReplayScope),
}

impl<'s> CoreTarget<'s> {
    /// The scope outside which the existence check also reads the core table, or `None` when it
    /// reads only the table the rows land in.
    fn scope_outside(self) -> Option<&'s ReplayScope> {
        match self {
            // A sessions scope's `event_id`s each belong to one session and hash its owner, the
            // harness whose streams `scope` replaces, so no other owner's row of a session in
            // `scope` shares one.
            Self::Core | Self::Staging(ReplayScope::Sessions { .. }) => None,
            // A record of a block step re-sent in a block outside the step's blocks keeps its
            // stored row under the same `event_id`, so the check counts the replayed one as a
            // duplicate.
            Self::Staging(
                scope @ (ReplayScope::Sessionless { .. } | ReplayScope::ConnectorBlocks { .. }),
            ) => Some(scope),
        }
    }

    /// The table `table`'s rows land in.
    fn table_name(self, table: CoreTable) -> String {
        match self {
            Self::Core => table.as_str().to_owned(),
            Self::Staging(_) => staging_table(table),
        }
    }

    /// The query of which of one tenant's `event_id`s, of `session_set` ([`KeyPrefix::Sessions`]),
    /// count as stored for `table`'s rows, bound with [`Self::bind`], with the columns a row
    /// type's `?fields` names.
    fn existing_sql(
        self,
        table: CoreTable,
        session_set: SessionSet<'_>,
        window: Option<&MetricWindow<'_>>,
    ) -> String {
        let mut condition = stored_condition(KeyPrefix::Sessions { table, session_set }, IDS);
        // The scry connector hashes both the metric name and the exact timestamp into
        // point_id. Only for these points can the check use the whole sort key safely.
        if window.is_some() {
            condition.push_str(
                " AND metric IN {metrics:Array(String)} \
                 AND ts BETWEEN fromUnixTimestamp64Nano({first_ns:Int64}) \
                            AND fromUnixTimestamp64Nano({last_ns:Int64})",
            );
        }
        let landed = format!(
            "SELECT ?fields FROM {} WHERE {condition}",
            self.table_name(table)
        );
        match self.scope_outside() {
            None => landed,
            Some(scope) => format!(
                "SELECT ?fields FROM {table} WHERE {condition} AND NOT ({}) UNION ALL {landed}",
                scope.condition(table)
            ),
        }
    }

    /// `query`, of [`Self::existing_sql`], with the target's own parameters bound.
    fn bind(self, query: Query) -> Query {
        match self.scope_outside() {
            Some(scope) => scope.bind(query),
            None => query,
        }
    }
}

/// The columns after `tenant_id` that lead a table's sort key and that an existence check
/// filters by beside `event_id`, so it reads only their granules, not the whole table.
#[derive(Clone, Copy, Debug)]
pub(crate) enum KeyPrefix<'s> {
    /// Rows of `table` of `session_set`, when `table` sorts by session ([`sorts_by_session`]);
    /// any session's rows otherwise.
    Sessions {
        table: CoreTable,
        session_set: SessionSet<'s>,
    },
    /// One planned range's counts in `core_pipeline_range`: the rows of the normalizers
    /// `{normalizers}` over `{raw_table}` whose first block lies in the range, `{block_first}` to
    /// `{block_last}`, as every row a pass of the range counts does. A row's `event_id` names its
    /// pass's counts token and its normalizer, so the normalizer's version needs no filter.
    Range,
}

/// The sessions an existence check's rows belong to.
#[derive(Clone, Copy, Debug)]
pub(crate) enum SessionSet<'s> {
    /// The sessions an SQL set names.
    In(&'s str),
    /// No session: the rows are looked for among those whose `session_id` is null.
    Null,
    /// Any session, as a connector's block step's rows may name: the check reads every session's
    /// rows.
    Any,
}

/// The condition of every existence check: one tenant's rows, at any `ts`, whose `event_id` is in
/// `ids`, an SQL set, among those `prefix` picks.
pub(crate) fn stored_condition(prefix: KeyPrefix<'_>, ids: &str) -> String {
    let prefix = match prefix {
        KeyPrefix::Sessions { table, session_set } => {
            match (session_set, sorts_by_session(table)) {
                (SessionSet::In(sessions), true) => format!(" AND session_id IN {sessions}"),
                // A row of no session is stored, if at all, among the null sessions the sort key
                // keeps together, since every `event_id` belongs to one session: the fixture test
                // `assert_one_session_and_row_per_key` holds it, and `EventId::for_extra_field` and
                // `EventId::for_uncounted_record` hash the session into the ids of the two
                // session-sorted tables whose `session_id` is Nullable.
                (SessionSet::Null, true) => " AND session_id IS NULL".to_owned(),
                (SessionSet::In(_) | SessionSet::Null, false) | (SessionSet::Any, _) => {
                    String::new()
                }
            }
        }
        KeyPrefix::Range => " AND normalizer IN {normalizers:Array(String)} \
            AND raw_table = {raw_table:String} \
            AND block_first BETWEEN {block_first:UInt64} AND {block_last:UInt64}"
            .to_owned(),
    };
    format!("tenant_id = {{tenant:UUID}}{prefix} AND event_id IN {ids}")
}

/// Whether `table`'s sort key starts `(tenant_id, session_id, …)`, so the existence check
/// filters its rows by session.
#[cfg_attr(
    not(any(test, feature = "test-util")),
    expect(unreachable_pub, reason = "`test_util` re-exports it")
)]
pub const fn sorts_by_session(table: CoreTable) -> bool {
    match table {
        CoreTable::Session
        | CoreTable::SessionBilling
        | CoreTable::SessionHook
        | CoreTable::CodexLlmCallSpan
        | CoreTable::QuotaSample
        | CoreTable::ScryMetric
        | CoreTable::Host => false,
        CoreTable::SessionEnd
        | CoreTable::Turn
        | CoreTable::TurnEnd
        | CoreTable::LlmCall
        | CoreTable::LlmCallOtel
        | CoreTable::AntigravityGeneration
        | CoreTable::ClaudeCodeLlmCallEnd
        | CoreTable::ClaudeCodeLlmCallIteration
        | CoreTable::ClaudeCodeApiRequest
        | CoreTable::ContentClaudeCodeRequests
        | CoreTable::ClaudeCodeRequestPart
        | CoreTable::ContentClaudeCodeRequestParts
        | CoreTable::ClaudeCodeModelFallback
        | CoreTable::ClaudeCodeSpan
        | CoreTable::CodexTurnCost
        | CoreTable::CodexToolCallCell
        | CoreTable::CodexToolCallItem
        | CoreTable::SessionOrchestrator
        | CoreTable::SessionEvent
        | CoreTable::Message
        | CoreTable::ContentMessages
        | CoreTable::ContentExtraFields
        | CoreTable::CallCopy
        | CoreTable::UncountedRecord
        | CoreTable::ToolCall
        | CoreTable::ToolCallEnd
        | CoreTable::ToolCallDecision
        | CoreTable::ToolCallOtel
        | CoreTable::ToolCallShell
        | CoreTable::ContentToolIo
        | CoreTable::ContentToolResults
        | CoreTable::SessionMetric
        | CoreTable::Wait
        | CoreTable::WaitEnd
        | CoreTable::HookRun
        | CoreTable::ClaudeCodeHookEventRun
        | CoreTable::ClaudeCodeToolHook
        | CoreTable::CodexToolHook
        | CoreTable::Compaction
        | CoreTable::Error
        | CoreTable::ContentErrors
        | CoreTable::Artifact => true,
    }
}

/// One existence-check query's candidates: one tenant's `event_id`s, as hex, of the sessions
/// `sessions` names, as hex, or of no session when `None`.
#[derive(Debug)]
struct IdBatch {
    tenant: TenantId,
    sessions: Option<Vec<String>>,
    ids: Vec<String>,
}

/// `candidates`, a tenant, session and `event_id` each, in batches of at most [`IDS_PER_QUERY`]
/// ids, each of one tenant and either all of sessions or all of no session.
fn id_batches(mut candidates: Vec<(TenantId, Option<SessionId>, EventId)>) -> Vec<IdBatch> {
    // Sorted, so a batch holds as few sessions as it can.
    candidates.sort_unstable();
    candidates
        .chunk_by(|a, b| a.0 == b.0 && a.1.is_some() == b.1.is_some())
        .flat_map(|group| group.chunks(IDS_PER_QUERY))
        .filter_map(|batch| {
            let &(tenant, session, _) = batch.first()?;
            let mut sessions: Vec<String> = batch
                .iter()
                .filter_map(|&(_, session, _)| session.map(|session| session.to_string()))
                .collect();
            sessions.dedup();
            Some(IdBatch {
                tenant,
                sessions: session.map(|_| sessions),
                ids: batch.iter().map(|(_, _, id)| id.to_string()).collect(),
            })
        })
        .collect()
}

/// Whether a live pass writes `row`: not when it belongs to one of `replaying`, the sessions a
/// replay is rewriting.
fn is_kept(row: &CoreRow, replaying: &BTreeSet<(TenantId, SessionId)>) -> bool {
    is_written_live(row.header().tenant_id, row.session_id(), replaying)
}

/// Whether a live pass writes the rows and counts of `tenant_id`'s records in `session_id`: not
/// when it is one of `replaying`, the sessions a replay is rewriting, and always for records that
/// name none.
fn is_written_live(
    tenant_id: TenantId,
    session_id: Option<SessionId>,
    replaying: &BTreeSet<(TenantId, SessionId)>,
) -> bool {
    session_id.is_none_or(|session| !replaying.contains(&(tenant_id, session)))
}

/// An upper estimate of `value`'s `RowBinary` size, for a row struct serialized to JSON.
fn estimated_row_binary_bytes(value: &serde_json::Value) -> usize {
    use serde_json::Value;
    // The crate's RowBinary encoder is private. Count up to ten bytes per length prefix and
    // sixteen per scalar (including a nullable marker). Object keys count map keys sent on the
    // wire, and struct field names too, which only overestimates.
    match value {
        Value::String(text) => text.len() + 10,
        Value::Array(values) => 10 + values.iter().map(estimated_row_binary_bytes).sum::<usize>(),
        Value::Object(fields) => {
            10 + fields
                .iter()
                .map(|(key, value)| key.len() + 10 + estimated_row_binary_bytes(value))
                .sum::<usize>()
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => 16,
    }
}

/// A client for one database. Every statement names tables unqualified; the database comes
/// from [`DatabaseName`].
#[derive(Debug)]
pub struct ClickHouse {
    database: DatabaseName,
    /// The same server with no database set, for `ping` and `CREATE DATABASE`.
    server: Client,
    /// The store's own user on the database, which no row policy limits.
    pub(crate) client: Client,
    /// `client` without schema validation, for the core entity tables: the crate's type parser
    /// (clickhouse-types 0.1.4) rejects their named `raw_ref` tuple. The round-trip test of
    /// every core table checks the row structs instead.
    pub(crate) core: Client,
    /// The site's feature reader on the database. Its profile is read-only and sets the output
    /// format `fetch` decodes, so the client sends no settings of its own.
    feature: Client,
    /// The site's reader on the database, which MCP's `query_sql` runs as. Like `feature`, it
    /// sends no settings, which its read-only profile would refuse.
    pub(crate) reader: Client,
    /// The tenant the site's readers are pinned to, once read: their profile fixes it, so it can't
    /// change while a server runs ([`Self::check_reader_tenant`]).
    reader_tenant: OnceCell<String>,
    /// One permit for each feature or reader query that may run at once
    /// ([`READER_QUERIES_MAX`]).
    reader_queries: Arc<Semaphore>,
    /// One permit for each read of a session's page that may run at once
    /// ([`SESSION_READER_QUERIES_MAX`]).
    session_reader_queries: Arc<Semaphore>,
    /// The passwords and the Postgres address the migration runner sets the readers and the
    /// price dictionaries up with.
    pub(crate) access: Access,
}

/// What [`ClickHouse::new`] keeps of its config for the migration runner.
#[derive(Debug)]
pub(crate) struct Access {
    pub(crate) reader_password: Password,
    pub(crate) feature_password: Password,
    pub(crate) postgres_host: String,
    pub(crate) postgres_port: u16,
}

/// A table a cursor reads by block number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SourceTable {
    /// A raw table, which normalizers read.
    Raw(RawTable),
    /// A core table, which linkers read.
    Core(CoreTable),
}

impl SourceTable {
    /// The table name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Raw(table) => table.as_str(),
            Self::Core(table) => table.as_str(),
        }
    }
}

/// What a cursor plans against: a table's identity and its lowest and highest blocks. The uuid is
/// read first, so a block never belongs to a newer table than the uuid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TableHead {
    /// The table's `system.tables.uuid`, which changes when the table is recreated.
    pub uuid: Uuid,
    /// The lowest `min_block_number` of the table's active parts, at or below its lowest
    /// `_block_number`; `None` when it has no active part.
    pub block_min: Option<u64>,
    /// The highest `max_block_number` of the table's active parts, at or above its highest
    /// `_block_number`; `None` when it has no active part.
    pub block_max: Option<u64>,
}

/// A tenant's days the slow thresholds are recomputed from ([`ClickHouse::read_slow_threshold_days`]).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SlowThresholdDays {
    /// The UTC days that hold a stored call line or tool-call step.
    pub calls: BTreeSet<NaiveDate>,
    /// The days that hold a stored slow threshold.
    pub thresholds: BTreeSet<NaiveDate>,
}

/// Every table's [`TableHead`] in the database, from one call to [`ClickHouse::read_heads`].
#[derive(Debug, PartialEq, Eq)]
pub struct TableHeads(BTreeMap<String, TableHead>);

impl TableHeads {
    /// The head of `table`, `None` when the database has no such table.
    pub fn get(&self, table: SourceTable) -> Option<TableHead> {
        self.0.get(table.as_str()).copied()
    }
}

/// What a cache knows about the blocks it covered of one table, `T`.
///
/// [`uncovered`](Self::uncovered) gives the blocks a head shows above the covered ones, and
/// [`covers`](Self::covers) whether a range is covered. Each cache picks when to
/// [`cover`](Self::cover): after a successful read keeps what it knows true, before the read
/// drops a failed window.
#[derive(Debug)]
pub struct CoveredBlocks<T> {
    uuid: Uuid,
    last_covered: u64,
    known: T,
}

impl<T: Default> CoveredBlocks<T> {
    /// No block of the table `uuid` names covered yet.
    pub fn new(uuid: Uuid) -> Self {
        Self {
            uuid,
            last_covered: 0,
            known: T::default(),
        }
    }

    /// Every block `head` shows covered, with nothing known: for a reader that starts at the
    /// head and reads only what follows.
    pub(crate) fn at(head: TableHead) -> Self {
        Self {
            last_covered: head.block_max.unwrap_or(0),
            ..Self::new(head.uuid)
        }
    }

    /// The blocks `head` shows above the covered ones, after starting over (block 0,
    /// `T::default()`) when `head` names a recreated table; `None` when there are none.
    pub fn uncovered(&mut self, head: TableHead) -> Option<BlockRange> {
        if self.uuid != head.uuid {
            *self = Self::new(head.uuid);
        }
        BlockRange::new(self.last_covered + 1, head.block_max?).ok()
    }

    /// Marks every block up to `blocks.hi()` covered, after `merge` adds what the cache learned
    /// of them to what it knows, so the two move together.
    pub fn cover(&mut self, blocks: BlockRange, merge: impl FnOnce(&mut T)) {
        merge(&mut self.known);
        self.last_covered = self.last_covered.max(blocks.hi());
    }

    /// Whether every block of `blocks` in the table `uuid` names is covered.
    pub fn covers(&self, uuid: Uuid, blocks: BlockRange) -> bool {
        self.uuid == uuid && self.last_covered >= blocks.hi()
    }

    /// What the cache knows of the covered blocks.
    pub const fn known(&self) -> &T {
        &self.known
    }
}

/// A raw read that streamed at most its budget: its records, or what a secret purge's find kept
/// of them ([`crate::server::purge`]).
#[derive(Debug)]
pub struct RawRead<R = RawRecord> {
    /// The records read, in block order, or what the find kept of them, in the order ClickHouse
    /// streamed them.
    pub records: Vec<R>,
    /// About how many bytes the records it streamed take once read, kept or not.
    pub streamed_bytes: usize,
}

/// A raw log record's position: its block (`_block_number`) and its offset in the block
/// (`_block_offset`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RawPosition {
    /// The block.
    pub block: u64,
    /// The offset in the block.
    pub offset: u64,
}

impl From<RawRef> for RawPosition {
    fn from(raw_ref: RawRef) -> Self {
        Self {
            block: raw_ref.block,
            offset: raw_ref.offset,
        }
    }
}

/// The paths a link rule's raw lines are under and the read times of the records that bound its
/// window ([`ClickHouse::read_raw_file_window`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileWindow {
    /// The file's paths (`scry.file`), sorted and distinct: one, or each path the file had while
    /// the range was written, since a file renamed keeps its offsets (the agent tracks a file by
    /// device and inode).
    pub paths: Box<[HostPath]>,
    /// The least and greatest read time of the records at the read's `times_at`.
    pub read_times: RangeInclusive<DateTime<Utc>>,
}

/// One file's lines in a range of their byte offsets (`scry.offset`) on one stream, under any of
/// its paths, as a link rule reads them ([`ClickHouse::read_raw_file_range`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRange<'a> {
    /// The stream the file's lines are on.
    pub stream: &'a StreamName,
    /// The file's paths (`scry.file`) ([`FileWindow::paths`]).
    pub paths: &'a [HostPath],
    /// The offsets of the range's first and last lines.
    pub offsets: RangeInclusive<u64>,
}

/// Which times of its table's records (`Timestamp`, a metric point's `TimeUnix`) a raw read takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadTimes {
    /// Any: the read is bounded by its blocks alone.
    Any,
    /// Those within the range.
    Within(RangeInclusive<DateTime<Utc>>),
}

/// [`ReadTimes`] as a raw read's SQL. The time is a column of the raw tables' key and block
/// numbers aren't, so a merged part is read only around the times.
struct TimeWindow {
    /// The condition with its leading `AND`, empty for any time.
    sql: String,
    /// The first and last time in nanoseconds: ClickHouse rejects RFC 3339 text for a
    /// `DateTime64` parameter.
    bounds_ns: Option<(i64, i64)>,
}

impl TimeWindow {
    fn new(table: RawTable, read_times: &ReadTimes) -> Result<Self, InstantOutOfRangeError> {
        let ReadTimes::Within(times) = read_times else {
            return Ok(Self {
                sql: String::new(),
                bounds_ns: None,
            });
        };
        let time = raw::time_column(table);
        Ok(Self {
            sql: format!(
                "AND {time} BETWEEN fromUnixTimestamp64Nano({{from:Int64}}) \
                    AND fromUnixTimestamp64Nano({{to:Int64}})"
            ),
            bounds_ns: Some((
                instant_ns("from", *times.start())?,
                instant_ns("to", *times.end())?,
            )),
        })
    }

    /// `query` with the condition's parameters bound.
    fn bind(&self, query: Query) -> Query {
        match self.bounds_ns {
            None => query,
            Some((from, to)) => query.param("from", from).param("to", to),
        }
    }
}

/// `lo..=hi` in `_block_number`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockRange {
    lo: u64,
    hi: u64,
}

/// A block range whose end is before its start.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("empty block range {lo}..={hi}")]
pub struct EmptyBlockRangeError {
    lo: u64,
    hi: u64,
}

impl BlockRange {
    /// The blocks from `lo` to `hi`, both included.
    pub const fn new(lo: u64, hi: u64) -> Result<Self, EmptyBlockRangeError> {
        if lo <= hi {
            Ok(Self { lo, hi })
        } else {
            Err(EmptyBlockRangeError { lo, hi })
        }
    }

    /// The first block.
    pub const fn lo(self) -> u64 {
        self.lo
    }

    /// The last block.
    pub const fn hi(self) -> u64 {
        self.hi
    }
}

/// A ClickHouse request that failed.
#[derive(Debug, Error)]
#[error("ClickHouse request on database {database} failed")]
pub struct ClickHouseError {
    database: DatabaseName,
    #[source]
    source: Box<dyn Error + Send + Sync>,
}

/// A [`ClickHouse::fetch`] that failed, named for the step that failed.
#[derive(Debug, Error)]
pub enum ClickHouseQueryError {
    /// A parameter's value can't be bound as its placeholder's type.
    #[error("cannot bind a parameter of a query on database {database}")]
    Bind {
        /// The database.
        database: DatabaseName,
        /// Which parameter, and why.
        #[source]
        source: Box<dyn Error + Send + Sync>,
    },
    /// ClickHouse refused or failed the query, or the connection broke.
    #[error("cannot run query {query_id} on database {database}")]
    Run {
        /// The database.
        database: DatabaseName,
        /// The query's id in ClickHouse's `system.query_log`.
        query_id: Uuid,
        /// ClickHouse's or the network's error.
        #[source]
        source: clickhouse::error::Error,
    },
    /// The query waited 60 s for a reader turn without getting one, and never ran.
    #[error("cannot get a reader turn for a query on database {database}")]
    WaitForTurn {
        /// The database.
        database: DatabaseName,
        /// The wait that ran out.
        #[source]
        source: NoReaderTurnError,
    },
    /// A row doesn't match the query's row type: an unknown, a missing or a mistyped field.
    #[error("cannot decode row {row} of a query on database {database}")]
    Decode {
        /// The database.
        database: DatabaseName,
        /// The row's index, from 0.
        row: usize,
        /// serde's error, which names the field.
        #[source]
        source: serde_json::Error,
    },
}

/// A [`ClickHouse::insert_new_core`] that failed, named for the step that failed. Chunks
/// inserted before the failure stay; a rerun of the plan skips their rows.
#[derive(Debug, Error)]
pub enum InsertCoreError {
    /// A row can't be serialized to estimate its size, so no row of the table was written.
    #[error("cannot estimate the size of a row")]
    Estimate(#[source] serde_json::Error),
    /// Checking which rows of a chunk are already stored failed.
    #[error("cannot check which rows are already stored")]
    Check(#[source] ClickHouseError),
    /// Inserting a chunk's new rows failed.
    #[error("cannot insert a chunk of new rows")]
    Insert(#[source] ClickHouseError),
}

/// The sessions of one tenant that one statement stores for one consumer version, under one
/// generation; each session's rows and header row are that session's link batch.
///
/// Outside scry-store, built only by
/// [`Postgres::draw_consumer_batch`](crate::Postgres::draw_consumer_batch), so each batch carries a
/// generation no other batch shares, drawn after its sessions' entries were read.
#[derive(Debug)]
pub struct ConsumerBatch {
    pub(crate) tenant_id: TenantId,
    pub(crate) consumer: LinkerId,
    pub(crate) linker_version: u32,
    pub(crate) generation: u64,
    pub(crate) sessions: Box<[SessionId]>,
}

impl ConsumerBatch {
    /// The tenant whose sessions it stores.
    pub const fn tenant_id(&self) -> TenantId {
        self.tenant_id
    }

    /// What every session's rows and header carry.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// The sessions it stores, each once.
    pub fn sessions(&self) -> &[SessionId] {
        &self.sessions
    }
}

/// The UTC days of one tenant that one statement stores for the slow thresholds consumer at one
/// version, under one generation; each day's rows and header row are that day's batch.
///
/// Built only by [`Postgres::draw_days_settle_pass`](crate::Postgres::draw_days_settle_pass), so
/// each batch carries a generation no other batch shares, drawn after its days' entries were read.
#[derive(Debug)]
pub(crate) struct DaysBatch {
    pub(crate) tenant_id: TenantId,
    pub(crate) consumer: LinkerId,
    pub(crate) linker_version: u32,
    pub(crate) generation: u64,
    pub(crate) days: Box<[NaiveDate]>,
}

/// How a consumer stores a [`ConsumerBatch`] ([`ClickHouse::store_sessions`]).
#[derive(Clone, Copy, Debug)]
pub struct SessionRule<'a> {
    /// The consumer's `INSERT … SELECT` over the sessions scry-query's `SESSIONS_PARAM_SQL`
    /// binds, which also binds the `tenant_id`, `linker_version` and `generation` parameters.
    pub sql: &'a str,
    /// A query over the same parameters with no row when `sql` would store none, which skips it;
    /// `None` when `sql` always runs.
    pub source: Option<&'a str>,
    /// The table that keeps each batch's rows apart by generation, whose rows of the sessions'
    /// older batches the store deletes; `None` when a merge keeps only each session's newest row.
    pub superseded: Option<PurgedTable>,
}

/// A [`ClickHouse::store_sessions`] that failed, named for the step that failed.
#[derive(Debug, Error)]
pub enum StoreSessionsError {
    /// A mutation on the table prevented safe deletion of the superseded batches.
    #[error("cannot wait for the mutations that remove rows")]
    WaitForRowRemovals(#[source] ClickHouseError),
    /// Inserting the sessions' rows failed; no header landed.
    #[error("cannot insert the sessions' rows")]
    Rows(#[source] ClickHouseError),
    /// Inserting the sessions' headers failed after their rows landed, which no reader counts,
    /// since no header names their generation.
    #[error("cannot insert the sessions' batch headers")]
    Headers(#[source] ClickHouseError),
    /// Reading the UTC days the sessions' rows cover, older batches' included, failed after the
    /// headers landed.
    #[error("cannot read the days the sessions' rows cover")]
    ReadDays(#[source] ClickHouseError),
    /// Queuing the days the sessions' rows cover failed after the headers landed; the older
    /// batches stay, so the sessions' next batch reads their days again.
    #[error("cannot queue the days the sessions' rows cover")]
    QueueDays(#[source] PostgresError),
    /// Deleting the sessions' older batches failed after the headers landed.
    #[error("cannot delete the sessions' superseded batches")]
    DeleteSuperseded(#[source] ClickHouseError),
}

/// A [`ClickHouse::settle_days`] that failed, named for the step that failed.
#[derive(Debug, Error)]
pub enum SettleDaysError {
    /// Inserting the days' thresholds failed; no header landed.
    #[error("cannot insert the days' thresholds")]
    Rows(#[source] ClickHouseError),
    /// Inserting the days' headers failed after their rows landed, which no reader counts.
    #[error("cannot insert the days' batch headers")]
    Headers(#[source] ClickHouseError),
    /// Deleting the days' older batches failed after the headers landed.
    #[error("cannot delete the days' superseded batches")]
    DeleteSuperseded(#[source] ClickHouseError),
}

/// What [`ClickHouse::insert_new_core`] inserted, and which record first wrote each given row.
#[derive(Debug, Default)]
pub struct Written {
    /// The rows it inserted.
    pub row_count: usize,
    /// The `raw_ref` of each given row's first writer, the record it was first written from,
    /// now or by an earlier pass, including a row left out because its session is replaying.
    /// A record that first wrote none of its rows wrote nothing new.
    pub first_writers: BTreeSet<RawRef>,
}

/// What an existence check found stored of the rows it looked up.
#[derive(Default)]
struct Stored {
    /// The (`tenant_id`, `event_id`) of each row stored.
    keys: BTreeSet<(TenantId, EventId)>,
    /// The `raw_ref` of each stored row: the record that first wrote it.
    writers: BTreeSet<RawRef>,
}

/// Keys for one table's existence check, with the sort key bounds of scry's metric points.
struct Candidates<'r> {
    keys: Vec<(TenantId, Option<SessionId>, EventId)>,
    window: Option<MetricWindow<'r>>,
}

/// Names and inclusive nanosecond bounds for one batch of scry metric points.
struct MetricWindow<'r> {
    metrics: BTreeSet<&'r str>,
    first_ns: i64,
    last_ns: i64,
}

impl<'r> Candidates<'r> {
    fn from_rows(rows: impl Iterator<Item = &'r CoreRow>) -> Result<Self, InstantOutOfRangeError> {
        let mut keys = Vec::with_capacity(rows.size_hint().0);
        let mut window = None;
        for row in rows {
            let header = row.header();
            if let CoreRow::ScryMetric(point) = row {
                let ns = instant_ns("ts", header.ts)?;
                let bounds = window.get_or_insert_with(|| MetricWindow {
                    metrics: BTreeSet::new(),
                    first_ns: ns,
                    last_ns: ns,
                });
                bounds.metrics.insert(point.metric.as_str());
                bounds.first_ns = bounds.first_ns.min(ns);
                bounds.last_ns = bounds.last_ns.max(ns);
            }
            // Only a table that sorts by session prunes by it; others check by id alone.
            let session = row.session_id().filter(|_| sorts_by_session(row.table()));
            keys.push((header.tenant_id, session, header.event_id));
        }
        Ok(Self { keys, window })
    }
}

/// A row's key among a tenant's stored rows of its table.
fn stored_key(row: &CoreRow) -> (TenantId, EventId) {
    let header = row.header();
    (header.tenant_id, header.event_id)
}

/// A raw table `read_raw` has no record type for yet: the summary table's arrives with the first
/// harness that sends one.
#[derive(Debug, Error)]
#[error("cannot read raw table {table}: it has no record type")]
struct UnreadRawTableError {
    table: RawTable,
}

/// What a metric query answered: its rows, cut at a limit, and what ClickHouse read for them.
#[derive(Clone, Debug, PartialEq)]
pub struct MetricAnswer {
    /// The rows within the limit.
    pub rows: Vec<MetricRow>,
    /// Whether more rows followed, which weren't read.
    pub is_truncated: bool,
    /// What ClickHouse reported reading; `None` when its answer carried no summary.
    pub read: Option<ReadStats>,
}

/// A page of a metric's answer and what ClickHouse read for it.
#[derive(Clone, Debug, PartialEq)]
pub struct PageRead {
    /// The page's rows and the page after it.
    pub page: MetricPage,
    /// What ClickHouse reported reading; `None` when its answer carried no summary.
    pub read: Option<ReadStats>,
}

/// What ClickHouse reported reading for a metric query whose answer `cursor` read.
fn read_stats(cursor: &BytesCursor) -> Option<ReadStats> {
    // ClickHouse sends its summary with the first block, and a metric aggregates before its
    // first block, so the summary holds the whole read.
    let summary = cursor.summary()?;
    Some(ReadStats {
        rows_read: summary.read_rows()?,
        bytes_read: summary.read_bytes()?,
        elapsed: Duration::from_nanos(summary.elapsed_ns()?),
    })
}

/// Why [`ClickHouse::fetch_metric_answer`] gave no answer.
#[derive(Debug, Error)]
pub enum FetchMetricAnswerError {
    /// The query ran past this timeout; ClickHouse was told to stop it.
    #[error("a metric query ran past {0:?}")]
    TimedOut(Duration),
    /// The query waited out its reader turn or failed, or a row didn't decode.
    #[error("cannot read a metric")]
    Read(#[source] ClickHouseQueryError),
}

/// Why [`ClickHouse::check_reader_tenant`] refused a tenant.
#[derive(Debug, Error)]
pub enum CheckReaderTenantError {
    /// Reading which tenant the site's readers are pinned to failed.
    #[error("cannot check the reader's tenant on database {database}")]
    Read {
        /// The database.
        database: DatabaseName,
        /// The driver's error.
        #[source]
        source: clickhouse::error::Error,
    },
    /// The site's readers read another tenant than the caller's, so their rows aren't the
    /// caller's.
    #[error("the reader of database {database} doesn't read tenant {tenant}")]
    OtherTenant {
        /// The database.
        database: DatabaseName,
        /// The caller's tenant.
        tenant: TenantId,
    },
}

/// How long stopping a query that a read left running may take.
pub(crate) const KILL_TIMEOUT: Duration = Duration::from_secs(5);

/// An instant parameter that `Int64` nanoseconds since the epoch can't hold.
#[derive(Debug, Error)]
#[error("parameter {name} is outside what Int64 nanoseconds since the epoch hold")]
pub(crate) struct InstantOutOfRangeError {
    name: Box<str>,
}

/// `_block_number` in `{lo}..={hi}`, with the part-name filter that lets ClickHouse skip parts
/// outside the range. The name is parsed inside the query, against the query's own snapshot of
/// parts, so a merge can't race it.
pub(crate) const BLOCK_RANGE: &str = r"_block_number BETWEEN {lo:UInt64} AND {hi:UInt64}
    AND toUInt64(extract(_part, '^[^_]+_\\d+_(\\d+)_')) >= {lo:UInt64}
    AND toUInt64(extract(_part, '^[^_]+_(\\d+)_')) <= {hi:UInt64}";

/// How often a migration or a purge polls `system.mutations` for a pending mutation.
const MUTATION_POLL: Duration = Duration::from_millis(200);

/// A mutation `system.mutations` reports failing, by its `latest_fail_reason`.
#[derive(Debug, Error)]
#[error("mutation {mutation_id} on table {table} failed: {reason}")]
pub(crate) struct MutationFailedError {
    pub(crate) table: String,
    pub(crate) mutation_id: String,
    pub(crate) reason: Box<str>,
}

/// How many polls a wait for mutations makes between logs of those still pending: about a
/// minute's, counted in polls because the store reads no clock.
const MUTATION_POLLS_PER_LOG: u128 = Duration::from_mins(1).as_millis() / MUTATION_POLL.as_millis();

/// A mutation `system.mutations` reports pending.
#[derive(Row, Deserialize)]
struct PendingMutation {
    table: String,
    mutation_id: String,
    command: String,
    parts_to_do: i64,
    latest_fail_reason: String,
}

/// Hex ids, as `{ids:Array(String)}` binds them, back to `FixedString(16)`, for `IN`. As a
/// subquery, unlike an `arrayMap` array, the set reaches the primary key and skip indexes
/// (ClickHouse 26.3, `EXPLAIN indexes = 1`).
pub(crate) const IDS: &str = "(SELECT toFixedString(unhex(arrayJoin({ids:Array(String)})), 16))";

/// Hex session ids, as `{sessions:Array(String)}` binds them, as a set for `IN`, as [`IDS`].
pub(crate) const SESSIONS: &str =
    "(SELECT toFixedString(unhex(arrayJoin({sessions:Array(String)})), 16))";

/// scry-query's slow thresholds rule, over the days [`ClickHouse::settle_days`] binds.
static SLOW_THRESHOLDS_SQL: LazyLock<String> =
    LazyLock::new(scry_query::slow_thresholds_insert_sql);

/// The session rows, as `tenant_id` and `event_id`: each harness's own, and the Codex billing
/// facet that stands in for one.
const SESSION_ROWS_SQL: &str = "SELECT tenant_id, event_id FROM core_session \
    UNION DISTINCT SELECT tenant_id, event_id FROM core_session_billing WHERE stream = 'codex.otel'";

/// A subquery of the `session_id` of each of `{tenant:UUID}`'s rows of either call table whose
/// `event_id` is in `ids`, a set for `IN`. Each read goes by `event_id`: `core_llm_call_otel`'s
/// key, `core_llm_call`'s bloom index.
pub(crate) fn call_sessions_sql(ids: &str) -> String {
    format!(
        "(SELECT session_id FROM core_llm_call \
            WHERE tenant_id = {{tenant:UUID}} AND event_id IN {ids} \
          UNION ALL \
          SELECT session_id FROM core_llm_call_otel \
            WHERE tenant_id = {{tenant:UUID}} AND event_id IN {ids})"
    )
}

/// The most positions one `Array(Tuple(UInt64, UInt64))` parameter carries: a position costs
/// at most about 20 bytes in its form field, so this stays near 80 KB of the field's 128 KiB
/// ([`IDS_PER_QUERY`]).
const POSITIONS_PER_QUERY: usize = 4000;

/// The most ids one `Array(String)` parameter carries.
///
/// The crate sends each parameter as a form field, which the server caps at
/// `http_max_field_value_size` (128 KiB by default); an id costs about 35 bytes there, so this
/// stays near 70 KB.
pub const IDS_PER_QUERY: usize = 2000;

impl ClickHouseConfig {
    /// A client for the server, with no database chosen.
    pub(crate) fn client(&self) -> Client {
        Client::default()
            .with_url(&self.url)
            .with_user(&self.user)
            .with_password(self.password.expose())
    }
}

impl ClickHouse {
    /// A client for `database`.
    ///
    /// Whatever the user's profile says, its session keeps
    /// `deduplicate_blocks_in_dependent_materialized_views = 1`, so a retried insert counts once in
    /// a materialized view's table, and `use_query_cache = 0`, so a settle pass reads every row
    /// inserted before it read its generation. It lifts the partition limit, so an insert lands
    /// however many months its rows span. Nothing is sent until the first request.
    pub fn new(config: &ClickHouseConfig, database: DatabaseName) -> Self {
        let server = config
            .client()
            .with_setting("deduplicate_blocks_in_dependent_materialized_views", "1")
            .with_setting("use_query_cache", "0")
            // Core tables are partitioned by the month of `ts`; ClickHouse's default limit of 100
            // partitions would refuse a wider range or a replayed session on every retry.
            .with_setting("max_partitions_per_insert_block", "0");
        let client = server.clone().with_database(database.as_str());
        let core = client.clone().with_validation(false);
        let reader_client = |user: String, password: &Password| {
            Client::default()
                .with_url(&config.url)
                .with_user(user)
                .with_password(password.expose())
                .with_database(database.as_str())
        };
        let feature = reader_client(database.feature_user(), &config.feature_password);
        let reader = reader_client(database.reader_user(), &config.reader_password);
        let access = Access {
            reader_password: config.reader_password.clone(),
            feature_password: config.feature_password.clone(),
            postgres_host: config.postgres_host.clone(),
            postgres_port: config.postgres_port,
        };
        Self {
            database,
            server,
            client,
            core,
            feature,
            reader,
            reader_tenant: OnceCell::new(),
            reader_queries: Arc::new(Semaphore::new(READER_QUERIES_MAX)),
            session_reader_queries: Arc::new(Semaphore::new(SESSION_READER_QUERIES_MAX)),
            access,
        }
    }

    /// The database this client uses.
    pub const fn database(&self) -> &DatabaseName {
        &self.database
    }

    /// Answers when the server does, whether or not the database exists yet.
    pub async fn ping(&self) -> Result<(), ClickHouseError> {
        self.server
            .query("SELECT 1")
            .execute()
            .await
            .map_err(|e| self.error(e))
    }

    /// The IANA names of every time zone the server knows (`system.time_zones`): the zones the
    /// install's list of metric time zones may name.
    pub async fn read_time_zones(&self) -> Result<Vec<String>, ClickHouseError> {
        self.server
            .query("SELECT time_zone FROM system.time_zones")
            .fetch_all()
            .await
            .map_err(|e| self.error(e))
    }

    /// Every table's head, read from metadata, so no column is scanned. A head is never below
    /// the table's highest readable block.
    pub async fn read_heads(&self) -> Result<TableHeads, ClickHouseError> {
        // On one non-replicated `MergeTree` a row's `_block_number` is its insert's block, and a
        // merge keeps the range of its parts, so the active parts' highest `max_block_number` is
        // the table's highest `_block_number`. A part whose rows were all deleted keeps it above
        // every row, which only plans a range with no rows.
        //
        // The uuids are read before the parts, and `system.parts` joins tables only by name, so
        // a table recreated in between pairs its old uuid with the new table's lower head, which
        // the next read's uuid change resets, never its new uuid with the old table's head.
        let tables: Vec<(String, String)> = self
            .retry_transient(|| {
                self.client
                    .query(
                        "SELECT name, toString(uuid) FROM system.tables \
                         WHERE database = currentDatabase()",
                    )
                    .fetch_all()
            })
            .await?;
        let block_spans: BTreeMap<String, (u64, u64)> = self
            .retry_transient(|| {
                self.client
                    .query(
                        "SELECT table, toUInt64(min(min_block_number)), \
                            toUInt64(max(max_block_number)) FROM system.parts \
                         WHERE database = currentDatabase() AND active GROUP BY table",
                    )
                    .fetch_all::<(String, u64, u64)>()
            })
            .await?
            .into_iter()
            .map(|(table, lo, hi)| (table, (lo, hi)))
            .collect();
        tables
            .into_iter()
            .map(|(name, uuid)| {
                let uuid = Uuid::parse_str(&uuid).map_err(|e| self.error(e))?;
                let span = block_spans.get(&name).copied();
                let head = TableHead {
                    uuid,
                    block_min: span.map(|(lo, _)| lo),
                    block_max: span.map(|(_, hi)| hi),
                };
                Ok((name, head))
            })
            .collect::<Result<_, _>>()
            .map(TableHeads)
    }

    /// The records of `streams` in `blocks` of `table` that `keep` accepts, ordered by
    /// (`_block_number`, `_block_offset`), read from only the parts that overlap `blocks`; `None`
    /// once the records it streams, kept or not, take more than `budget_bytes` once read, so the
    /// budget bounds both the read's time and the records it holds. ClickHouse streams every record
    /// of the blocks in one query, and only the kept ones are held. A single block is read whole,
    /// whatever the budget. A row whose stream isn't a valid name is skipped, and so is a span
    /// whose trace or span id is malformed, because a span record needs both; the raw row stays
    /// for a replay. The envelope's `scry.host` and harness version (`scry.harness_version`,
    /// else `service.version`) are parsed here, once per record; a malformed value reads as
    /// `None`. A sum or histogram whose temporality is neither delta nor cumulative is skipped
    /// the same way. Every table but the summary table, which is an error, has a record type.
    pub async fn read_raw(
        &self,
        table: RawTable,
        blocks: BlockRange,
        streams: &[StreamName],
        keep: &(dyn Fn(&RawRecord) -> bool + Sync),
        budget_bytes: usize,
    ) -> Result<Option<RawRead>, ClickHouseError> {
        let streams: Vec<&str> = streams.iter().map(StreamName::as_str).collect();
        self.read_records(
            table,
            blocks,
            "stream IN {streams:Array(String)}",
            &|query| query.param("streams", &streams),
            keep,
            budget_bytes,
        )
        .await
    }

    /// The records of `streams` in the listed `blocks` of `table` that `keep` accepts, as
    /// [`Self::read_raw`] reads, orders and bounds them, as a session's replay or purge reads its
    /// blocks. `read_times` may bound their times too, to those [`Self::read_block_times`] gives
    /// for the blocks. An empty list reads nothing.
    pub async fn read_raw_blocks(
        &self,
        table: RawTable,
        blocks: &[u64],
        streams: &[StreamName],
        read_times: &ReadTimes,
        keep: &(dyn Fn(&RawRecord) -> bool + Sync),
        budget_bytes: usize,
    ) -> Result<Option<RawRead>, ClickHouseError> {
        let (Some(&lo), Some(&hi)) = (blocks.iter().min(), blocks.iter().max()) else {
            return Ok(Some(RawRead {
                records: Vec::new(),
                streamed_bytes: 0,
            }));
        };
        let range =
            BlockRange::new(lo, hi).expect("the least listed block is at most the greatest");
        let streams: Vec<&str> = streams.iter().map(StreamName::as_str).collect();
        let window = TimeWindow::new(table, read_times).map_err(|e| self.error(e))?;
        // The span's `_part` filter skips the parts outside the listed blocks, and ClickHouse
        // reads a row's other columns only where its block is listed.
        let filter = format!(
            "_block_number IN {{blocks:Array(UInt64)}} AND stream IN {{streams:Array(String)}} {}",
            window.sql
        );
        self.read_records(
            table,
            range,
            &filter,
            &|query| window.bind(query.param("blocks", blocks).param("streams", &streams)),
            keep,
            budget_bytes,
        )
        .await
    }

    /// The least and greatest time of the records of `streams` in each of the listed `blocks` of
    /// `table`. A block with no such record is absent.
    pub async fn read_block_times(
        &self,
        table: RawTable,
        blocks: &[u64],
        streams: &[StreamName],
    ) -> Result<BTreeMap<u64, RangeInclusive<DateTime<Utc>>>, ClickHouseError> {
        let time = raw::time_column(table);
        let sql = format!(
            "SELECT toUInt64(_block_number), toUnixTimestamp64Nano(min({time})), \
                toUnixTimestamp64Nano(max({time})) \
             FROM {table} \
             WHERE {BLOCK_RANGE} AND _block_number IN {{blocks:Array(UInt64)}} \
                AND stream IN {{streams:Array(String)}} \
             GROUP BY _block_number"
        );
        let streams: Vec<&str> = streams.iter().map(StreamName::as_str).collect();
        let mut times = BTreeMap::new();
        for chunk in blocks.chunks(POSITIONS_PER_QUERY) {
            let read = self
                .retry_transient(|| {
                    self.client
                        .query(&sql)
                        .param("lo", chunk.iter().min())
                        .param("hi", chunk.iter().max())
                        .param("blocks", chunk)
                        .param("streams", &streams)
                        .fetch_all::<(u64, i64, i64)>()
                })
                .await?;
            times.extend(read.into_iter().map(|(block, from, to)| {
                let times =
                    DateTime::from_timestamp_nanos(from)..=DateTime::from_timestamp_nanos(to);
                (block, times)
            }));
        }
        Ok(times)
    }

    /// The paths of `tenant`'s `stream` records at `paths_at` within `blocks`, and the least and
    /// greatest read time (`Timestamp`) of its records at `times_at`. `None` when no record is at
    /// any of `paths_at`, or none at any of `times_at`. A link rule's raw read takes its paths and
    /// window from them ([`Self::read_raw_file_range`]). A record with no file (`scry.file`) is an
    /// invalid stored value.
    pub async fn read_raw_file_window(
        &self,
        tenant: TenantId,
        stream: &StreamName,
        paths_at: &[RawPosition],
        times_at: &[RawPosition],
        blocks: BlockRange,
    ) -> Result<Option<FileWindow>, ClickHouseError> {
        // It reads only the position columns of the key's rows before it finds them, and the
        // path and read time of the rows it finds. Every chunk of positions reads the rows at
        // `times_at`, so each finds the same read times.
        let sql = format!(
            "SELECT groupUniqArrayIf(LogAttributes[{{file_key:String}}], \
                    (_block_number, _block_offset) IN {{paths_at:Array(Tuple(UInt64, UInt64))}}), \
                toUnixTimestamp64Nano(minIf(Timestamp, \
                    (_block_number, _block_offset) IN {{times_at:Array(Tuple(UInt64, UInt64))}})), \
                toUnixTimestamp64Nano(maxIf(Timestamp, \
                    (_block_number, _block_offset) IN {{times_at:Array(Tuple(UInt64, UInt64))}})) \
             FROM raw_otel_logs \
             WHERE tenant_id = {{tenant:UUID}} AND stream = {{stream:String}} AND {BLOCK_RANGE} \
                AND ((_block_number, _block_offset) IN {{paths_at:Array(Tuple(UInt64, UInt64))}} \
                  OR (_block_number, _block_offset) IN {{times_at:Array(Tuple(UInt64, UInt64))}}) \
             HAVING countIf((_block_number, _block_offset) \
                    IN {{paths_at:Array(Tuple(UInt64, UInt64))}}) > 0 \
                AND countIf((_block_number, _block_offset) \
                    IN {{times_at:Array(Tuple(UInt64, UInt64))}}) > 0"
        );
        let tuple = |at: &RawPosition| (at.block, at.offset);
        let times_at: Vec<(u64, u64)> = times_at.iter().map(tuple).collect();
        let mut window: Option<(BTreeSet<String>, i64, i64)> = None;
        for chunk in paths_at.chunks(POSITIONS_PER_QUERY) {
            let paths_at: Vec<(u64, u64)> = chunk.iter().map(tuple).collect();
            let read = self
                .retry_transient(|| {
                    // The read finds rows by position, so more threads would only add memory:
                    // its measured figures are on one thread.
                    self.client
                        .query(&sql)
                        .with_setting("max_threads", "1")
                        .param("file_key", envelope::FILE)
                        .param("tenant", tenant.to_string())
                        .param("stream", stream.as_str())
                        .param("lo", blocks.lo())
                        .param("hi", blocks.hi())
                        .param("paths_at", &paths_at)
                        .param("times_at", &times_at)
                        .fetch_optional::<(Vec<String>, i64, i64)>()
                })
                .await?;
            let Some((paths, from, to)) = read else {
                continue;
            };
            window = Some(match window {
                None => (paths.into_iter().collect(), from, to),
                Some((mut known, known_from, known_to)) => {
                    known.extend(paths);
                    (known, known_from.min(from), known_to.max(to))
                }
            });
        }
        let Some((paths, from, to)) = window else {
            return Ok(None);
        };
        let paths = paths
            .iter()
            .map(|path| path.parse())
            .collect::<Result<_, _>>()
            .map_err(|e| self.invalid("raw_otel_logs", "LogAttributes", e))?;
        Ok(Some(FileWindow {
            paths,
            read_times: DateTime::from_timestamp_nanos(from)..=DateTime::from_timestamp_nanos(to),
        }))
    }

    /// The log records of `tenant` in `range`, under any of its paths, as [`Self::read_raw`]
    /// reads, orders and bounds them: a link rule's raw lines. `blocks` holds every record wanted, and `read_times` may
    /// bound their read time too. Nothing within the bounds is left out but a replaced record
    /// ([`RawRecord::is_replaced`]), so a file's records captured twice are each returned.
    pub async fn read_raw_file_range(
        &self,
        tenant: TenantId,
        range: &FileRange<'_>,
        read_times: &ReadTimes,
        blocks: BlockRange,
        budget_bytes: usize,
    ) -> Result<Option<RawRead>, ClickHouseError> {
        let window = TimeWindow::new(RawTable::Logs, read_times).map_err(|e| self.error(e))?;
        let paths: Vec<&str> = range.paths.iter().map(HostPath::as_str).collect();
        let filter = format!(
            "tenant_id = {{tenant:UUID}} AND stream = {{stream:String}} {} \
             AND LogAttributes[{{file_key:String}}] IN {{paths:Array(String)}} \
             AND toUInt64OrNull(LogAttributes[{{offset_key:String}}]) \
                BETWEEN {{first:UInt64}} AND {{last:UInt64}}",
            window.sql
        );
        self.read_records(
            RawTable::Logs,
            blocks,
            &filter,
            &|query| {
                window.bind(
                    query
                        .param("tenant", tenant.to_string())
                        .param("stream", range.stream.as_str())
                        .param("file_key", envelope::FILE)
                        .param("paths", &paths)
                        .param("offset_key", envelope::OFFSET)
                        .param("first", *range.offsets.start())
                        .param("last", *range.offsets.end()),
                )
            },
            &|record| !record.is_replaced(),
            budget_bytes,
        )
        .await
    }

    /// The records of `table` in `blocks` that `filter`, its parameters bound by `bind`, selects
    /// and `keep` accepts, as [`Self::read_raw`] reads them.
    async fn read_records(
        &self,
        table: RawTable,
        blocks: BlockRange,
        filter: &str,
        bind: &(dyn Fn(Query) -> Query + Sync),
        keep: &(dyn Fn(&RawRecord) -> bool + Sync),
        budget_bytes: usize,
    ) -> Result<Option<RawRead>, ClickHouseError> {
        let budget_bytes = if blocks.lo() == blocks.hi() {
            usize::MAX
        } else {
            budget_bytes
        };
        let filter = format!("{BLOCK_RANGE} AND {filter}");
        let bind = |query: Query| {
            bind(query)
                .param("lo", blocks.lo())
                .param("hi", blocks.hi())
        };
        match table {
            RawTable::Logs => {
                self.stream_records::<raw::Log>(&filter, &bind, keep, budget_bytes)
                    .await
            }
            RawTable::Traces => {
                self.stream_records::<raw::Span>(&filter, &bind, keep, budget_bytes)
                    .await
            }
            RawTable::MetricsGauge => {
                self.stream_records::<raw::Gauge>(&filter, &bind, keep, budget_bytes)
                    .await
            }
            RawTable::MetricsSum => {
                self.stream_records::<raw::Sum>(&filter, &bind, keep, budget_bytes)
                    .await
            }
            RawTable::MetricsHistogram => {
                self.stream_records::<raw::Histogram>(&filter, &bind, keep, budget_bytes)
                    .await
            }
            RawTable::MetricsExponentialHistogram => {
                self.stream_records::<raw::ExponentialHistogram>(&filter, &bind, keep, budget_bytes)
                    .await
            }
            RawTable::MetricsSummary => Err(self.error(UnreadRawTableError { table })),
        }
    }

    /// [`Self::read_records`] of `R`'s table.
    async fn stream_records<R: RawRow + RowOwned + RowRead>(
        &self,
        filter: &str,
        bind: &(dyn Fn(Query) -> Query + Sync),
        keep: &(dyn Fn(&RawRecord) -> bool + Sync),
        budget_bytes: usize,
    ) -> Result<Option<RawRead>, ClickHouseError> {
        // No ORDER BY: the primary key doesn't order rows by block, so a sort in ClickHouse would
        // hold the range at about five times its size. ClickHouse streams the rows on one thread,
        // and the records are sorted below.
        let sql = format!("SELECT {} FROM {} WHERE {filter}", R::COLUMNS, R::TABLE);
        let read = self
            .retry_transient(|| async {
                let mut cursor =
                    bind(self.client.query(&sql).with_setting("max_threads", "1")).fetch::<R>()?;
                let (mut records, mut streamed_bytes) = (Vec::new(), 0_usize);
                while let Some(row) = cursor.next().await? {
                    streamed_bytes = streamed_bytes.saturating_add(row.size_bytes());
                    if streamed_bytes > budget_bytes {
                        return Ok(None);
                    }
                    if let Ok(record) = row.try_into_record()
                        && keep(&record)
                    {
                        records.push(record);
                    }
                }
                Ok(Some(RawRead {
                    records,
                    streamed_bytes,
                }))
            })
            .await?;
        Ok(read.map(|mut read| {
            read.records
                .sort_unstable_by_key(|record| (record.block, record.offset));
            read
        }))
    }

    /// The highest `_block_number` in `blocks` of `table` of each of `streams`, read from only the
    /// parts that overlap `blocks`. A stream with no row in `blocks` is absent.
    pub async fn read_newest_blocks(
        &self,
        table: RawTable,
        blocks: BlockRange,
        streams: &[StreamName],
    ) -> Result<BTreeMap<StreamName, u64>, ClickHouseError> {
        let streams: Vec<&str> = streams.iter().map(StreamName::as_str).collect();
        let sql = format!(
            "SELECT stream, toUInt64(max(_block_number)) FROM {table} WHERE {BLOCK_RANGE} \
             AND stream IN {{streams:Array(String)}} GROUP BY stream"
        );
        Ok(self
            .client
            .query(&sql)
            .param("lo", blocks.lo())
            .param("hi", blocks.hi())
            .param("streams", &streams)
            .fetch_all::<(String, u64)>()
            .await
            .map_err(|e| self.error(e))?
            .into_iter()
            .filter_map(|(stream, newest)| Some((stream.parse().ok()?, newest)))
            .collect())
    }

    /// Inserts the rows of `rows` whose (`tenant_id`, `event_id`) isn't in their table yet, at any
    /// `ts`, under `plan`'s tokens, and returns how many it inserted (none on a rerun whose inserts
    /// all landed before `finish`) and each given row's first writer. Rows of `replaying`, the
    /// sessions a replay is rewriting, are left out, since the replay writes them. Each insert
    /// carries at most a fixed budget of estimated bytes, or one larger row, so its memory doesn't
    /// grow with the range; a rerun after a partial landing inserts each remaining row once,
    /// however `replaying` changed between its tries.
    pub async fn insert_new_core(
        &self,
        rows: TableRows,
        plan: &PlannedCursor,
        replaying: &BTreeSet<(TenantId, SessionId)>,
    ) -> Result<Written, InsertCoreError> {
        self.insert_new_chunks(
            rows,
            |row| is_kept(row, replaying),
            |table, chunk| plan.dedup_token(table, chunk),
            usize::MAX,
            CoreTarget::Core,
        )
        .await
    }

    #[cfg(feature = "test-util")]
    /// Whether every shared reader slot is in use.
    pub fn shared_readers_full(&self) -> bool {
        self.reader_queries.available_permits() == 0
    }

    /// [`Self::insert_new_core`] stopped after its first `chunk_count` chunks, as a pass that
    /// fails part way through a table leaves it.
    #[cfg(any(test, feature = "test-util"))]
    pub async fn insert_new_core_partly(
        &self,
        rows: TableRows,
        plan: &PlannedCursor,
        replaying: &BTreeSet<(TenantId, SessionId)>,
        chunk_count: usize,
    ) -> Result<Written, InsertCoreError> {
        self.insert_new_chunks(
            rows,
            |row| is_kept(row, replaying),
            |table, chunk| plan.dedup_token(table, chunk),
            chunk_count,
            CoreTarget::Core,
        )
        .await
    }

    /// Inserts the new rows that `keep` keeps of `rows` into `target` in chunks, the first
    /// `chunk_count` of them, each under the token `token` gives its table and chunk index. A
    /// new row `keep` leaves out still names its record as its first writer: the replay that
    /// rewrites its session writes it from that record.
    pub(crate) async fn insert_new_chunks(
        &self,
        rows: TableRows,
        keep: impl Fn(&CoreRow) -> bool,
        token: impl Fn(CoreTable, usize) -> DedupToken,
        chunk_count: usize,
        target: CoreTarget<'_>,
    ) -> Result<Written, InsertCoreError> {
        // Chunks are cut before the existence check and `keep`, so a rerun gives each remaining
        // row the chunk index, and so the token, it had on the first run, whatever `keep` left
        // out of either.
        let table = rows.table();
        let chunks: Vec<TableRows> = chunks_within(rows, CORE_INSERT_BUDGET_BYTES)
            .map_err(InsertCoreError::Estimate)?
            .into_iter()
            .take(chunk_count)
            .collect();
        // One check for every chunk's rows, a query per batch of ids, not one per chunk: large
        // rows cut into many chunks of a few rows each.
        let candidates = Candidates::from_rows(chunks.iter().flat_map(TableRows::rows))
            .map_err(|error| InsertCoreError::Check(self.error(error)))?;
        let Stored { keys, writers } = self
            .find_stored(table, candidates, target)
            .await
            .map_err(InsertCoreError::Check)?;
        let mut written = Written {
            first_writers: writers,
            ..Written::default()
        };
        for (chunk_index, chunk) in chunks.into_iter().enumerate() {
            // TableRows already kept only the first row per tenant and event before splitting,
            // so no later chunk can repeat a key inserted by this one.
            let kept = if keys.is_empty() && chunk.rows().iter().all(&keep) {
                written
                    .first_writers
                    .extend(chunk.rows().iter().map(|row| row.header().raw_ref));
                chunk
            } else {
                let mut new_rows = chunk.into_rows().into_vec();
                new_rows.retain(|row| !keys.contains(&stored_key(row)));
                written
                    .first_writers
                    .extend(new_rows.iter().map(|row| row.header().raw_ref));
                let Some(kept) = TableRows::group(new_rows.into_iter().filter(&keep)).pop() else {
                    continue;
                };
                kept
            };
            written.row_count += kept.rows().len();
            self.insert_chunk(&kept, &token(kept.table(), chunk_index), target)
                .await
                .map_err(InsertCoreError::Insert)?;
        }
        Ok(written)
    }

    /// Which of `candidates`, rows of `table` ([`Candidates::from_rows`]), `target` finds stored, by
    /// (`tenant_id`, `event_id`), with each such stored row's `raw_ref`, checking per tenant and,
    /// where the table sorts by session, by session: many records write one row under one
    /// `event_id`, each with its own `ts`.
    async fn find_stored(
        &self,
        table: CoreTable,
        candidates: Candidates<'_>,
        target: CoreTarget<'_>,
    ) -> Result<Stored, ClickHouseError> {
        let window = candidates.window.as_ref();
        let stored: Vec<(TenantId, rows::StoredWriter)> = self
            .fetch_stored(&id_batches(candidates.keys), |batch| {
                let session_set = match batch.sessions {
                    Some(_) => SessionSet::In(SESSIONS),
                    None => SessionSet::Null,
                };
                let sql = target.existing_sql(table, session_set, window);
                let query = target.bind(self.client.query(&sql));
                match window {
                    Some(bounds) => query
                        .param("metrics", &bounds.metrics)
                        .param("first_ns", bounds.first_ns)
                        .param("last_ns", bounds.last_ns),
                    None => query,
                }
            })
            .await?;
        let mut found = Stored::default();
        for (
            tenant,
            rows::StoredWriter {
                event_id,
                table,
                block,
                offset,
            },
        ) in stored
        {
            found.keys.insert((tenant, event_id));
            found.writers.insert(RawRef {
                table,
                block,
                offset,
            });
        }
        Ok(found)
    }

    /// The rows each of `batches` finds stored, with the columns `T` names, by the query `query`
    /// gives it with its tenant, sessions and ids bound: one query per batch.
    async fn fetch_stored<T: RowOwned + RowRead>(
        &self,
        batches: &[IdBatch],
        query: impl Fn(&IdBatch) -> Query + Sync,
    ) -> Result<Vec<(TenantId, T)>, ClickHouseError> {
        let mut stored = Vec::new();
        for batch in batches {
            let found: Vec<T> = self
                .retry_transient(|| {
                    let query = query(batch)
                        .param("tenant", batch.tenant.to_string())
                        .param("ids", &batch.ids);
                    match &batch.sessions {
                        Some(sessions) => query.param("sessions", sessions),
                        None => query,
                    }
                    .fetch_all()
                })
                .await?;
            stored.extend(found.into_iter().map(|row| (batch.tenant, row)));
        }
        Ok(stored)
    }

    /// Inserts `rows`, the new rows of one chunk of their table, into `target` in one insert
    /// under the chunk's `token`, so a retry of the same chunk counts once.
    async fn insert_chunk(
        &self,
        rows: &TableRows,
        token: &DedupToken,
        target: CoreTarget<'_>,
    ) -> Result<(), ClickHouseError> {
        let table = target.table_name(rows.table());
        self.insert_batch(CoreBatch::from(rows), &table, &token.to_string())
            .await
    }

    /// Inserts a planned range's record counts (`core_pipeline_range`), keyed by the plan's
    /// [`PlannedCursor::range_count_id`], in one insert under the plan's counts token. A rerun of
    /// a saved plan writes only those whose (`tenant_id`, `event_id`) isn't stored yet, at any
    /// `ts`, so it writes them once, even past the token's window. Counts of `replaying`, the
    /// sessions a replay is rewriting, are left out, as [`Self::insert_new_core`] leaves out
    /// their rows.
    pub async fn insert_range_counts(
        &self,
        mut rows: Vec<PipelineRangeRow>,
        plan: &PlannedCursor,
        replaying: &BTreeSet<(TenantId, SessionId)>,
    ) -> Result<(), ClickHouseError> {
        rows.retain(|row| is_written_live(row.tenant_id, row.session_id, replaying));
        // The ids hash the plan, so only a rerun of a saved one can find them stored.
        let candidates = rows
            .iter()
            .filter(|_| plan.is_rerun())
            .map(|row| (row.tenant_id, None, row.event_id))
            .collect();

        // The rows' own normalizers, not the plan's consumer: a harness's scan counts for each of
        // its normalizers under one plan. They, the range and core_pipeline_range's
        // `event_id_idx` serve the check.
        let normalizers: BTreeSet<&str> = rows.iter().map(|row| row.normalizer.as_str()).collect();
        let table = PipelineRangeRow::TABLE;
        let sql = format!(
            "SELECT ?fields FROM {table} WHERE {}",
            stored_condition(KeyPrefix::Range, IDS)
        );
        let stored: BTreeSet<(TenantId, EventId)> = self
            .fetch_stored::<rows::StoredId>(&id_batches(candidates), |_| {
                self.client
                    .query(&sql)
                    .param("normalizers", &normalizers)
                    .param("raw_table", plan.key().source_table())
                    .param("block_first", plan.range().lo())
                    .param("block_last", plan.range().hi())
            })
            .await?
            .into_iter()
            .map(|(tenant, stored)| (tenant, stored.event_id))
            .collect();
        let new: Vec<rows::PipelineRange> = rows
            .into_iter()
            .filter(|row| !stored.contains(&(row.tenant_id, row.event_id)))
            .map(rows::PipelineRange::from)
            .collect();

        // A range that holds none of the normalizers' records, or whose counts landed, writes
        // nothing.
        if new.is_empty() {
            return Ok(());
        }
        self.insert(&self.client, table, &new, &plan.counts_token().to_string())
            .await
    }

    /// Rows of a core table in `blocks`, for the linker's cursor.
    pub async fn read_core(
        &self,
        table: CoreTable,
        blocks: BlockRange,
    ) -> Result<Vec<CoreRow>, ClickHouseError> {
        let sql = format!(
            "SELECT ?fields FROM {table} WHERE {BLOCK_RANGE} ORDER BY _block_number, _block_offset"
        );
        self.read_table(
            table,
            |query| query.param("lo", blocks.lo()).param("hi", blocks.hi()),
            &sql,
        )
        .await
    }

    /// Every row of one unit in `tables`: rows whose `session_id` (for a session) or
    /// `turn_id` (for a turn) is the unit, and every Codex span in the traces of those spans, which
    /// may hold other turns' and sessions' spans too.
    pub async fn read_unit(
        &self,
        tenant: TenantId,
        unit: Unit,
        tables: &[CoreTable],
    ) -> Result<Vec<CoreRow>, ClickHouseError> {
        let mut rows = Vec::new();
        for &table in tables {
            let Some(filter) = unit_filter(table, unit) else {
                continue;
            };
            let sql = format!(
                "SELECT ?fields FROM {table} WHERE tenant_id = {{tenant:UUID}} AND {filter} \
                 ORDER BY _block_number, _block_offset"
            );
            let bind = |query: Query| {
                let query = query
                    .param("tenant", tenant.to_string())
                    .param("session", unit.session().to_string());
                match unit {
                    Unit::Turn { turn, .. } => query.param("turn", turn.to_string()),
                    Unit::Session(_) => query,
                }
            };
            rows.extend(self.read_table(table, bind, &sql).await?);
        }
        Ok(rows)
    }

    /// Every row of turn `turn` in `tables` of any of `sessions`, as [`Self::read_unit`] reads
    /// one session's: one statement a table for up to [`IDS_PER_QUERY`] sessions.
    pub async fn read_turn_in_sessions(
        &self,
        tenant: TenantId,
        sessions: &[SessionId],
        turn: TurnId,
        tables: &[CoreTable],
    ) -> Result<Vec<CoreRow>, ClickHouseError> {
        let ids: Vec<String> = sessions.iter().map(ToString::to_string).collect();
        // By the key's `session_id` set, so the statements don't grow with the sessions.
        let in_sessions = format!("session_id IN {SESSIONS}");
        let mut rows = Vec::new();
        for &table in tables {
            let Some(filter) = turn_filter(table, &in_sessions) else {
                continue;
            };
            let sql = format!(
                "SELECT ?fields FROM {table} WHERE tenant_id = {{tenant:UUID}} AND {filter} \
                 ORDER BY _block_number, _block_offset"
            );
            for chunk in ids.chunks(IDS_PER_QUERY) {
                let bind = |query: Query| {
                    query
                        .param("tenant", tenant.to_string())
                        .param("sessions", chunk)
                        .param("turn", turn.to_string())
                };
                rows.extend(self.read_table(table, bind, &sql).await?);
            }
        }
        Ok(rows)
    }

    /// Every owned actual turn in `tenant` with a canonical Codex span in `traces`, in order.
    /// Each session/turn pair comes from the same row; unknown coordinates queue nothing.
    pub async fn read_codex_trace_turns<'a>(
        &self,
        tenant: TenantId,
        owner: &ExtId,
        traces: impl IntoIterator<Item = &'a TraceId>,
    ) -> Result<Vec<Unit>, ClickHouseError> {
        let sql = "SELECT DISTINCT lower(hex(assumeNotNull(span.session_id))) AS session, \
                          lower(hex(assumeNotNull(span.turn_id))) AS turn \
                   FROM core_codex_llm_call_span AS span \
                   WHERE span.tenant_id = {tenant:UUID} AND span.trace_id IN {traces:Array(String)} \
                     AND startsWith(span.stream, {prefix:String}) \
                     AND span.session_id IS NOT NULL AND span.turn_id IS NOT NULL \
                   ORDER BY session, turn";
        let traces: Vec<String> = traces.into_iter().map(ToString::to_string).collect();
        let prefix = format!("{}.", owner.as_str());
        let mut turns = BTreeSet::new();
        for chunk in traces.chunks(IDS_PER_QUERY) {
            let found: Vec<(String, String)> = self
                .retry_transient(|| {
                    self.client
                        .query(sql)
                        .param("tenant", tenant.to_string())
                        .param("prefix", &prefix)
                        .param("traces", chunk)
                        .fetch_all()
                })
                .await?;
            for (session, turn) in found {
                turns.insert(Unit::Turn {
                    session: session.parse().map_err(|error| {
                        self.invalid("core_codex_llm_call_span", "session_id", error)
                    })?,
                    turn: turn.parse().map_err(|error| {
                        self.invalid("core_codex_llm_call_span", "turn_id", error)
                    })?,
                });
            }
        }
        Ok(turns.into_iter().collect())
    }

    /// Every `core_session` row above `session`, following `parent_session_id`, nearest
    /// first. A cycle in the stored parents ends the walk.
    pub async fn read_session_ancestors(
        &self,
        tenant: TenantId,
        session: SessionId,
    ) -> Result<Vec<CoreRow>, ClickHouseError> {
        let mut seen = BTreeSet::new();
        let mut frontier = vec![session];
        let mut ancestors = Vec::new();
        loop {
            frontier.retain(|id| seen.insert(*id));
            if frontier.is_empty() {
                break;
            }
            let rows = self.read_sessions(tenant, &frontier).await?;
            frontier = rows
                .iter()
                .filter_map(|row| {
                    // `read_sessions` reads only `core_session` rows.
                    let CoreRow::Session(row) = row else {
                        return None;
                    };
                    row.parent_session_id
                })
                .collect();
            ancestors.extend(rows);
        }
        // The first level read is the session's own rows.
        let own: EventId = session.into();
        ancestors.retain(|row| row.header().event_id != own);
        Ok(ancestors)
    }

    /// The `core_message` rows of `session` from its latest `assistant` message before offset
    /// `before` (by `source_offset`) up to `before`, that message included, in file order: a unit
    /// whose first message is at `before` reads the run of user lines still open at its start,
    /// with the notices and attachments between them, and where that run began. The first row is
    /// that `assistant` message, unless the session has none before `before`, when the rows reach
    /// back to the file's start. `None` when there are more than `messages_max`, so a caller
    /// never links over part of them.
    pub async fn read_messages_since_last_assistant(
        &self,
        tenant: TenantId,
        session: SessionId,
        before: u64,
        messages_max: u64,
    ) -> Result<Option<Vec<CoreRow>>, ClickHouseError> {
        // A row without an offset (an OTel prompt's copy) has no place in the file, so it is left
        // out.
        let sql = "SELECT ?fields FROM core_message \
                   WHERE tenant_id = {tenant:UUID} \
                     AND session_id = toFixedString(unhex({session:String}), 16) \
                     AND source_offset < {before:UInt64} \
                     AND source_offset >= ifNull((SELECT max(source_offset) FROM core_message \
                         WHERE tenant_id = {tenant:UUID} \
                           AND session_id = toFixedString(unhex({session:String}), 16) \
                           AND source_offset < {before:UInt64} AND role = 'assistant'), 0) \
                   ORDER BY source_offset, event_id \
                   LIMIT {limit:UInt64}";
        let bind = |query: Query| {
            query
                .param("tenant", tenant.to_string())
                .param("session", session.to_string())
                .param("before", before)
                .param("limit", messages_max.saturating_add(1))
        };
        let rows = self.read_table(CoreTable::Message, bind, sql).await?;
        Ok((rows.len() as u64 <= messages_max).then_some(rows))
    }

    /// The earliest raw record, by block and block offset, of each of `sessions`' `core_session`
    /// rows that a log of `streams` wrote: for a session whose rows come from its file's lines,
    /// one at least as early in the file as its first message's, such as a fork's first copied
    /// line. A session with no such row is absent.
    pub async fn read_session_first_records(
        &self,
        tenant: TenantId,
        sessions: &[SessionId],
        streams: &[StreamName],
    ) -> Result<BTreeMap<SessionId, RawRef>, ClickHouseError> {
        let sql = format!(
            "SELECT session, position.1 AS block, position.2 AS offset \
             FROM (SELECT lower(hex(event_id)) AS session, \
                min((raw_ref.block, raw_ref.offset)) AS position \
                FROM core_session \
                WHERE tenant_id = {{tenant:UUID}} AND event_id IN {SESSIONS} \
                  AND stream IN {{streams:Array(String)}} AND raw_ref.table = {{table:String}} \
                GROUP BY event_id) \
             ORDER BY session"
        );
        let streams: Vec<&str> = streams.iter().map(StreamName::as_str).collect();
        let ids: Vec<String> = sessions.iter().map(ToString::to_string).collect();
        let mut records = BTreeMap::new();
        for chunk in ids.chunks(IDS_PER_QUERY) {
            #[derive(Row, Deserialize)]
            struct First {
                session: String,
                block: u64,
                offset: u64,
            }
            let found: Vec<First> = self
                .retry_transient(|| {
                    self.client
                        .query(&sql)
                        .param("tenant", tenant.to_string())
                        .param("sessions", chunk)
                        .param("streams", &streams)
                        .param("table", RawTable::Logs.as_str())
                        .fetch_all()
                })
                .await?;
            for First {
                session,
                block,
                offset,
            } in found
            {
                let session = session
                    .parse()
                    .map_err(|e| self.invalid("core_session", "event_id", e))?;
                let raw_ref = RawRef {
                    table: RawTable::Logs,
                    block,
                    offset,
                };
                records.insert(session, raw_ref);
            }
        }
        Ok(records)
    }

    /// The sessions whose rows can name a turn of `session`: its tree's root (`session` itself,
    /// unless its `core_session` row names a root) and every session whose row names that root,
    /// as a Claude Code subagent's names its parent, whose prompts its lines' turns are. Sorted.
    pub async fn read_turn_sessions(
        &self,
        tenant: TenantId,
        session: SessionId,
    ) -> Result<Vec<SessionId>, ClickHouseError> {
        // The root comes from the session's own row, by the key; the sessions below it from
        // `root_session_id`, which no key orders, so the tenant's session rows are read once.
        let sql = "WITH ifNull((SELECT any(root_session_id) FROM core_session \
                       WHERE tenant_id = {tenant:UUID} \
                         AND event_id = toFixedString(unhex({session:String}), 16)), \
                       toFixedString(unhex({session:String}), 16)) AS root \
                   SELECT DISTINCT lower(hex(event_id)) AS id FROM core_session \
                   WHERE tenant_id = {tenant:UUID} AND (event_id = root OR root_session_id = root) \
                   ORDER BY id";
        let found: Vec<String> = self
            .retry_transient(|| {
                self.client
                    .query(sql)
                    .param("tenant", tenant.to_string())
                    .param("session", session.to_string())
                    .fetch_all()
            })
            .await?;
        let mut sessions = found
            .into_iter()
            .map(|id| {
                id.parse()
                    .map_err(|e| self.invalid("core_session", "event_id", e))
            })
            .collect::<Result<Vec<SessionId>, _>>()?;
        // A session whose row hasn't landed yet still holds its own rows.
        if let Err(at) = sessions.binary_search(&session) {
            sessions.insert(at, session);
        }
        Ok(sessions)
    }

    /// The `event_id` of every session below `session` that `owner`, a harness kind or a connector
    /// id, wrote ([`ExtId::writes`]): the sessions a late row of `session` can change. The walk
    /// follows `parent_session_id` through every owner's sessions, every level down, because a
    /// delegate chain can cross harnesses; only the sessions returned are filtered. Sorted by id.
    pub async fn read_session_descendants(
        &self,
        tenant: TenantId,
        session: SessionId,
        owner: &ExtId,
    ) -> Result<Vec<SessionId>, ClickHouseError> {
        #[derive(Row, Deserialize)]
        struct Child {
            id: String,
            stream: String,
        }

        let mut seen = BTreeSet::from([session]);
        let mut frontier = vec![session];
        let mut written = BTreeSet::new();
        let sql = format!(
            "SELECT DISTINCT lower(hex(event_id)) AS id, stream FROM core_session \
             WHERE tenant_id = {{tenant:UUID}} AND parent_session_id IN {IDS} \
             ORDER BY id, stream"
        );
        while !frontier.is_empty() {
            let ids: Vec<String> = frontier.iter().map(ToString::to_string).collect();
            let mut children: Vec<Child> = Vec::new();
            for chunk in ids.chunks(IDS_PER_QUERY) {
                let found: Vec<Child> = self
                    .client
                    .query(&sql)
                    .param("tenant", tenant.to_string())
                    .param("ids", chunk)
                    .fetch_all()
                    .await
                    .map_err(|e| self.error(e))?;
                children.extend(found);
            }
            frontier.clear();
            for child in children {
                let id: SessionId = child
                    .id
                    .parse()
                    .map_err(|e| self.invalid("core_session", "event_id", e))?;
                // A session already seen, the start included, is never its own descendant.
                if !seen.insert(id) {
                    continue;
                }
                if child
                    .stream
                    .parse()
                    .is_ok_and(|stream| owner.writes(&stream))
                {
                    written.insert(id);
                }
                frontier.push(id);
            }
        }
        Ok(written.into_iter().collect())
    }

    /// `tenant`'s sessions besides `sessions` whose derived rows can read rows of one of them, in
    /// order: the parent and the root each session row of `sessions` names, and the sessions
    /// whose rows name one of `sessions` as theirs. A Claude Code subagent's OTel records name its
    /// root's session, and the end of the call that launched it can sit in the subagent's.
    pub async fn read_related_sessions(
        &self,
        tenant: TenantId,
        sessions: &[SessionId],
    ) -> Result<Vec<SessionId>, ClickHouseError> {
        let sql = format!(
            "SELECT DISTINCT lower(hex(assumeNotNull(related))) AS session FROM ( \
               SELECT event_id AS related FROM core_session \
                 WHERE tenant_id = {{tenant:UUID}} \
                   AND (root_session_id IN {IDS} OR parent_session_id IN {IDS}) \
               UNION ALL \
               SELECT arrayJoin([root_session_id, parent_session_id]) FROM core_session \
                 WHERE tenant_id = {{tenant:UUID}} AND event_id IN {IDS}) \
             WHERE related IS NOT NULL ORDER BY session"
        );
        let ids: Vec<String> = sessions.iter().map(ToString::to_string).collect();
        let mut related = self
            .read_chunked_call_sessions(&sql, tenant, &ids, "core_session", |query| query)
            .await?;
        for session in sessions {
            related.remove(session);
        }
        Ok(related.into_iter().collect())
    }

    /// Roots whose running totals include calls from any of these subagent sessions.
    pub async fn read_subagent_roots(
        &self,
        tenant: TenantId,
        sessions: &BTreeSet<SessionId>,
    ) -> Result<BTreeSet<SessionId>, ClickHouseError> {
        let sql = format!(
            "SELECT DISTINCT lower(hex(assumeNotNull(root_session_id))) AS root FROM core_session \
             WHERE tenant_id = {{tenant:UUID}} AND event_id IN {IDS} \
             AND relation = 'subagent' AND root_session_id IS NOT NULL ORDER BY root"
        );
        let ids: Vec<String> = sessions.iter().map(ToString::to_string).collect();
        self.read_chunked_call_sessions(&sql, tenant, &ids, "core_session", |query| query)
            .await
    }

    /// Inserts the pass's batch, its header row and one row per link, in one insert carrying the
    /// batch's token, as one block of its own, so the header and its links share one
    /// `_block_number`. On an error the pass is dropped and its entry stays queued, so the next
    /// poll settles it again.
    pub async fn insert_links(
        &self,
        pass: SettlePass,
        links: &[Link],
    ) -> Result<Inserted, ClickHouseError> {
        let token = DedupToken::for_batch(pass.batch()).to_string();
        let rows: Vec<rows::CoreLink> =
            pass.batch().rows(links).map(rows::CoreLink::from).collect();
        self.insert(&self.client, scry_schema::LinkRow::TABLE, &rows, &token)
            .await?;
        Ok(pass.inserted())
    }

    /// The sessions with a session row, its harness's or a Codex billing facet standing in for
    /// one, and no batch of `consumer` at `version` in `core_link`: those the consumer has never
    /// stored at that version, by tenant, each tenant's in order.
    pub async fn read_unstored_sessions(
        &self,
        consumer: &LinkerId,
        version: u32,
    ) -> Result<BTreeMap<TenantId, Vec<SessionId>>, ClickHouseError> {
        let sql = format!(
            "SELECT toString(tenant_id) AS tenant, lower(hex(event_id)) AS session \
             FROM ({SESSION_ROWS_SQL}) \
             WHERE (tenant_id, event_id) NOT IN (SELECT tenant_id, unit FROM core_link \
                WHERE linker = {{consumer:String}} AND linker_version = {{version:UInt32}} \
                AND kind = 'batch') \
             ORDER BY tenant, session"
        );
        let query = self
            .client
            .query(&sql)
            .param("consumer", consumer.as_str())
            .param("version", version);
        self.read_sessions_by_tenant(query, "core_session").await
    }

    /// Those of `sessions` of `tenant` that still have a session row, as
    /// [`Self::read_unstored_sessions`] reads one, or a batch of `consumer` in `core_link`: every
    /// session a bulk lists has one or the other until a session purge deletes both.
    pub async fn read_existing_sessions(
        &self,
        tenant: TenantId,
        consumer: &LinkerId,
        sessions: &[SessionId],
    ) -> Result<BTreeSet<SessionId>, ClickHouseError> {
        let sql = format!(
            "SELECT lower(hex(event_id)) AS session FROM ( \
                SELECT event_id FROM ({SESSION_ROWS_SQL}) \
                WHERE tenant_id = {{tenant:UUID}} AND event_id IN {IDS} \
                UNION DISTINCT SELECT unit AS event_id FROM core_link \
                WHERE tenant_id = {{tenant:UUID}} AND linker = {{consumer:String}} \
                    AND kind = 'batch' AND unit IN {IDS}) \
             ORDER BY session"
        );
        let ids: Vec<String> = sessions.iter().map(SessionId::to_string).collect();
        let query = self
            .client
            .query(&sql)
            .param("tenant", tenant.to_string())
            .param("consumer", consumer.as_str())
            .param("ids", &ids);
        let rows: Vec<String> = self.retry_transient(|| query.clone().fetch_all()).await?;
        rows.into_iter()
            .map(|session| {
                session
                    .parse()
                    .map_err(|e| self.invalid("core_session", "event_id", e))
            })
            .collect()
    }

    /// The sessions `sql` lists as its `tenant` and `session` columns, by tenant, each tenant's in
    /// the order it lists them: those a consumer stores again in bulk because their stored rows no
    /// longer match what they were derived from, such as rows priced at another price catalog
    /// than the dictionaries hold.
    pub async fn read_listed_sessions(
        &self,
        sql: &str,
    ) -> Result<BTreeMap<TenantId, Vec<SessionId>>, ClickHouseError> {
        self.read_sessions_by_tenant(self.client.query(sql), "a listed session")
            .await
    }

    /// The sessions `query` reads as its `tenant` and `session` columns, by tenant; an invalid id
    /// names `source`, where the query read it.
    async fn read_sessions_by_tenant(
        &self,
        query: Query,
        source: &'static str,
    ) -> Result<BTreeMap<TenantId, Vec<SessionId>>, ClickHouseError> {
        let rows: Vec<(String, String)> =
            self.retry_transient(|| query.clone().fetch_all()).await?;
        let mut sessions: BTreeMap<TenantId, Vec<SessionId>> = BTreeMap::new();
        for (tenant, session) in rows {
            let tenant = tenant
                .parse()
                .map_err(|e| self.invalid(source, "tenant_id", e))?;
            let session = session
                .parse()
                .map_err(|e| self.invalid(source, "event_id", e))?;
            sessions.entry(tenant).or_default().push(session);
        }
        Ok(sessions)
    }

    /// Reloads the dictionaries of prices, models, aliases and model rules, so a read sees what
    /// was just written to Postgres rather than waiting for their lifetime.
    pub async fn reload_price_dictionaries(&self) -> Result<(), ClickHouseError> {
        for dictionary in PRICE_DICTIONARIES {
            let sql = format!("SYSTEM RELOAD DICTIONARY {dictionary}");
            self.retry_transient(|| self.client.query(&sql).execute())
                .await?;
        }
        Ok(())
    }

    /// Stores `batch` by `rule`, in this order: the sessions' rows, unless the rule's `source`
    /// finds none, then a header row per session in `core_link`, which makes its rows the
    /// session's newest, then, for a rule that names a superseded table, a read of the UTC days
    /// the sessions' rows of every batch cover, which `queue_days` queues, then one DELETE of the
    /// sessions' rows of older batches. A read therefore finds each session's previous batch until
    /// its new header lands, and never a session left without rows; and the days count a call the
    /// batch moved or removed, whose older batch is still stored. The inserts share the batch's
    /// token, which names its generation and its sessions, so a retry lands once and a batch of
    /// other sessions never shares it. A failure before the headers leaves rows no header names,
    /// which no reader counts and the sessions' next batch deletes, its generation being higher; a
    /// failed queue or DELETE leaves the older batches, which the next batch reads and deletes too.
    pub async fn store_sessions(
        &self,
        batch: &ConsumerBatch,
        rule: &SessionRule<'_>,
        queue_days: impl AsyncFnOnce(&BTreeSet<NaiveDate>) -> Result<(), PostgresError>,
    ) -> Result<(), StoreSessionsError> {
        let ConsumerBatch {
            tenant_id,
            consumer,
            linker_version,
            generation,
            sessions,
        } = batch;
        let token = DedupToken::for_sessions(batch).to_string();
        let tenant = tenant_id.to_string();
        let sessions_text = scry_query::sessions_param(sessions);
        let bind = |query: Query| {
            query
                .param("tenant_id", &tenant)
                .with_setting("param_sessions", &sessions_text)
                .param("linker_version", linker_version)
                .param("generation", generation)
        };
        let has_rows = match rule.source {
            Some(source) => self
                .retry_transient(|| bind(self.client.query(source)).fetch_optional::<u8>())
                .await
                .map_err(StoreSessionsError::Rows)?
                .is_some(),
            None => true,
        };
        if has_rows {
            self.retry_transient(|| {
                session_insert(bind(self.client.query(rule.sql)), &token)
                    // This planner pass, which derives bounds from chained comparisons, speeds up
                    // no rule and hashes a rule's every subquery.
                    .with_setting("optimize_and_compare_chain", "0")
                    .execute()
            })
            .await
            .map_err(StoreSessionsError::Rows)?;
        }

        self.insert_headers(
            *tenant_id,
            consumer,
            *linker_version,
            *generation,
            sessions.iter().map(|&session| Unit::Session(session)),
            &token,
        )
        .await
        .map_err(StoreSessionsError::Headers)?;

        let Some(table) = rule.superseded else {
            return Ok(());
        };
        // Read and queued before the delete, so the days of the batches it supersedes count, a
        // slow threshold that counted a call there changing too, and a failed queue leaves those
        // batches for the retry's read.
        let sql = format!(
            "SELECT DISTINCT toString(toDate(ts, 'UTC')) FROM {table} \
             WHERE tenant_id = {{tenant_id:UUID}} AND session_id IN {SESSIONS_PARAM_SQL}"
        );
        let days: Vec<String> = self
            .retry_transient(|| bind(self.client.query(&sql)).fetch_all())
            .await
            .map_err(StoreSessionsError::ReadDays)?;
        let days = days
            .iter()
            .map(|day| {
                day.parse().map_err(|e| {
                    StoreSessionsError::ReadDays(self.invalid(table.as_str(), "ts", e))
                })
            })
            .collect::<Result<_, _>>()?;
        queue_days(&days)
            .await
            .map_err(StoreSessionsError::QueueDays)?;

        self.wait_for_row_removals(Some(table))
            .await
            .map_err(StoreSessionsError::WaitForRowRemovals)?;
        // The sessions share one generation, so one bound covers them all; the set the rule read
        // lets the key pick their granules.
        let sql = format!(
            "DELETE FROM {table} WHERE tenant_id = {{tenant_id:UUID}} AND session_id IN {SESSIONS_PARAM_SQL} \
             AND (linker_version, generation) < ({{linker_version:UInt32}}, {{generation:UInt64}})"
        );
        self.retry_transient(|| bind(self.lightweight_delete(&sql)).execute())
            .await
            .map_err(StoreSessionsError::DeleteSuperseded)
    }

    /// Stores the batch of `pass` by `rule`, queuing its days with `queue_days`
    /// ([`Self::store_sessions`]), and returns its entries, ready to dequeue. On an error the
    /// entries stay queued, and their sessions' next batch stores them at a newer generation.
    pub async fn settle_sessions(
        &self,
        pass: SessionsSettlePass,
        rule: &SessionRule<'_>,
        queue_days: impl AsyncFnOnce(&BTreeSet<NaiveDate>) -> Result<(), PostgresError>,
    ) -> Result<Vec<Inserted>, StoreSessionsError> {
        self.store_sessions(pass.batch(), rule, queue_days).await?;
        Ok(pass.inserted())
    }

    /// Stores the batch of `pass`, the slow thresholds of its days, as [`Self::store_sessions`]
    /// stores sessions': the days' thresholds, then a header per day in
    /// `core_link`, keyed by the day's 16-byte unit, then one DELETE of the days' older batches.
    /// Returns the entries, ready to dequeue; on an error they stay queued.
    pub async fn settle_days(
        &self,
        pass: DaysSettlePass,
    ) -> Result<Vec<StoredDay>, SettleDaysError> {
        let DaysBatch {
            tenant_id,
            consumer,
            linker_version,
            generation,
            days,
        } = pass.batch();
        let token = DedupToken::for_days(pass.batch()).to_string();
        let tenant = tenant_id.to_string();
        let day_texts: Vec<String> = days.iter().map(NaiveDate::to_string).collect();
        let bind = |query: Query| {
            query
                .param("tenant_id", &tenant)
                .param("days", &day_texts)
                .param("linker_version", linker_version)
                .param("generation", generation)
        };
        self.retry_transient(|| {
            session_insert(bind(self.client.query(&SLOW_THRESHOLDS_SQL)), &token).execute()
        })
        .await
        .map_err(SettleDaysError::Rows)?;

        // `core_link` keys a unit by its 16 bytes alone, so a day's header is a session batch's
        // over the day's bytes.
        self.insert_headers(
            *tenant_id,
            consumer,
            *linker_version,
            *generation,
            days.iter()
                .map(|&day| Unit::Session(SessionId::from_bytes(crate::postgres::day_unit(day)))),
            &token,
        )
        .await
        .map_err(SettleDaysError::Headers)?;

        self.wait_for_row_removals(Some(PurgedTable::SlowThreshold))
            .await
            .map_err(SettleDaysError::DeleteSuperseded)?;
        let sql = format!(
            "DELETE FROM {SLOW_THRESHOLD_TABLE} WHERE tenant_id = {{tenant_id:UUID}} \
             AND day IN (SELECT arrayJoin({DAYS_PARAM_SQL})) \
             AND (linker_version, generation) < ({{linker_version:UInt32}}, {{generation:UInt64}})"
        );
        self.retry_transient(|| bind(self.lightweight_delete(&sql)).execute())
            .await
            .map_err(SettleDaysError::DeleteSuperseded)?;
        Ok(pass.stored())
    }

    /// Inserts a batch header in `core_link` for each of `units` under `token`, which makes the
    /// rows `consumer` at `linker_version` stored under `generation` each unit's newest: the
    /// header a settle that read no rows writes.
    async fn insert_headers(
        &self,
        tenant_id: TenantId,
        consumer: &LinkerId,
        linker_version: u32,
        generation: u64,
        units: impl Iterator<Item = Unit>,
        token: &str,
    ) -> Result<(), ClickHouseError> {
        let link_batches: Vec<LinkBatch> = units
            .map(|unit| {
                LinkBatch::new(
                    tenant_id,
                    consumer.clone(),
                    linker_version,
                    unit,
                    generation,
                    std::iter::empty(),
                )
            })
            .collect();
        let headers: Vec<rows::CoreLink> = link_batches
            .iter()
            .flat_map(|link_batch| link_batch.rows(&[]))
            .map(rows::CoreLink::from)
            .collect();
        self.insert(&self.client, scry_schema::LinkRow::TABLE, &headers, token)
            .await
    }

    /// Each tenant's UTC days that hold a stored call line or tool-call step, of any batch, as
    /// `calls`, and the days that hold a stored slow threshold, of any batch, as `thresholds`:
    /// the days whose calls count toward a slow threshold, and the days a recompute must reach
    /// even when no call is left in their window.
    pub async fn read_slow_threshold_days(
        &self,
    ) -> Result<BTreeMap<TenantId, SlowThresholdDays>, ClickHouseError> {
        let sql = format!(
            "SELECT toString(tenant_id), toString(day), is_call FROM ( \
                SELECT DISTINCT tenant_id, toDate(ts, 'UTC') AS day, true AS is_call \
                FROM {CALL_LINE_TABLE} \
                UNION DISTINCT SELECT DISTINCT tenant_id, toDate(ts, 'UTC'), true \
                FROM {SESSION_STEP_TABLE} WHERE kind = 'tool_call' \
                UNION DISTINCT SELECT DISTINCT tenant_id, day, false FROM {SLOW_THRESHOLD_TABLE}) \
             ORDER BY ALL"
        );
        let query = self.client.query(&sql);
        let rows: Vec<(String, String, bool)> =
            self.retry_transient(|| query.clone().fetch_all()).await?;
        let mut days: BTreeMap<TenantId, SlowThresholdDays> = BTreeMap::new();
        for (tenant, day, is_call) in rows {
            let (table, column) = if is_call {
                (CALL_LINE_TABLE, "ts")
            } else {
                (SLOW_THRESHOLD_TABLE, "day")
            };
            let tenant = tenant
                .parse()
                .map_err(|e| self.invalid(table, "tenant_id", e))?;
            let day = day.parse().map_err(|e| self.invalid(table, column, e))?;
            let tenant_days = days.entry(tenant).or_default();
            if is_call {
                tenant_days.calls.insert(day);
            } else {
                tenant_days.thresholds.insert(day);
            }
        }
        Ok(days)
    }

    /// The sessions of `tenant` with a call of `harness` on `account` whose billing kind the quota
    /// samples of that account fetched in `fetches`, each within `reach` of the one before, can
    /// change, in order: from the account's sample before the one previous to the first of them
    /// when both lie within `reach` before it, else from `reach` before it, to `reach` after the
    /// last, both included. A call between the two samples before a sample can wait on it as their
    /// next; a call before both never reads it.
    pub async fn read_account_sessions(
        &self,
        tenant: TenantId,
        harness: &HarnessKind,
        account: &str,
        fetches: RangeInclusive<DateTime<Utc>>,
        reach: TimeDelta,
    ) -> Result<Vec<SessionId>, ClickHouseError> {
        let first = self.instant_ns("first", *fetches.start())?;
        let last = self.instant_ns("last", *fetches.end())?;
        let fetch = "fromUnixTimestamp64Nano({first:Int64}, 'UTC')";
        let earliest = format!("{fetch} - INTERVAL {{reach_seconds:Int64}} SECOND");
        // The fetch of the sample `PREVIOUS_BRACKETING_SAMPLE_COUNT` before the first when that
        // many lie in the reach, else the epoch, which the reach bounds.
        let second_previous_fetch = format!(
            "SELECT if(count() = {PREVIOUS_BRACKETING_SAMPLE_COUNT}, min(ts), toDateTime64(0, 9, 'UTC')) \
            FROM (SELECT DISTINCT ts FROM core_quota_sample \
            WHERE tenant_id = {{tenant:UUID}} AND harness = {{harness:String}} \
            AND account = {{account:String}} AND ts >= {earliest} AND ts < {fetch} \
            ORDER BY ts DESC LIMIT {PREVIOUS_BRACKETING_SAMPLE_COUNT})"
        );
        let in_window = format!(
            "tenant_id = {{tenant:UUID}} AND account = {{account:String}} \
            AND ts >= greatest({earliest}, ({second_previous_fetch})) \
            AND ts <= fromUnixTimestamp64Nano({{last:Int64}}, 'UTC') \
                + INTERVAL {{reach_seconds:Int64}} SECOND"
        );
        // A stored line has the call's own instant; the OTel facets that name the account also
        // find a session whose lines are being stored while the sample lands, before they are in:
        // the facet's own, and its call's, which can be another (`read_call_sessions`), by
        // `core_llm_call`'s bloom index on `event_id`.
        let facets = format!(
            "FROM core_llm_call_otel WHERE {in_window} AND {harness_sql} = {{harness:String}}",
            harness_sql = scry_query::HARNESS_SQL
        );
        let sql = format!(
            "SELECT DISTINCT lower(hex(session_id)) AS session FROM ( \
                SELECT session_id FROM {call_lines} \
                WHERE {in_window} AND harness = {{harness:String}} \
                UNION ALL \
                SELECT session_id {facets} \
                UNION ALL \
                SELECT session_id FROM core_llm_call \
                WHERE tenant_id = {{tenant:UUID}} AND event_id IN (SELECT event_id {facets})) \
             ORDER BY session",
            call_lines = scry_schema::CALL_LINE_TABLE,
        );
        let sessions: Vec<String> = self
            .retry_transient(|| {
                self.client
                    .query(&sql)
                    .param("tenant", tenant.to_string())
                    .param("harness", harness.as_str())
                    .param("account", account)
                    .param("first", first)
                    .param("last", last)
                    .param("reach_seconds", reach.num_seconds())
                    .fetch_all()
            })
            .await?;
        sessions
            .iter()
            .map(|id| {
                id.parse()
                    .map_err(|e| self.invalid(scry_schema::CALL_LINE_TABLE, "session_id", e))
            })
            .collect()
    }

    /// The sessions of `tenant` with a row of either call table whose `event_id` is one of
    /// `calls`, in order. A Claude Code call and its OTel facet share an `event_id` but can name
    /// different sessions, and whether a facet counts as a call depends on its call, so a row that
    /// lands in one session changes the other's call lines.
    pub async fn read_call_sessions(
        &self,
        tenant: TenantId,
        calls: &[EventId],
    ) -> Result<Vec<SessionId>, ClickHouseError> {
        let sql = format!(
            "SELECT DISTINCT lower(hex(session_id)) AS session FROM {} ORDER BY session",
            call_sessions_sql(IDS)
        );
        let ids: Vec<String> = calls.iter().map(ToString::to_string).collect();
        let sessions = self
            .read_chunked_call_sessions(&sql, tenant, &ids, "core_llm_call", |query| query)
            .await?;
        Ok(sessions.into_iter().collect())
    }

    /// The sessions of `tenant` with a `core_tool_call` row whose `event_id` is one of `calls`, in
    /// order. A tool call's end, shell parse, OTel facet, decision and spans can sit in another
    /// session than the call: Claude Code's OTel records name the session that sent them, which
    /// for a subagent's call is its root's, and a subagent call's end can sit in the subagent's
    /// session, so a fact that lands in one session changes the call's session's stored steps.
    pub async fn read_tool_call_sessions(
        &self,
        tenant: TenantId,
        calls: &[EventId],
    ) -> Result<Vec<SessionId>, ClickHouseError> {
        // By `core_tool_call`'s bloom index on `event_id`.
        let sql = format!(
            "SELECT DISTINCT lower(hex(session_id)) AS session FROM core_tool_call \
             WHERE tenant_id = {{tenant:UUID}} AND event_id IN {IDS} ORDER BY session"
        );
        let ids: Vec<String> = calls.iter().map(ToString::to_string).collect();
        let sessions = self
            .read_chunked_call_sessions(&sql, tenant, &ids, "core_tool_call", |query| query)
            .await?;
        Ok(sessions.into_iter().collect())
    }

    /// The sessions of `tenant` whose `core_session` row names one of `roots` as its root and
    /// that hold a call naming one of `turns`, in order: a Claude Code subagent's calls name the
    /// turn of its root session's prompt, so that turn arriving after them changes their call
    /// lines.
    pub async fn read_sessions_naming_turns(
        &self,
        tenant: TenantId,
        roots: impl IntoIterator<Item = SessionId>,
        turns: impl IntoIterator<Item = TurnId>,
    ) -> Result<Vec<SessionId>, ClickHouseError> {
        // `core_llm_call` is read by the sessions under the roots, which lead its key.
        let sql = format!(
            "SELECT DISTINCT lower(hex(session_id)) AS session FROM core_llm_call \
             WHERE tenant_id = {{tenant:UUID}} AND turn_id IN {IDS} \
               AND session_id IN (SELECT event_id FROM core_session \
                 WHERE tenant_id = {{tenant:UUID}} AND root_session_id IN {SESSIONS}) \
             ORDER BY session"
        );
        let roots: Vec<String> = roots.into_iter().map(|root| root.to_string()).collect();
        let turns: Vec<String> = turns.into_iter().map(|turn| turn.to_string()).collect();
        let mut sessions = BTreeSet::new();
        for root_chunk in roots.chunks(IDS_PER_QUERY) {
            let bind = |query: Query| query.param("sessions", root_chunk);
            sessions.extend(
                self.read_chunked_call_sessions(&sql, tenant, &turns, "core_llm_call", bind)
                    .await?,
            );
        }
        Ok(sessions.into_iter().collect())
    }

    /// The sessions, as `table`'s `session_id`, that `sql` returns for `tenant`, with
    /// `ids` bound as `{ids}` in chunks of [`IDS_PER_QUERY`] and `bind`'s parameters on each
    /// query.
    async fn read_chunked_call_sessions(
        &self,
        sql: &str,
        tenant: TenantId,
        ids: &[String],
        table: &'static str,
        bind: impl Fn(Query) -> Query + Sync,
    ) -> Result<BTreeSet<SessionId>, ClickHouseError> {
        let mut sessions = BTreeSet::new();
        for chunk in ids.chunks(IDS_PER_QUERY) {
            let found: Vec<String> = self
                .retry_transient(|| {
                    bind(self.client.query(sql))
                        .param("tenant", tenant.to_string())
                        .param("ids", chunk)
                        .fetch_all()
                })
                .await?;
            for id in found {
                sessions.insert(
                    id.parse()
                        .map_err(|e| self.invalid(table, "session_id", e))?,
                );
            }
        }
        Ok(sessions)
    }

    /// Refuses `tenant` unless it is the tenant the site's readers are pinned to. A read as
    /// either reader names no tenant of its own, so a caller checks this first.
    pub async fn check_reader_tenant(
        &self,
        tenant: TenantId,
    ) -> Result<(), CheckReaderTenantError> {
        let pinned = self
            .reader_tenant
            .get_or_try_init(|| {
                self.reader
                    .query("SELECT getSetting('SQL_scry_tenant')")
                    .fetch_one::<String>()
            })
            .await
            .map_err(|source| CheckReaderTenantError::Read {
                database: self.database().clone(),
                source,
            })?;
        if *pinned == tenant.as_uuid().to_string() {
            Ok(())
        } else {
            Err(CheckReaderTenantError::OtherTenant {
                database: self.database().clone(),
                tenant,
            })
        }
    }

    /// Runs a feature's query as the site's feature reader, which reads only the site's tenant and
    /// no raw table, and decodes each row strictly into `R`. Rows arrive as `JSONEachRow` with
    /// 64-bit integers unquoted and instants in ISO 8601 UTC; a `FixedString` id arrives as its raw
    /// bytes, so a query selects `lower(hex(id))`.
    pub async fn fetch<R: DeserializeOwned>(
        &self,
        query: &CompiledQuery<R>,
    ) -> Result<Vec<R>, ClickHouseQueryError> {
        self.fetch_in(ReaderPool::Shared, query).await
    }

    /// [`Self::fetch`] on a turn of `pool`.
    pub async fn fetch_in<R: DeserializeOwned>(
        &self,
        pool: ReaderPool,
        query: &CompiledQuery<R>,
    ) -> Result<Vec<R>, ClickHouseQueryError> {
        let (rows, _) = self.fetch_read(pool, query).await?;
        Ok(rows)
    }

    /// [`Self::fetch`], with what ClickHouse reported reading; `None` when its answer carried
    /// no summary.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the reader turn is held until the query has run"
    )]
    async fn fetch_read<R: DeserializeOwned>(
        &self,
        pool: ReaderPool,
        query: &CompiledQuery<R>,
    ) -> Result<(Vec<R>, Option<ReadStats>), ClickHouseQueryError> {
        #[expect(
            clippy::disallowed_methods,
            reason = "a dropped turn kills by id, so the id is drawn here, where no caller can share it"
        )]
        let query_id = Uuid::new_v4();
        let turn = self
            .wait_for_reader_turn(pool, query_id)
            .await
            .map_err(|source| ClickHouseQueryError::WaitForTurn {
                database: self.database().clone(),
                source,
            })?;
        let read = async {
            let mut cursor = self
                .feature_query(query)?
                .with_setting("query_id", query_id.to_string())
                .fetch_bytes("JSONEachRow")
                .map_err(|e| self.run_error(query_id, e))?;
            let body = cursor
                .collect()
                .await
                .map_err(|e| self.run_error(query_id, e))?;
            Ok((body, read_stats(&cursor)))
        }
        .await;
        // Dropping the request doesn't stop a read-only query on the server, so a failed read's
        // query is killed before its turn ends.
        if read.is_err()
            && let Err(err) = self.kill(query_id).await
        {
            tracing::debug!(%query_id, error = &err as &dyn Error, "cannot stop a feature query");
        }
        turn.end();
        let (body, read) = read?;
        let rows = self.decoded_rows(&body).collect::<Result<_, _>>()?;
        Ok((rows, read))
    }

    /// Waits for one of `pool`'s turns a feature or reader query runs in, for query `query_id`,
    /// for at most [`READER_TURN_WAIT_MAX`]. A wait that runs out leaves the queue, so its query
    /// never runs.
    pub(crate) async fn wait_for_reader_turn(
        &self,
        pool: ReaderPool,
        query_id: Uuid,
    ) -> Result<ReaderTurn, NoReaderTurnError> {
        let turns = match pool {
            ReaderPool::Shared => &self.reader_queries,
            ReaderPool::Session => &self.session_reader_queries,
        };
        let acquire = Arc::clone(turns).acquire_owned();
        let permit = tokio::time::timeout(READER_TURN_WAIT_MAX, acquire)
            .await
            .map_err(|_elapsed| NoReaderTurnError)?
            .expect("the reader queries' semaphore is never closed");
        Ok(ReaderTurn {
            permit: Some(permit),
            client: self.client.clone(),
            query_id,
        })
    }

    /// [`Self::fetch`] for a metric: its first `rows_max` rows, with what ClickHouse reported
    /// reading, as a monitor's run records it. `query_id` names the query in ClickHouse, so it
    /// must be unique; a query still running at `timeout` is killed.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the reader turn is held until the query has run"
    )]
    pub async fn fetch_metric_answer(
        &self,
        query: &CompiledQuery<MetricRow>,
        rows_max: usize,
        query_id: Uuid,
        timeout: Duration,
    ) -> Result<MetricAnswer, FetchMetricAnswerError> {
        let turn = self
            .wait_for_reader_turn(ReaderPool::Shared, query_id)
            .await
            .map_err(|source| {
                FetchMetricAnswerError::Read(ClickHouseQueryError::WaitForTurn {
                    database: self.database().clone(),
                    source,
                })
            })?;
        let request = self.feature_query(query).and_then(|request| {
            request
                .with_setting("query_id", query_id.to_string())
                .fetch_bytes("JSONEachRow")
                .map_err(|e| self.run_error(query_id, e))
        });
        let mut cursor = match request {
            Ok(cursor) => cursor,
            Err(err) => {
                turn.end();
                return Err(FetchMetricAnswerError::Read(err));
            }
        };
        let Ok(body) = tokio::time::timeout(timeout, cursor.collect()).await else {
            // Dropping the request doesn't stop a read-only query on the server, and an
            // aggregation sends nothing until it ends.
            if let Err(err) = self.kill(query_id).await {
                tracing::debug!(%query_id, error = &err as &dyn Error, "cannot stop a metric query");
            }
            turn.end();
            return Err(FetchMetricAnswerError::TimedOut(timeout));
        };
        if body.is_err()
            && let Err(err) = self.kill(query_id).await
        {
            tracing::debug!(%query_id, error = &err as &dyn Error, "cannot stop a metric query");
        }
        turn.end();
        let body = body.map_err(|e| FetchMetricAnswerError::Read(self.run_error(query_id, e)))?;

        // Compile caps a metric's answer at its page and the next page's first series, so the
        // whole body is read.
        let mut rows = self
            .decoded_rows(&body)
            .take(rows_max.saturating_add(1))
            .collect::<Result<Vec<_>, _>>()
            .map_err(FetchMetricAnswerError::Read)?;
        let is_truncated = rows.len() > rows_max;
        rows.truncate(rows_max);
        let read = read_stats(&cursor);
        Ok(MetricAnswer {
            rows,
            is_truncated,
            read,
        })
    }

    /// `query` with its parameters bound and its range sent, as the site's feature reader.
    fn feature_query<R>(&self, query: &CompiledQuery<R>) -> Result<Query, ClickHouseQueryError> {
        bind_compiled(self.feature.query(query.sql()), query).map_err(|e| {
            ClickHouseQueryError::Bind {
                database: self.database.clone(),
                source: e.into(),
            }
        })
    }

    /// The failure of query `query_id`, which ClickHouse refused or failed, or whose connection
    /// broke.
    fn run_error(&self, query_id: Uuid, source: clickhouse::error::Error) -> ClickHouseQueryError {
        ClickHouseQueryError::Run {
            database: self.database.clone(),
            query_id,
            source,
        }
    }

    /// Each `JSONEachRow` line of `body`, decoded strictly into `R`.
    fn decoded_rows<'a, R: DeserializeOwned>(
        &'a self,
        body: &'a [u8],
    ) -> impl Iterator<Item = Result<R, ClickHouseQueryError>> + 'a {
        body.split(|&byte| byte == b'\n')
            .filter(|line| !line.is_empty())
            .enumerate()
            .map(|(row, line)| {
                serde_json::from_slice(line).map_err(|source| ClickHouseQueryError::Decode {
                    database: self.database.clone(),
                    row,
                    source,
                })
            })
    }

    /// Reads one page of a compiled metric's answer, as [`Self::fetch`] reads a query: the
    /// page's series and the page after it, if any, with what ClickHouse read for it.
    pub async fn fetch_page(
        &self,
        compiled: &CompiledMetric,
    ) -> Result<PageRead, ClickHouseQueryError> {
        let (rows, read) = self.fetch_read(ReaderPool::Shared, &compiled.query).await?;
        Ok(PageRead {
            page: compiled.page(rows),
            read,
        })
    }

    /// The highest `linker_version` per linker in `core_link`, sorted by linker. The server
    /// refuses to start when one exceeds the version it runs, because its own batches would never
    /// be newest.
    pub async fn linker_versions(&self) -> Result<Vec<(LinkerId, u32)>, ClickHouseError> {
        let rows: Vec<(String, u32)> = self
            .client
            .query(
                "SELECT linker, max(linker_version) FROM core_link GROUP BY linker ORDER BY linker",
            )
            .fetch_all()
            .await
            .map_err(|e| self.error(e))?;
        rows.into_iter()
            .map(|(linker, version)| {
                let linker = linker
                    .parse()
                    .map_err(|e| self.invalid("core_link", "linker", e))?;
                Ok((linker, version))
            })
            .collect()
    }

    /// The highest `generation` in `core_link` or stored session facts, 0 when both are empty:
    /// the floor the server hands [`Postgres::raise_generation`](crate::Postgres::raise_generation)
    /// at startup. Facts can have landed before their headers failed, and replace by generation.
    pub async fn max_link_generation(&self) -> Result<u64, ClickHouseError> {
        self.client
            .query(
                "SELECT max(generation) FROM (SELECT max(generation) AS generation FROM core_link \
                 UNION ALL SELECT max(generation) AS generation FROM core_session_fact)",
            )
            .fetch_one()
            .await
            .map_err(|e| self.error(e))
    }

    /// How many rows `table` holds above block `done_hi`, up to `stop_hi` for a backfill cursor,
    /// for lag.
    pub async fn rows_after(
        &self,
        table: SourceTable,
        done_hi: u64,
        stop_hi: Option<u64>,
    ) -> Result<u64, ClickHouseError> {
        let Some(blocks) = done_hi
            .checked_add(1)
            .and_then(|lo| BlockRange::new(lo, stop_hi.unwrap_or(u64::MAX)).ok())
        else {
            return Ok(0);
        };
        let sql = format!("SELECT count() FROM {} WHERE {BLOCK_RANGE}", table.as_str());
        self.client
            .query(&sql)
            .param("lo", blocks.lo())
            .param("hi", blocks.hi())
            .fetch_one()
            .await
            .map_err(|e| self.error(e))
    }

    /// The time of the newest row in `blocks` of `table` per tenant and stream, for freshness, read
    /// from only the parts that overlap `blocks`. A stream with no row in `blocks`, or one that
    /// isn't a valid name, is absent.
    pub async fn read_newest_times(
        &self,
        table: RawTable,
        blocks: BlockRange,
    ) -> Result<BTreeMap<(TenantId, StreamName), DateTime<Utc>>, ClickHouseError> {
        #[derive(Row, Deserialize)]
        struct NewestRow {
            #[serde(with = "clickhouse::serde::uuid")]
            tenant_id: Uuid,
            stream: String,
            #[serde(with = "nanos")]
            newest: DateTime<Utc>,
        }

        let time = raw::time_column(table);
        let sql = format!(
            "SELECT tenant_id, stream, toDateTime64(max({time}), 9, 'UTC') AS newest FROM {table} \
             WHERE {BLOCK_RANGE} GROUP BY tenant_id, stream"
        );
        let rows: Vec<NewestRow> = self
            .retry_transient(|| {
                self.client
                    .query(&sql)
                    .param("lo", blocks.lo())
                    .param("hi", blocks.hi())
                    .fetch_all()
            })
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                let stream = row.stream.parse().ok()?;
                Some(((TenantId::from_uuid(row.tenant_id), stream), row.newest))
            })
            .collect())
    }

    /// Runs `scry_query::relinked_units_query` with its parameters bound. A row whose
    /// `linker` isn't a linker id fails the request.
    pub async fn fetch_relinked(
        &self,
        query: &CompiledQuery<RelinkedCount>,
    ) -> Result<Vec<RelinkedCount>, ClickHouseError> {
        let rows: Vec<(String, u64)> = self
            .compiled(query)?
            .fetch_all()
            .await
            .map_err(|e| self.error(e))?;
        rows.into_iter()
            .map(|(linker, units)| {
                let linker = linker
                    .parse()
                    .map_err(|e| self.invalid("core_link", "linker", e))?;
                Ok(RelinkedCount { linker, units })
            })
            .collect()
    }

    /// Creates the database when it doesn't exist yet.
    pub(crate) async fn create_database(&self) -> Result<(), ClickHouseError> {
        let sql = format!("CREATE DATABASE IF NOT EXISTS {}", self.database);
        self.server
            .query(&sql)
            .execute()
            .await
            .map_err(|e| self.error(e))
    }

    /// Drops `database` and its tables, returning once they are gone, with the site's readers:
    /// their users, profile and row policies. Nothing missing is an error.
    pub async fn drop_database(
        config: &ClickHouseConfig,
        database: &DatabaseName,
    ) -> Result<(), ClickHouseError> {
        let error = |source: clickhouse::error::Error| ClickHouseError {
            database: database.clone(),
            source: source.into(),
        };
        let client = config.client();

        let policies: Vec<(String, String)> = client
            .query(
                "SELECT short_name, table FROM system.row_policies \
                 WHERE database = {database:String} ORDER BY table, short_name",
            )
            .param("database", database.as_str())
            .fetch_all()
            .await
            .map_err(error)?;
        for sql in drop_statements(database, &policies) {
            client.query(&sql).execute().await.map_err(error)?;
        }
        Ok(())
    }

    /// Runs one migration statement in the database, then waits until each mutation it
    /// started is done, however long that takes, so an `ALTER` that runs as a mutation counts only
    /// once it is done. A mutation pending before the statement, such as a purge's, isn't waited
    /// on; one the statement started that fails is an error.
    pub(crate) async fn run_migration_statement(&self, sql: &str) -> Result<(), ClickHouseError> {
        let earlier = self.fetch_pending_mutations().await?;
        for PendingMutation {
            table, mutation_id, ..
        } in &earlier
        {
            tracing::info!(
                table,
                mutation_id,
                "a migration statement doesn't wait on a mutation pending before it"
            );
        }

        // `query_raw` skips the client's `?` binding, which a statement's text may contain.
        self.client
            .query_raw(sql)
            .execute()
            .await
            .map_err(|e| self.error(e))?;
        self.wait_for_mutations_except(&earlier, |_| true).await
    }

    /// Waits until `system.mutations` reports none of the database's mutations pending. A
    /// failing mutation is an error.
    pub async fn wait_for_mutations(&self) -> Result<(), ClickHouseError> {
        self.wait_for_mutations_except(&[], |_| true).await
    }

    /// Waits until no mutation that can remove rows is pending on `table`, or on any table when
    /// `None`, as every lightweight delete must. One that reads a part such a mutation has yet to
    /// rewrite names its rows by their places in it, and ClickHouse (26.3) then hides the rows
    /// that moved up to those places in the rewritten part, which the delete never matched
    /// (`MutateTask.cpp`: `getColumnsForNewDataPart` adds no `_block_offset` to a part written by
    /// an insert). Applying patch parts only marks rows, so it moves none. A failing mutation is
    /// an error. A stalled mutation fails the pass after one minute so the next pass can retry
    /// without leaving a lock held indefinitely.
    pub async fn wait_for_row_removals(
        &self,
        table: Option<PurgedTable>,
    ) -> Result<(), ClickHouseError> {
        let wait = self.wait_for_mutations_except(&[], |pending| {
            table.is_none_or(|table| pending.table == table.as_str())
                && !pending.command.starts_with("(APPLY PATCHES ")
        });
        tokio::time::timeout(ATTEMPT_TIMEOUT, wait)
            .await
            .map_err(|error| self.error(error))?
    }

    /// Waits until `system.mutations` reports none of the database's mutations that `is_awaited`
    /// picks pending besides `earlier`, logging those still pending about once a minute. A failing
    /// one is an error.
    async fn wait_for_mutations_except(
        &self,
        earlier: &[PendingMutation],
        is_awaited: impl Fn(&PendingMutation) -> bool,
    ) -> Result<(), ClickHouseError> {
        let mut polls: u128 = 0;
        loop {
            // A mutation id is unique only within its table.
            let awaited: Vec<PendingMutation> = self
                .fetch_pending_mutations()
                .await?
                .into_iter()
                .filter(|pending| {
                    is_awaited(pending)
                        && !earlier.iter().any(|e| {
                            e.table == pending.table && e.mutation_id == pending.mutation_id
                        })
                })
                .collect();
            if awaited.is_empty() {
                return Ok(());
            }
            if let Some(failed) = awaited
                .iter()
                .find(|pending| !pending.latest_fail_reason.is_empty())
            {
                return Err(self.error(MutationFailedError {
                    table: failed.table.clone(),
                    mutation_id: failed.mutation_id.clone(),
                    reason: failed.latest_fail_reason.as_str().into(),
                }));
            }
            polls += 1;
            if polls.is_multiple_of(MUTATION_POLLS_PER_LOG) {
                for PendingMutation {
                    table,
                    mutation_id,
                    parts_to_do,
                    ..
                } in &awaited
                {
                    tracing::info!(table, mutation_id, parts_to_do, "waiting for a mutation");
                    // ClickHouse runs a table's mutations in order, so an earlier one there,
                    // such as one that keeps failing, holds this one back.
                    for earlier in earlier.iter().filter(|e| e.table == *table) {
                        tracing::info!(
                            table,
                            mutation_id = earlier.mutation_id,
                            latest_fail_reason = earlier.latest_fail_reason,
                            "an earlier mutation on the same table runs first"
                        );
                    }
                }
            }
            tokio::time::sleep(MUTATION_POLL).await;
        }
    }

    /// The database's mutations that `system.mutations` reports pending.
    async fn fetch_pending_mutations(&self) -> Result<Vec<PendingMutation>, ClickHouseError> {
        self.client
            .query(
                "SELECT table, mutation_id, command, parts_to_do, latest_fail_reason \
                 FROM system.mutations \
                 WHERE database = currentDatabase() AND NOT is_done ORDER BY table, mutation_id",
            )
            .fetch_all()
            .await
            .map_err(|e| self.error(e))
    }

    /// Runs one access-management statement (`CREATE USER`, `GRANT`, a row policy) as the
    /// store's user.
    pub(crate) async fn run_access_statement(&self, sql: &str) -> Result<(), ClickHouseError> {
        // `query_raw` skips the client's `?` binding, which a quoted password may contain.
        self.client
            .query_raw(sql)
            .execute()
            .await
            .map_err(|e| self.error(e))
    }

    /// The rows of a catalog query the access setup reads, as the store's user.
    pub(crate) async fn fetch_access_rows<T: RowOwned + RowRead>(
        &self,
        sql: &str,
    ) -> Result<Vec<T>, ClickHouseError> {
        self.client
            .query(sql)
            .fetch_all()
            .await
            .map_err(|e| self.error(e))
    }

    /// Drops the client's cached table schemas, which a migration may have changed.
    pub(crate) async fn clear_cached_metadata(&self) {
        self.client.clear_cached_metadata().await;
        self.core.clear_cached_metadata().await;
    }

    /// The `core_session` rows of `sessions`, in block order within each chunk of
    /// [`IDS_PER_QUERY`] ids.
    async fn read_sessions(
        &self,
        tenant: TenantId,
        sessions: &[SessionId],
    ) -> Result<Vec<CoreRow>, ClickHouseError> {
        let ids: Vec<String> = sessions.iter().map(ToString::to_string).collect();
        let sql = format!(
            "SELECT ?fields FROM core_session WHERE tenant_id = {{tenant:UUID}} AND event_id IN {IDS} \
             ORDER BY _block_number, _block_offset"
        );
        let mut rows = Vec::new();
        for chunk in ids.chunks(IDS_PER_QUERY) {
            let bind = |query: Query| {
                query
                    .param("tenant", tenant.to_string())
                    .param("ids", chunk)
            };
            rows.extend(self.read_table(CoreTable::Session, bind, &sql).await?);
        }
        Ok(rows)
    }

    async fn read_rows<T>(
        &self,
        bind: impl FnOnce(Query) -> Query,
        sql: &str,
    ) -> Result<Vec<CoreRow>, ClickHouseError>
    where
        T: RowOwned + RowRead + Into<CoreRow>,
    {
        let rows: Vec<T> = bind(self.core.query(sql))
            .fetch_all()
            .await
            .map_err(|e| self.error(e))?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    /// One synchronous insert of `rows` into `table` under `token`, landing as one block per
    /// partition whatever the server or a profile sets.
    pub(crate) async fn insert<T: RowOwned + RowWrite + Sync>(
        &self,
        client: &Client,
        table: &str,
        rows: &[T],
        token: &str,
    ) -> Result<(), ClickHouseError> {
        let block_rows = rows.len().to_string();
        // ClickHouse 26.3 turns async inserts on by default, and an async flush can merge
        // inserts, so a token would no longer name one block. ClickHouse scopes a token to its
        // partition and suffixes it by block index within one, so a partition split in two could
        // land its first block, and a rerun's remaining rows would reuse that block's token and be
        // dropped; a link batch's header and links must also share one `_block_number`. So the
        // maximum block limits are raised to the batch, and the minimums, which also end a block
        // once both are reached, are turned off.
        let settings = [
            ("insert_deduplication_token", token),
            // shortcut: ClickHouse 26.3 refuses a retry its token drops when the input was parsed
            // into a tuple's Sparse subcolumns, as the table's parts store them (ClickHouse issue
            // #112018), so the input is parsed dense; parts are still written Sparse. Remove once
            // the pinned ClickHouse has ClickHouse PRs #111103 and #111191.
            ("enable_parsing_to_custom_serialization", "0"),
            ("async_insert", "0"),
            ("max_insert_block_size", block_rows.as_str()),
            ("max_insert_block_size_bytes", "0"),
            ("min_insert_block_size_rows", "0"),
            ("min_insert_block_size_bytes", "0"),
        ];
        // A refused insert can't be resumed, so a retry sends it whole; the token drops a repeat.
        self.retry_transient(|| async {
            let mut insert = client.insert::<T>(table).await?;
            for (name, value) in settings {
                insert = insert.with_setting(name, value);
            }
            for row in rows {
                insert.write(row).await?;
            }
            insert.end().await
        })
        .await
    }

    fn compiled<R>(&self, query: &CompiledQuery<R>) -> Result<Query, ClickHouseError> {
        bind_compiled(self.client.query(query.sql()), query).map_err(|e| self.error(e))
    }

    pub(crate) fn bind(&self, query: Query, params: &[Param]) -> Result<Query, ClickHouseError> {
        bind(query, params).map_err(|e| self.error(e))
    }

    /// `instant` as the `Int64` nanoseconds since the epoch that the parameter `name` binds. A
    /// normalizer takes times from its input, which may lie outside what that holds.
    pub(crate) fn instant_ns(
        &self,
        name: &str,
        instant: DateTime<Utc>,
    ) -> Result<i64, ClickHouseError> {
        instant_ns(name, instant).map_err(|e| self.error(e))
    }

    /// Runs `request`, and again while ClickHouse refuses it with a transient code, at most
    /// [`TRANSIENT_RETRIES`] more times. An attempt that takes [`ATTEMPT_TIMEOUT`] fails with
    /// `TimedOut`, which isn't retried, so the whole request takes at most one timeout per
    /// attempt plus the waits. Only for a request that is safe to repeat: a read, or an insert
    /// under its token.
    pub(crate) async fn retry_transient<T, F>(
        &self,
        mut request: impl FnMut() -> F,
    ) -> Result<T, ClickHouseError>
    where
        F: Future<Output = clickhouse::error::Result<T>>,
    {
        let backoff = ExponentialBuilder::default()
            .with_min_delay(TRANSIENT_FIRST_WAIT)
            .with_max_times(TRANSIENT_RETRIES)
            .with_jitter();
        let mut attempt = 0;
        (|| {
            let timed = tokio::time::timeout(ATTEMPT_TIMEOUT, request());
            async {
                timed
                    .await
                    .unwrap_or(Err(clickhouse::error::Error::TimedOut))
            }
        })
        .retry(backoff)
        .when(is_transient)
        // Never the message, which can quote the query.
        .notify(|error, wait| {
            attempt += 1;
            let code = refusal_code(error);
            tracing::debug!(
                code,
                attempt,
                ?wait,
                "ClickHouse refused a request; retrying"
            );
        })
        .await
        .map_err(|e| self.error(e))
    }

    pub(crate) fn error(&self, source: impl Into<Box<dyn Error + Send + Sync>>) -> ClickHouseError {
        ClickHouseError {
            database: self.database.clone(),
            source: source.into(),
        }
    }

    /// Stops query `query_id` and waits until it has stopped, or for at most [`KILL_TIMEOUT`].
    pub(crate) async fn kill(&self, query_id: Uuid) -> Result<(), clickhouse::error::Error> {
        kill_query(&self.client, query_id).await
    }

    pub(crate) fn invalid(
        &self,
        table: &'static str,
        column: &'static str,
        source: impl Into<Box<dyn Error + Send + Sync>>,
    ) -> ClickHouseError {
        self.error(InvalidStoredValueError::new(table, column, source))
    }
}

/// `query`, a consumer's `INSERT … SELECT` of sessions, under `token`: one thread and the rule's
/// order make the blocks, and so the token's suffixes, the same on a rerun (`insert`'s reason).
fn session_insert(query: Query, token: &str) -> Query {
    query
        .with_setting("insert_deduplication_token", token)
        .with_setting("async_insert", "0")
        .with_setting("max_threads", "1")
        .with_setting("max_insert_threads", "1")
        .with_setting("min_insert_block_size_rows", "0")
        .with_setting("min_insert_block_size_bytes", "0")
}

/// Each core table's `CoreTable` and `CoreRow` variant and its row struct: the one list the
/// per-table dispatch and each row struct's `CoreRow` conversion are built from, so a new table
/// fails to compile until it is added here.
macro_rules! per_core_table {
    ($($table:ident => $row:ident),* $(,)?) => {
        /// One core table's rows as its row struct, ready for one insert.
        enum CoreBatch {
            $($table(Vec<rows::$row>),)*
        }

        /// An upper estimate of `row`'s `RowBinary` size as its row struct.
        fn estimated_core_row_bytes(row: &CoreRow) -> Result<usize, serde_json::Error> {
            let stored = match row {
                $(CoreRow::$table(row) => serde_json::to_value(rows::$row::from(&**row))?,)*
            };
            Ok(estimated_row_binary_bytes(&stored))
        }

        impl From<&TableRows> for CoreBatch {
            /// The row structs of `rows`, which hold one table's rows.
            fn from(rows: &TableRows) -> Self {
                match rows.table() {
                    $(CoreTable::$table => Self::$table(
                        rows.rows()
                            .iter()
                            .map(|row| {
                                // The match on the table above is the exhaustive one.
                                let CoreRow::$table(row) = row else {
                                    unreachable!("TableRows holds one table's rows");
                                };
                                (&**row).into()
                            })
                            .collect(),
                    ),)*
                }
            }
        }

        impl ClickHouse {
            /// Inserts `batch` into `table` under `token`.
            async fn insert_batch(
                &self,
                batch: CoreBatch,
                table: &str,
                token: &str,
            ) -> Result<(), ClickHouseError> {
                match batch {
                    $(CoreBatch::$table(rows) => self.insert(&self.core, table, &rows, token).await,)*
                }
            }

            /// Reads `table`'s rows that `sql` selects (its `?fields` expand to the table's
            /// columns), with `bind` setting its parameters.
            async fn read_table(
                &self,
                table: CoreTable,
                bind: impl FnOnce(Query) -> Query,
                sql: &str,
            ) -> Result<Vec<CoreRow>, ClickHouseError> {
                match table {
                    $(CoreTable::$table => self.read_rows::<rows::$row>(bind, sql).await,)*
                }
            }
        }

        $(
            impl From<rows::$row> for CoreRow {
                fn from(row: rows::$row) -> Self {
                    Self::$table(Box::new(row.into()))
                }
            }
        )*
    };
}

per_core_table! {
    Session => Session,
    SessionEnd => SessionEnd,
    Turn => Turn,
    TurnEnd => TurnEnd,
    LlmCall => LlmCall,
    LlmCallOtel => LlmCallOtel,
    AntigravityGeneration => AntigravityGeneration,
    ClaudeCodeLlmCallEnd => ClaudeCodeLlmCallEnd,
    ClaudeCodeLlmCallIteration => ClaudeCodeLlmCallIteration,
    ClaudeCodeApiRequest => ClaudeCodeApiRequest,
    ContentClaudeCodeRequests => ContentClaudeCodeRequest,
    ClaudeCodeRequestPart => ClaudeCodeRequestPart,
    ContentClaudeCodeRequestParts => ContentClaudeCodeRequestPart,
    ClaudeCodeModelFallback => ClaudeCodeModelFallback,
    ClaudeCodeSpan => ClaudeCodeSpan,
    CodexLlmCallSpan => CodexLlmCallSpan,
    CodexTurnCost => CodexTurnCost,
    CodexToolCallCell => CodexToolCallCell,
    CodexToolCallItem => CodexToolCallItem,
    SessionBilling => SessionBilling,
    SessionOrchestrator => SessionOrchestrator,
    SessionHook => SessionHook,
    SessionEvent => SessionEvent,
    Message => Message,
    ContentMessages => ContentMessage,
    ToolCall => ToolCall,
    ToolCallEnd => ToolCallEnd,
    ToolCallDecision => ToolCallDecision,
    ToolCallOtel => ToolCallOtel,
    ToolCallShell => ToolCallShell,
    ContentToolIo => ContentToolIo,
    ContentToolResults => ContentToolResult,
    Wait => Wait,
    WaitEnd => WaitEnd,
    HookRun => HookRun,
    ClaudeCodeHookEventRun => ClaudeCodeHookEventRun,
    ClaudeCodeToolHook => ClaudeCodeToolHook,
    CodexToolHook => CodexToolHook,
    Compaction => Compaction,
    Error => CoreError,
    ContentErrors => ContentError,
    ContentExtraFields => ContentExtraField,
    CallCopy => CallCopy,
    UncountedRecord => UncountedRecord,
    QuotaSample => QuotaSample,
    ScryMetric => ScryMetric,
    Host => Host,
    SessionMetric => SessionMetric,
    Artifact => CoreArtifact,
}

/// The column that names the turn of a core table's rows, as `CoreRow::turn_id` reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TurnColumn {
    /// `event_id`: the row is the turn.
    EventId,
    /// `turn_id`.
    TurnId,
}

impl TurnColumn {
    /// The column that names the turn of a `table` row; `None` for a table whose rows name no
    /// turn.
    pub(crate) const fn of(table: CoreTable) -> Option<Self> {
        match table {
            // Content, quota, shell, artifact, Claude Code attempt and span rows belong to a
            // session but to no turn, and scry's own metric points and host names to neither.
            CoreTable::Session
            | CoreTable::SessionEnd
            | CoreTable::SessionBilling
            | CoreTable::SessionOrchestrator
            | CoreTable::SessionHook
            | CoreTable::ContentMessages
            | CoreTable::ClaudeCodeApiRequest
            | CoreTable::ContentClaudeCodeRequests
            | CoreTable::ClaudeCodeRequestPart
            | CoreTable::ContentClaudeCodeRequestParts
            | CoreTable::ClaudeCodeSpan
            | CoreTable::ContentToolIo
            | CoreTable::AntigravityGeneration
            | CoreTable::ContentToolResults
            | CoreTable::ContentErrors
            | CoreTable::ContentExtraFields
            | CoreTable::CallCopy
            | CoreTable::UncountedRecord
            | CoreTable::ToolCallShell
            | CoreTable::QuotaSample
            | CoreTable::ScryMetric
            | CoreTable::Host
            | CoreTable::SessionMetric
            | CoreTable::Artifact => None,
            CoreTable::Turn => Some(Self::EventId),
            CoreTable::TurnEnd
            | CoreTable::LlmCall
            | CoreTable::LlmCallOtel
            | CoreTable::ClaudeCodeLlmCallEnd
            | CoreTable::ClaudeCodeLlmCallIteration
            | CoreTable::ClaudeCodeModelFallback
            | CoreTable::CodexLlmCallSpan
            | CoreTable::CodexTurnCost
            | CoreTable::CodexToolCallCell
            | CoreTable::CodexToolCallItem
            | CoreTable::SessionEvent
            | CoreTable::Message
            | CoreTable::ToolCall
            | CoreTable::ToolCallEnd
            | CoreTable::ToolCallDecision
            | CoreTable::ToolCallOtel
            | CoreTable::Wait
            | CoreTable::WaitEnd
            | CoreTable::HookRun
            | CoreTable::ClaudeCodeHookEventRun
            | CoreTable::ClaudeCodeToolHook
            | CoreTable::CodexToolHook
            | CoreTable::Compaction
            | CoreTable::Error => Some(Self::TurnId),
        }
    }

    /// The column's name.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::EventId => "event_id",
            Self::TurnId => "turn_id",
        }
    }
}

/// The Codex spans in the traces of turn `{turn:String}`'s spans, whatever session they name.
const CODEX_TURN_TRACES: &str = "trace_id IN (SELECT trace_id FROM core_codex_llm_call_span \
    WHERE tenant_id = {tenant:UUID} AND turn_id = toFixedString(unhex({turn:String}), 16))";

/// The condition that selects `unit`'s rows of `table`, with `{tenant:UUID}`, `{session:String}`
/// and, for a turn, `{turn:String}` as hex ids; `None` when the table has no rows of a turn.
/// Which rows belong to a unit follows `CoreRow::session_id` and `CoreRow::turn_id`, except
/// Codex spans, which follow their trace.
fn unit_filter(table: CoreTable, unit: Unit) -> Option<String> {
    const SESSION: &str = "session_id = toFixedString(unhex({session:String}), 16)";
    match (table, unit) {
        // Only `codex.sampling` names its session, so a unit takes every span in the traces of the
        // rows that name it.
        (CoreTable::CodexLlmCallSpan, Unit::Session(_)) => Some(
            "trace_id IN (SELECT trace_id FROM core_codex_llm_call_span \
             WHERE tenant_id = {tenant:UUID} \
             AND session_id = toFixedString(unhex({session:String}), 16))"
                .to_owned(),
        ),
        (_, Unit::Session(_)) => Some(
            match table.session_column() {
                // A session and its facets carry the session's own id.
                SessionColumn::EventId => "event_id = toFixedString(unhex({session:String}), 16)",
                SessionColumn::SessionId | SessionColumn::NullableSessionId => SESSION,
            }
            .to_owned(),
        ),
        (_, Unit::Turn { .. }) => turn_filter(table, SESSION),
    }
}

/// The condition that selects turn `{turn:String}`'s rows of `table` in the sessions
/// `sessions`, a condition on `session_id`, keeps; `None` when the table has no rows of a turn.
fn turn_filter(table: CoreTable, sessions: &str) -> Option<String> {
    match (table, TurnColumn::of(table)) {
        // A turn's Codex spans follow their trace, whatever session names them.
        (CoreTable::CodexLlmCallSpan, _) => Some(CODEX_TURN_TRACES.to_owned()),
        (_, None) => None,
        (_, Some(TurnColumn::EventId)) => Some(format!(
            "{sessions} AND event_id = toFixedString(unhex({{turn:String}}), 16)"
        )),
        (_, Some(TurnColumn::TurnId)) => Some(format!(
            "{sessions} AND turn_id = toFixedString(unhex({{turn:String}}), 16)"
        )),
    }
}

/// `name` as a quoted ClickHouse identifier, for the statements that can't bind one.
pub(crate) fn identifier(name: &str) -> String {
    format!("`{}`", name.replace('\\', "\\\\").replace('`', "\\`"))
}

/// `text` as a quoted ClickHouse string literal, for the statements that can't bind a value:
/// access management and a dictionary's source.
pub(crate) fn literal(text: &str) -> String {
    format!("'{}'", escaped(text))
}

/// `text` escaped for inside a ClickHouse string literal's quotes.
pub(crate) fn escaped(text: &str) -> String {
    text.replace('\\', "\\\\").replace('\'', "\\'")
}

/// Binds each parameter by the type its placeholder declares (`scry_query::ParamValue`).
pub(crate) fn bind(query: Query, params: &[Param]) -> Result<Query, InstantOutOfRangeError> {
    params
        .iter()
        .try_fold(query, |query, Param { name, value }| {
            Ok(match value {
                ParamValue::Tenant(tenant) => query.param(name, tenant.to_string()),
                ParamValue::Instant(instant) => query.param(name, instant_ns(name, *instant)?),
                ParamValue::UInt32(value) => query.param(name, value),
                ParamValue::UInt64(value) => query.param(name, value),
                ParamValue::Int64(value) => query.param(name, value),
                ParamValue::Bool(value) => query.param(name, value),
                ParamValue::Text(text) => query.param(name, text),
                ParamValue::TextList(texts) => query.param(name, &**texts),
            })
        })
}

/// `query` with `compiled`'s parameters bound, and its range, when it has one, sent as the
/// range settings ([`with_range_settings`]).
fn bind_compiled<R>(
    query: Query,
    compiled: &CompiledQuery<R>,
) -> Result<Query, InstantOutOfRangeError> {
    let query = bind(query, compiled.params())?;
    Ok(match compiled.range() {
        Some(range) => with_range_settings(query, range),
        None => query,
    })
}

/// `query` with `range` sent as the settings `SQL_scry_from` and `SQL_scry_to`, in nanoseconds
/// since the epoch, which views and records read.
pub(crate) fn with_range_settings(query: Query, range: TimeRange) -> Query {
    query
        .with_setting("SQL_scry_from", range.start_ns().to_string())
        .with_setting("SQL_scry_to", range.end_ns().to_string())
}

/// `instant` as the `Int64` nanoseconds since the epoch that the parameter `name` binds.
fn instant_ns(name: &str, instant: DateTime<Utc>) -> Result<i64, InstantOutOfRangeError> {
    instant
        .timestamp_nanos_opt()
        .ok_or_else(|| InstantOutOfRangeError { name: name.into() })
}

/// The statements that drop `database` with its readers and its row `policies`, each a
/// (name, table) pair. The users go before the policies, so a drop cut short leaves policies
/// without users, never users who can read every tenant's rows; the database goes last.
fn drop_statements(database: &DatabaseName, policies: &[(String, String)]) -> Vec<String> {
    let reader = database.reader_user();
    let feature = database.feature_user();
    let users = [
        format!("DROP USER IF EXISTS {reader}, {feature}"),
        format!("DROP SETTINGS PROFILE IF EXISTS {reader}"),
    ];
    let policy_drops = policies.iter().map(|(name, table)| {
        format!(
            "DROP ROW POLICY IF EXISTS {} ON {database}.{}",
            identifier(name),
            identifier(table)
        )
    });
    users
        .into_iter()
        .chain(policy_drops)
        .chain([format!("DROP DATABASE IF EXISTS {database} SYNC")])
        .collect()
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    use chrono::{TimeDelta, TimeZone};
    use scry_schema::EventId;

    use super::*;
    use crate::server::purge::PurgeReach;
    use crate::{Password, Target, test_util};

    #[test]
    fn covered_blocks_give_each_head_the_blocks_above_them_and_start_over_on_a_new_table() {
        /// How a read of the uncovered blocks ends.
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Read {
            Succeeds,
            Fails,
        }
        let (table, recreated) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let head = |uuid, block_max| TableHead {
            uuid,
            block_min: None,
            block_max,
        };
        let range = |lo, hi| BlockRange::new(lo, hi).expect("a range");
        // One cache covers after a read and keeps what it read; this read of blocks 8 to 9 fails.
        let mut covered = CoveredBlocks::<Vec<u64>>::new(table);
        let mut read = |head: TableHead, read: Read| {
            let blocks = covered.uncovered(head)?;
            if read == Read::Succeeds {
                covered.cover(blocks, |known| known.push(blocks.hi()));
            }
            Some(blocks)
        };
        assert_eq!(
            read(head(table, Some(7)), Read::Succeeds),
            Some(range(1, 7))
        );
        assert_eq!(read(head(table, None), Read::Succeeds), None);
        assert_eq!(read(head(table, Some(9)), Read::Fails), Some(range(8, 9)));
        assert_eq!(
            read(head(table, Some(9)), Read::Succeeds),
            Some(range(8, 9))
        );
        assert_eq!(
            read(head(recreated, Some(2)), Read::Succeeds),
            Some(range(1, 2))
        );
        assert_eq!(covered.known(), &[2]);
        assert!(covered.covers(recreated, range(1, 2)));
        assert!(!covered.covers(table, range(1, 2)));
        assert!(!covered.covers(recreated, range(2, 3)));

        // One that starts at the head covers before it reads, so the failed window is gone.
        let mut covered = CoveredBlocks::<()>::at(head(table, Some(7)));
        let mut read = |head: TableHead| {
            let blocks = covered.uncovered(head)?;
            covered.cover(blocks, |()| {});
            Some(blocks)
        };
        assert_eq!(read(head(table, Some(9))), Some(range(8, 9)));
        assert_eq!(read(head(table, Some(9))), None);
        assert_eq!(read(head(recreated, Some(2))), Some(range(1, 2)));
    }

    #[test]
    fn a_shell_row_belongs_to_its_session_and_no_turn() {
        let session = SessionId::from_bytes([1; 16]);
        let turn = scry_schema::TurnId::from_bytes([2; 16]);
        assert_eq!(
            unit_filter(CoreTable::ToolCallShell, Unit::Turn { session, turn }),
            None
        );
        assert!(
            unit_filter(CoreTable::ToolCallShell, Unit::Session(session))
                .is_some_and(|filter| filter.contains("session_id"))
        );
    }

    // A session-first table's check reads only its sessions' granules, and looks for a row of
    // no session among the null sessions (`session_id IS NULL`); a row of a table that doesn't sort
    // by session is checked by its id alone.
    #[test]
    fn a_check_filters_by_session_only_for_rows_of_a_session_in_a_session_first_table() {
        let filters = |target: CoreTarget<'_>, table, session_set| {
            target
                .existing_sql(table, session_set, None)
                .matches(&format!("session_id IN {SESSIONS}"))
                .count()
        };
        let scope = ReplayScope::Sessions {
            tenant_id: TenantId::from_uuid(Uuid::nil()),
            session_ids: Box::new([SessionId::from_bytes([1; 16])]),
            streams: Box::new([]),
        };
        for table in [CoreTable::ContentExtraFields, CoreTable::Message] {
            assert_eq!(
                filters(CoreTarget::Core, table, SessionSet::In(SESSIONS)),
                1
            );
            assert_eq!(
                filters(CoreTarget::Staging(&scope), table, SessionSet::In(SESSIONS)),
                1
            );
            assert_eq!(filters(CoreTarget::Core, table, SessionSet::Null), 0);
            // A row of no session is looked for among the null sessions alone.
            assert!(
                CoreTarget::Core
                    .existing_sql(table, SessionSet::Null, None)
                    .contains("session_id IS NULL")
            );
        }
        for table in [
            CoreTable::Session,
            CoreTable::CodexLlmCallSpan,
            CoreTable::QuotaSample,
        ] {
            assert_eq!(
                filters(CoreTarget::Core, table, SessionSet::In(SESSIONS)),
                0
            );
            assert!(
                !CoreTarget::Core
                    .existing_sql(table, SessionSet::Null, None)
                    .contains("session_id")
            );
        }
    }

    // The core table outside the scope is read only for a block step, a harness's or a connector's;
    // a batch of sessions checks staging alone.
    #[test]
    fn a_sessions_scope_checks_staging_alone_and_a_block_scope_also_the_core_table_outside_it() {
        let tenant_id = TenantId::from_uuid(Uuid::nil());
        let sessions = ReplayScope::Sessions {
            tenant_id,
            session_ids: Box::new([SessionId::from_bytes([1; 16])]),
            streams: Box::new([]),
        };
        let sessionless = ReplayScope::Sessionless {
            tenant_id,
            streams: Box::new([]),
            raw_table: RawTable::Logs,
            blocks: Box::new([1]),
        };
        let connector_blocks = ReplayScope::ConnectorBlocks {
            tenant_id,
            streams: Box::new([]),
            raw_table: RawTable::Logs,
            blocks: Box::new([1]),
            purge_reach: PurgeReach::default(),
        };
        // Whether the check reads the core table, and whether it reads its staging copy.
        let reads = |scope, table: CoreTable| {
            let sql = CoreTarget::Staging(scope).existing_sql(table, SessionSet::Null, None);
            (
                sql.contains(&format!("FROM {table} ")),
                sql.contains(&format!("FROM {} ", staging_table(table))),
            )
        };
        for table in [CoreTable::ContentExtraFields, CoreTable::QuotaSample] {
            assert_eq!(reads(&sessions, table), (false, true));
            assert_eq!(reads(&sessionless, table), (true, true));
            assert_eq!(reads(&connector_blocks, table), (true, true));
        }
    }

    #[test]
    fn only_scry_points_check_by_metric_and_time_in_both_replay_tables() {
        let scope = ReplayScope::ConnectorBlocks {
            tenant_id: TenantId::from_uuid(Uuid::nil()),
            streams: Box::new([]),
            raw_table: RawTable::MetricsGauge,
            blocks: Box::new([1]),
            purge_reach: PurgeReach::default(),
        };
        for (target, reads) in [(CoreTarget::Core, 1), (CoreTarget::Staging(&scope), 2)] {
            let window = MetricWindow {
                metrics: BTreeSet::from(["queue.size"]),
                first_ns: 1,
                last_ns: 2,
            };
            let sql = target.existing_sql(CoreTable::ScryMetric, SessionSet::Null, Some(&window));
            for predicate in ["metric IN", "ts BETWEEN", "event_id IN"] {
                assert_eq!(sql.matches(predicate).count(), reads, "{sql}");
            }
            let calls = target.existing_sql(CoreTable::LlmCall, SessionSet::In(SESSIONS), None);
            assert!(!calls.contains("ts BETWEEN"), "{calls}");
        }
    }

    // A range's counts are checked within the sort key's prefix: the normalizers that counted, of
    // any version, since a harness's scan counts for each of its normalizers under one plan, its
    // raw table, and first blocks within the range, since a row counts one session's records, or
    // one block's that name none, and starts at the first block of its records.
    #[test]
    fn a_range_count_check_filters_by_its_range() {
        let condition = stored_condition(KeyPrefix::Range, IDS);
        assert!(!condition.contains("normalizer_version"), "{condition}");
        for column in [
            "normalizer IN {normalizers:Array(String)}",
            "raw_table = {raw_table:String}",
            "block_first BETWEEN {block_first:UInt64} AND {block_last:UInt64}",
        ] {
            assert!(condition.contains(column), "{condition}");
        }
    }

    #[test]
    fn a_batch_holds_one_tenants_ids_of_sessions_or_of_none_up_to_the_cap() {
        let tenant = |n: u128| TenantId::from_uuid(Uuid::from_u128(n));
        let session = |n: u8| Some(SessionId::from_bytes([n; 16]));
        let id = |n: usize| EventId::from_bytes(u128::try_from(n).expect("fits").to_be_bytes());
        let mut candidates: Vec<_> = (0..=IDS_PER_QUERY)
            .map(|n| (tenant(1), session(1), id(n)))
            .collect();
        candidates.extend([
            (tenant(1), session(2), id(5000)),
            (tenant(1), None, id(5001)),
            (tenant(1), None, id(5002)),
            (tenant(2), session(1), id(5003)),
        ]);
        let shapes: Vec<(TenantId, Option<usize>, usize)> = id_batches(candidates)
            .into_iter()
            .map(|batch| {
                (
                    batch.tenant,
                    batch.sessions.map(|s| s.len()),
                    batch.ids.len(),
                )
            })
            .collect();
        assert_eq!(
            shapes,
            [
                (tenant(1), None, 2),
                (tenant(1), Some(1), IDS_PER_QUERY),
                (tenant(1), Some(2), 2),
                (tenant(2), Some(1), 1),
            ]
        );
    }

    /// A message of `tenant`'s session `session` whose text is `text`, with event id `id`.
    fn content_message(tenant: TenantId, session: SessionId, id: u8, text: &str) -> CoreRow {
        CoreRow::ContentMessages(Box::new(scry_schema::ContentMessageRow {
            header: test_util::header(
                tenant,
                EventId::from_bytes([id; 16]),
                "synthetic.transcript",
            ),
            session_id: session,
            blocks: "[]".into(),
            text: text.into(),
            secrets: Box::default(),
        }))
    }

    #[test]
    fn chunks_stay_within_the_budget_in_input_order_and_keep_an_oversized_row_alone() {
        let (tenant, session) = (
            TenantId::from_uuid(Uuid::from_u128(1)),
            SessionId::from_bytes([1; 16]),
        );
        let row = |id, bytes| content_message(tenant, session, id, &"x".repeat(bytes));
        let rows = TableRows::group([row(1, 10), row(2, 10), row(3, 4000), row(4, 10)]).remove(0);
        let budget = estimated_core_row_bytes(&rows.rows()[0]).expect("size") * 2;
        let chunks = chunks_within(rows.clone(), budget).expect("chunks");
        let chunk_rows: Vec<&[CoreRow]> = chunks.iter().map(TableRows::rows).collect();
        assert_eq!(
            chunk_rows.iter().map(|rows| rows.len()).collect::<Vec<_>>(),
            [2, 1, 1]
        );
        assert_eq!(chunk_rows.concat(), rows.rows());
        for chunk in chunk_rows {
            let bytes: usize = chunk
                .iter()
                .map(|row| estimated_core_row_bytes(row).expect("size"))
                .sum();
            assert!(bytes <= budget || chunk.len() == 1);
        }
    }

    #[test]
    fn estimates_strings_scalars_arrays_and_map_keys_toward_the_row_size() {
        // Strings are their length plus 10, scalars 16, arrays 10 plus their values, and objects
        // 10 plus each key's length, 10 and its value.
        let cases = [
            (
                serde_json::json!({"k": ["ab", 1]}),
                10 + (1 + 10 + (10 + 12 + 16)),
            ),
            (
                serde_json::json!({"a".repeat(4096): "b"}),
                10 + (4096 + 10 + 11),
            ),
            (serde_json::json!([null, true]), 10 + 16 + 16),
        ];
        for (value, bytes) in cases {
            assert_eq!(estimated_row_binary_bytes(&value), bytes, "{value}");
        }
    }

    // Every core table also deduplicates by content, so only a retry whose bytes differ shows the
    // token at work. The existence check would drop a retry's rows, so this inserts chunks
    // directly.
    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_retry_under_the_plans_token_stores_one_block_however_its_rows_are_ordered() {
        let test_util::TestStores {
            clickhouse: ch,
            postgres: pg,
        } = test_util::TestStores::migrated_for(&[crate::core_migrations()]).await;
        let tenant = TenantId::from_uuid(Uuid::from_u128(test_util::random()));
        let session = SessionId::from_bytes(test_util::random().to_be_bytes());
        let (a, b) = (
            content_message(tenant, session, 1, "a"),
            content_message(tenant, session, 2, "b"),
        );
        let group = |rows: [CoreRow; 2]| TableRows::group(rows).remove(0);
        let (rows, reordered) = (group([a.clone(), b.clone()]), group([b, a]));
        let uuid = test_util::head(&ch, SourceTable::Raw(RawTable::Logs))
            .await
            .uuid;
        let plan = || test_util::plan_cursor(&pg, test_util::scan_key(), uuid, 1);
        let stored_count = || async {
            ch.read_unit(
                tenant,
                Unit::Session(session),
                &[CoreTable::ContentMessages],
            )
            .await
            .expect("reads")
            .len()
        };

        let first = plan().await;
        let token = first.dedup_token(rows.table(), 0);
        ch.insert_chunk(&rows, &token, CoreTarget::Core)
            .await
            .expect("inserts");
        ch.insert_chunk(&reordered, &token, CoreTarget::Core)
            .await
            .expect("a retry inserts nothing");
        assert_eq!(stored_count().await, 2);

        // The same bytes under another plan's token are another block.
        let other = plan().await;
        ch.insert_chunk(&rows, &other.dedup_token(rows.table(), 0), CoreTarget::Core)
            .await
            .expect("inserts");
        assert_eq!(stored_count().await, 4);
    }

    // Each core table is partitioned by the month of `ts`, and ClickHouse refuses an insert that
    // touches more partitions than `max_partitions_per_insert_block`, 100 by default.
    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_chunk_over_more_months_than_the_partition_limit_lands_once_under_a_retry() {
        const MONTHS: u8 = 120;
        let test_util::TestStores {
            clickhouse: ch,
            postgres: pg,
        } = test_util::TestStores::migrated(
            test_util::test_database(),
            &[crate::core_migrations()],
        )
        .await;
        let tenant = TenantId::from_uuid(Uuid::from_u128(test_util::random()));
        let session = SessionId::from_bytes(test_util::random().to_be_bytes());
        let first_month = Utc
            .with_ymd_and_hms(2000, 1, 15, 0, 0, 0)
            .single()
            .expect("a valid time");
        // One message a month, all with `text`; a retry's messages differ only in `text`, so only
        // the token, not the content's hash, can drop them.
        let messages = |text: &str| {
            TableRows::group((0..MONTHS).map(|month| {
                let mut header = test_util::header(
                    tenant,
                    EventId::from_bytes([month; 16]),
                    "synthetic.transcript",
                );
                header.ts = first_month
                    .checked_add_months(chrono::Months::new(month.into()))
                    .expect("a valid time");
                CoreRow::ContentMessages(Box::new(scry_schema::ContentMessageRow {
                    header,
                    session_id: session,
                    blocks: "[]".into(),
                    text: text.into(),
                    secrets: Box::default(),
                }))
            }))
            .remove(0)
        };
        let uuid = test_util::head(&ch, SourceTable::Raw(RawTable::Logs))
            .await
            .uuid;
        let plan = test_util::plan_cursor(&pg, test_util::scan_key(), uuid, 1).await;
        let token = plan.dedup_token(CoreTable::ContentMessages, 0);
        let stored_texts = || async {
            ch.read_unit(
                tenant,
                Unit::Session(session),
                &[CoreTable::ContentMessages],
            )
            .await
            .expect("reads")
            .into_iter()
            .map(|row| match row {
                CoreRow::ContentMessages(message) => message.text,
                other => panic!("not a message: {other:?}"),
            })
            .collect::<Vec<_>>()
        };
        let first_texts = vec![Box::<str>::from("m"); usize::from(MONTHS)];

        ch.insert_chunk(&messages("m"), &token, CoreTarget::Core)
            .await
            .expect("inserts");
        assert_eq!(stored_texts().await, first_texts);
        ch.insert_chunk(&messages("n"), &token, CoreTarget::Core)
            .await
            .expect("a retry inserts nothing");
        assert_eq!(stored_texts().await, first_texts);
    }

    // A database of its own, so the table's only part stores `raw_ref`'s numbers as Sparse, as
    // ClickHouse issue #112018 needs.
    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_retry_its_token_drops_inserts_nothing_where_the_parts_store_raw_ref_sparse() {
        let database = test_util::DedicatedDatabase::new("sparse-retry");
        let test_util::TestStores {
            clickhouse: ch,
            postgres: pg,
        } = test_util::TestStores::migrated((*database).clone(), &[crate::core_migrations()]).await;
        let tenant = TenantId::from_uuid(Uuid::from_u128(test_util::random()));
        let session = SessionId::from_bytes(test_util::random().to_be_bytes());
        // A column whose values are all defaults is stored Sparse.
        let message = |id| {
            let mut row = content_message(tenant, session, id, "a");
            let CoreRow::ContentMessages(message) = &mut row else {
                panic!("content_message builds a content message row");
            };
            message.header.raw_ref.block = 0;
            message.header.raw_ref.offset = 0;
            row
        };
        let rows = TableRows::group([message(1), message(2)]).remove(0);
        let uuid = test_util::head(&ch, SourceTable::Raw(RawTable::Logs))
            .await
            .uuid;
        let token = test_util::plan_cursor(&pg, test_util::scan_key(), uuid, 1)
            .await
            .dedup_token(rows.table(), 0);

        for attempt in ["inserts", "a retry inserts nothing"] {
            ch.insert_chunk(&rows, &token, CoreTarget::Core)
                .await
                .expect(attempt);
        }
        let stored = ch
            .read_unit(
                tenant,
                Unit::Session(session),
                &[CoreTable::ContentMessages],
            )
            .await
            .expect("reads");
        assert_eq!(stored.len(), 2);
    }

    fn client(url: &str) -> ClickHouse {
        let config = ClickHouseConfig {
            url: url.to_owned(),
            user: "scry".to_owned(),
            password: Password::new("synthetic"),
            reader_password: Password::new("synthetic-reader"),
            feature_password: Password::new("synthetic-feature"),
            postgres_host: "postgres".to_owned(),
            postgres_port: 5432,
        };
        ClickHouse::new(&config, DatabaseName::for_target(&Target::Install))
    }

    /// A server that answers every request with `status` and the body `body`, and the request
    /// line of each request.
    fn refusing(status: &'static str, body: &'static str) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
        let url = format!("http://{}", listener.local_addr().expect("an address"));
        let (lines, received) = mpsc::channel();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut line = String::new();
                if BufReader::new(&stream).read_line(&mut line).is_err()
                    || lines.send(line).is_err()
                {
                    return;
                }
                let reply = format!(
                    "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                if stream.write_all(reply.as_bytes()).is_err() {
                    return;
                }
            }
        });
        (url, received)
    }

    const SERVER_ERROR: &str = "500 Internal Server Error";
    const MEMORY_REFUSAL: &str = "Code: 241. DB::Exception: synthetic";
    const OTHER_REFUSAL: &str = "Code: 60. DB::Exception: synthetic";

    /// Starts a server that answers each request with `status` and `body`, and returns how many
    /// requests `request` sends to it before it fails.
    async fn count_requests_to_refusing_server<T>(
        status: &'static str,
        body: &'static str,
        request: impl AsyncFnOnce(&ClickHouse) -> Result<T, ClickHouseError>,
    ) -> usize {
        let (url, requests) = refusing(status, body);
        let ch = client(&url);
        assert!(request(&ch).await.is_err());
        requests.try_iter().count()
    }

    #[tokio::test]
    async fn a_memory_refusal_reads_as_no_memory_headroom() {
        let (url, _requests) = refusing(SERVER_ERROR, MEMORY_REFUSAL);
        assert_eq!(client(&url).read_memory_headroom().await.ok(), Some(0));
        let (url, _requests) = refusing(SERVER_ERROR, OTHER_REFUSAL);
        assert!(client(&url).read_memory_headroom().await.is_err());
    }

    #[test]
    fn only_memory_and_concurrency_refusals_are_transient() {
        let refused = |text: &str| clickhouse::error::Error::BadResponse(text.to_owned());
        let cases = [
            (refused(MEMORY_REFUSAL), true),
            (refused("Code: 202. DB::Exception: synthetic"), true),
            (refused("Code: 241"), true),
            (refused("241"), false),
            (refused(OTHER_REFUSAL), false),
            (refused("Code: 2410. DB::Exception: synthetic"), false),
            (refused(SERVER_ERROR), false),
            (clickhouse::error::Error::TimedOut, false),
        ];
        for (error, transient) in cases {
            assert_eq!(is_transient(&error), transient, "{error}");
        }
    }

    #[tokio::test]
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the turns are held while the next reads wait"
    )]
    async fn a_session_pages_reads_take_their_own_turns_whatever_the_shared_ones_hold() {
        let ch = client("http://127.0.0.1:9");
        let wait = Duration::from_millis(50);
        let mut shared = Vec::new();
        for _ in 0..READER_QUERIES_MAX {
            shared.push(
                ch.wait_for_reader_turn(ReaderPool::Shared, Uuid::nil())
                    .await
                    .expect("a free shared turn"),
            );
        }

        // Every shared turn is held, and a session's read still runs at once, up to its own limit.
        let mut session = Vec::new();
        for _ in 0..SESSION_READER_QUERIES_MAX {
            let turn = tokio::time::timeout(
                wait,
                ch.wait_for_reader_turn(ReaderPool::Session, Uuid::nil()),
            )
            .await
            .expect("a session turn while the shared ones are held")
            .expect("a free session turn");
            session.push(turn);
        }
        let past_the_limit = tokio::time::timeout(
            wait,
            ch.wait_for_reader_turn(ReaderPool::Session, Uuid::nil()),
        )
        .await;
        assert!(past_the_limit.is_err(), "the ninth session read waits");

        for turn in shared.into_iter().chain(session) {
            turn.end();
        }
        assert_eq!(ch.reader_queries.available_permits(), READER_QUERIES_MAX);
        assert_eq!(
            ch.session_reader_queries.available_permits(),
            SESSION_READER_QUERIES_MAX
        );
    }

    #[tokio::test]
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the turns are held while the fifth query waits"
    )]
    async fn a_feature_query_past_the_limit_waits_for_a_turn_and_a_left_one_is_killed() {
        let (url, requests) = refusing(SERVER_ERROR, OTHER_REFUSAL);
        let ch = Arc::new(client(&url));
        let mut turns = Vec::new();
        for _ in 0..READER_QUERIES_MAX {
            turns.push(
                ch.wait_for_reader_turn(ReaderPool::Shared, Uuid::nil())
                    .await
                    .expect("a free turn"),
            );
        }
        let query = CompiledQuery::<u64>::new("SELECT 1", Vec::new());
        let mut waiting = std::pin::pin!(ch.fetch(&query));
        assert!(
            waiting
                .as_mut()
                .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
                .is_pending()
        );
        assert_eq!(
            requests.try_iter().count(),
            0,
            "the fifth query waits for a turn"
        );

        // A turn dropped unended kills its query, then lets the waiting query run.
        turns.pop();
        assert!(waiting.await.is_err(), "the server refuses it");
        // The kill runs as the store's own user, with no query id of its own, before the query,
        // and the refused query is killed in turn before its turn ends.
        let sent: Vec<String> = requests.try_iter().collect();
        assert_eq!(sent.len(), 3, "{sent:?}");
        assert!(
            !sent[0].contains("query_id="),
            "the kill comes first: {sent:?}"
        );
        assert!(sent[1].contains("query_id="), "{sent:?}");
        assert!(
            !sent[2].contains("query_id="),
            "a failed read is killed: {sent:?}"
        );
        for turn in turns {
            turn.end();
        }
    }

    // Paused while the queries wait, so the wait past their timeouts takes no time, and resumed
    // before they run, so their requests to the server have the whole timeout in real time.
    #[tokio::test(start_paused = true)]
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the turns are held past the waiting queries' timeouts"
    )]
    async fn a_monitor_or_sql_query_waits_for_a_turn_outside_its_timeout() {
        let (url, _requests) = refusing(SERVER_ERROR, OTHER_REFUSAL);
        let ch = Arc::new(client(&url));
        let mut turns = Vec::new();
        for _ in 0..READER_QUERIES_MAX {
            turns.push(
                ch.wait_for_reader_turn(ReaderPool::Shared, Uuid::nil())
                    .await
                    .expect("a free turn"),
            );
        }
        let timeout = Duration::from_secs(10);
        let metric = {
            let ch = Arc::clone(&ch);
            tokio::spawn(async move {
                let query = CompiledQuery::<MetricRow>::new("SELECT 1", Vec::new());
                ch.fetch_metric_answer(&query, 10, Uuid::from_u128(1), timeout)
                    .await
            })
        };
        let sql = {
            let ch = Arc::clone(&ch);
            tokio::spawn(async move {
                let limits = crate::server::mcp::SqlLimits {
                    rows: 10,
                    bytes: 1000,
                    timeout,
                };
                let tenant = TenantId::from_uuid(Uuid::from_u128(3));
                let range = TimeRange::new(
                    DateTime::UNIX_EPOCH,
                    DateTime::UNIX_EPOCH + TimeDelta::days(1),
                )
                .expect("a range");
                ch.query_sql(tenant, "SELECT 1", &[], range, Uuid::from_u128(2), limits)
                    .await
            })
        };
        // Both wait past their timeout for a turn, then run and are refused, not timed out.
        tokio::time::sleep(timeout * 2).await;
        assert!(
            !metric.is_finished() && !sql.is_finished(),
            "both wait for a turn"
        );
        tokio::time::resume();
        for turn in turns {
            turn.end();
        }
        let metric = metric.await.expect("runs");
        assert!(
            matches!(metric, Err(FetchMetricAnswerError::Read(_))),
            "{metric:?}"
        );
        let sql = sql.await.expect("runs");
        assert!(
            !matches!(sql, Err(crate::server::mcp::QuerySqlError::TimedOut { .. })),
            "{sql:?}"
        );
    }

    /// `task`'s output, failing the test when it doesn't end within twice the turn wait, as a
    /// wait without a bound wouldn't, instead of hanging it.
    async fn joined<T>(task: tokio::task::JoinHandle<T>) -> T {
        tokio::time::timeout(READER_TURN_WAIT_MAX * 2, task)
            .await
            .expect("the wait ends")
            .expect("runs")
    }

    // Paused, so the wait runs out at once; the queries never reach the server, so no request
    // awaits it on the paused clock.
    #[tokio::test(start_paused = true)]
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the turns are held past the waiting queries' bound"
    )]
    async fn a_query_that_waits_past_the_bound_answers_busy_and_never_runs() {
        let (url, requests) = refusing(SERVER_ERROR, OTHER_REFUSAL);
        let ch = Arc::new(client(&url));
        let mut turns = Vec::new();
        for _ in 0..READER_QUERIES_MAX {
            turns.push(
                ch.wait_for_reader_turn(ReaderPool::Shared, Uuid::nil())
                    .await
                    .expect("a free turn"),
            );
        }
        let feature = {
            let ch = Arc::clone(&ch);
            tokio::spawn(async move {
                ch.fetch(&CompiledQuery::<u64>::new("SELECT 1", Vec::new()))
                    .await
            })
        };
        let metric = {
            let ch = Arc::clone(&ch);
            tokio::spawn(async move {
                let query = CompiledQuery::<MetricRow>::new("SELECT 1", Vec::new());
                ch.fetch_metric_answer(&query, 10, Uuid::from_u128(1), Duration::from_secs(10))
                    .await
            })
        };
        let sql = {
            let ch = Arc::clone(&ch);
            tokio::spawn(async move {
                let limits = crate::server::mcp::SqlLimits {
                    rows: 10,
                    bytes: 1000,
                    timeout: Duration::from_secs(10),
                };
                let tenant = TenantId::from_uuid(Uuid::from_u128(3));
                let range = TimeRange::new(
                    DateTime::UNIX_EPOCH,
                    DateTime::UNIX_EPOCH + TimeDelta::days(1),
                )
                .expect("a range");
                ch.query_sql(tenant, "SELECT 1", &[], range, Uuid::from_u128(2), limits)
                    .await
            })
        };

        let feature = joined(feature).await.expect_err("no turn");
        assert!(
            matches!(feature, ClickHouseQueryError::WaitForTurn { .. }) && is_busy(&feature),
            "{feature:?}"
        );
        let metric = joined(metric).await.expect_err("no turn");
        assert!(is_busy(&metric), "{metric:?}");
        let sql = joined(sql).await.expect_err("no turn");
        assert!(
            matches!(sql, crate::server::mcp::QuerySqlError::WaitForTurn { .. }) && is_busy(&sql),
            "{sql:?}"
        );

        // The waits left the queue: freed turns go to no one, and nothing reached the server.
        for turn in turns {
            turn.end();
        }
        tokio::task::yield_now().await;
        assert_eq!(ch.reader_queries.available_permits(), READER_QUERIES_MAX);
        assert_eq!(requests.try_iter().count(), 0);
    }

    #[tokio::test(start_paused = true)]
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the other turns are held while the waiting query runs"
    )]
    async fn a_query_whose_turn_frees_inside_the_bound_runs() {
        let (url, requests) = refusing(SERVER_ERROR, OTHER_REFUSAL);
        let ch = Arc::new(client(&url));
        let mut turns = Vec::new();
        for _ in 0..READER_QUERIES_MAX {
            turns.push(
                ch.wait_for_reader_turn(ReaderPool::Shared, Uuid::nil())
                    .await
                    .expect("a free turn"),
            );
        }
        let waiting = {
            let ch = Arc::clone(&ch);
            tokio::spawn(async move {
                ch.fetch(&CompiledQuery::<u64>::new("SELECT 1", Vec::new()))
                    .await
            })
        };
        tokio::time::sleep(READER_TURN_WAIT_MAX.saturating_sub(Duration::from_secs(1))).await;
        turns.pop().expect("a turn").end();
        // The query now awaits the server, which a paused clock would time out.
        tokio::time::resume();

        let ran = waiting
            .await
            .expect("runs")
            .expect_err("the server refuses it");
        assert!(
            matches!(ran, ClickHouseQueryError::Run { .. }) && !is_busy(&ran),
            "{ran:?}"
        );
        assert_eq!(
            requests
                .try_iter()
                .filter(|line| line.contains("query_id="))
                .count(),
            1
        );
        for turn in turns {
            turn.end();
        }
    }

    #[test]
    fn a_query_refused_for_load_is_busy_through_its_wrapper() {
        let failed = |text: &str| ClickHouseQueryError::Run {
            database: DatabaseName::for_target(&Target::Install),
            query_id: Uuid::nil(),
            source: clickhouse::error::Error::BadResponse(text.to_owned()),
        };
        assert!(is_busy(&failed(MEMORY_REFUSAL)));
        assert!(!is_busy(&failed(OTHER_REFUSAL)));
        assert!(!is_busy(&clickhouse::error::Error::TimedOut));
    }

    proptest::proptest! {
        #[test]
        fn the_refusal_code_parser_never_panics(text in proptest::prelude::any::<String>()) {
            is_transient(&clickhouse::error::Error::BadResponse(text));
        }

        #[test]
        fn a_refusal_is_transient_only_for_a_listed_code(code in proptest::prelude::any::<u32>()) {
            let refusal = format!("Code: {code}. DB::Exception: synthetic");
            proptest::prop_assert_eq!(
                is_transient(&clickhouse::error::Error::BadResponse(refusal)),
                TRANSIENT_CODES.contains(&code)
            );
        }
    }

    // Paused, so the waits and the timeout take no time.
    #[tokio::test(start_paused = true)]
    async fn a_refused_request_runs_again_after_the_waits_and_a_stalled_one_times_out() {
        let ch = client("http://127.0.0.1:9");
        let mut attempts = 0;
        #[expect(clippy::disallowed_methods, reason = "reads the paused clock")]
        let start = tokio::time::Instant::now();
        let refused = ch
            .retry_transient(|| {
                attempts += 1;
                async { Err::<(), _>(clickhouse::error::Error::BadResponse(MEMORY_REFUSAL.into())) }
            })
            .await;
        assert!(refused.is_err());
        assert_eq!(attempts, 1 + TRANSIENT_RETRIES);
        let waited = start.elapsed();
        let waits = Duration::from_millis(700)..=Duration::from_millis(1400);
        assert!(waits.contains(&waited), "{waited:?}");

        attempts = 0;
        let stalled = ch
            .retry_transient(|| {
                attempts += 1;
                std::future::pending::<clickhouse::error::Result<()>>()
            })
            .await;
        assert!(stalled.is_err());
        assert_eq!(attempts, 1);
    }

    // The message can quote the query.
    #[tokio::test(start_paused = true)]
    async fn each_retry_logs_its_code_and_attempt_and_never_the_message() {
        let log = test_util::LogLines::default();
        let writer = log.clone();
        let _logs = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_ansi(false)
                .with_max_level(tracing::Level::DEBUG)
                .with_writer(move || writer.clone())
                .finish(),
        );
        let ch = client("http://127.0.0.1:9");
        let refused = ch
            .retry_transient(|| async {
                Err::<(), _>(clickhouse::error::Error::BadResponse(MEMORY_REFUSAL.into()))
            })
            .await;
        assert!(refused.is_err());

        let logged = String::from_utf8(log.0.lock().expect("not poisoned").clone()).expect("UTF-8");
        for attempt in 1..=TRANSIENT_RETRIES {
            assert!(
                logged.contains(&format!("code=241 attempt={attempt} wait=")),
                "{logged}"
            );
        }
        assert!(!logged.contains("synthetic"), "{logged}");
    }

    // The requests below wait in real time: a paused clock would time an attempt out while it
    // awaits the server.
    #[tokio::test]
    async fn a_range_read_refused_for_memory_runs_again_and_another_refusal_fails_at_once() {
        let blocks = BlockRange::new(1, 1).expect("a range");
        let streams = ["synthetic.transcript".parse().expect("a stream")];
        let read = async |ch: &ClickHouse| {
            ch.read_raw(
                RawTable::Logs,
                blocks,
                &streams,
                &|_| true,
                RAW_READ_BUDGET_BYTES,
            )
            .await
        };
        // ClickHouse ends a response that has started with the refusal's text.
        let mid_stream = "Code: 241. DB::Exception: synthetic (version 1 (official build))\n";
        for (status, body, attempts) in [
            (SERVER_ERROR, MEMORY_REFUSAL, 1 + TRANSIENT_RETRIES),
            ("200 OK", mid_stream, 1 + TRANSIENT_RETRIES),
            (SERVER_ERROR, OTHER_REFUSAL, 1),
        ] {
            assert_eq!(
                count_requests_to_refusing_server(status, body, &read).await,
                attempts,
                "{status}: {body}"
            );
        }
    }

    #[tokio::test]
    async fn the_heads_and_newest_times_reads_retry_a_memory_refusal_and_not_a_non_transient_one() {
        let blocks = BlockRange::new(1, 1).expect("a range");
        let heads = async |ch: &ClickHouse| ch.read_heads().await;
        let newest = async |ch: &ClickHouse| ch.read_newest_times(RawTable::Logs, blocks).await;
        for (body, attempts) in [(MEMORY_REFUSAL, 1 + TRANSIENT_RETRIES), (OTHER_REFUSAL, 1)] {
            assert_eq!(
                count_requests_to_refusing_server(SERVER_ERROR, body, &heads).await,
                attempts,
                "heads: {body}"
            );
            assert_eq!(
                count_requests_to_refusing_server(SERVER_ERROR, body, &newest).await,
                attempts,
                "newest times: {body}"
            );
        }
    }

    #[derive(Row, serde::Serialize, Deserialize)]
    struct Probe {
        n: u8,
    }

    #[tokio::test]
    async fn an_insert_refused_for_memory_runs_again_and_another_refusal_fails_at_once() {
        // Through the core client, which sends no schema query, so each request is the insert.
        let insert = async |ch: &ClickHouse| {
            ch.insert(&ch.core, "probe", &[Probe { n: 1 }], "token")
                .await
        };
        for (body, attempts) in [(MEMORY_REFUSAL, 1 + TRANSIENT_RETRIES), (OTHER_REFUSAL, 1)] {
            assert_eq!(
                count_requests_to_refusing_server(SERVER_ERROR, body, &insert).await,
                attempts,
                "{body}"
            );
        }
    }

    #[tokio::test]
    async fn an_existence_check_refused_for_memory_runs_again_and_another_refusal_fails_at_once() {
        let tenant = TenantId::from_uuid(Uuid::from_u128(1));
        let session = SessionId::from_bytes([1; 16]);
        let check = async |ch: &ClickHouse| {
            let rows = TableRows::group([content_message(tenant, session, 1, "a")]).remove(0);
            let candidates = Candidates::from_rows(rows.rows().iter()).expect("valid times");
            ch.find_stored(rows.table(), candidates, CoreTarget::Core)
                .await
        };
        for (body, attempts) in [(MEMORY_REFUSAL, 1 + TRANSIENT_RETRIES), (OTHER_REFUSAL, 1)] {
            assert_eq!(
                count_requests_to_refusing_server(SERVER_ERROR, body, &check).await,
                attempts,
                "{body}"
            );
        }
    }

    // A profile may turn the query cache on, which would serve a settle pass rows from before
    // its generation.
    #[tokio::test]
    async fn the_reads_of_a_settle_pass_skip_the_query_cache() {
        let (url, requests) = refusing(SERVER_ERROR, "");
        let ch = client(&url);
        let tenant = TenantId::from_uuid(Uuid::from_u128(1));
        let session = SessionId::from_bytes([3; 16]);
        let owner: ExtId = "synthetic".parse().expect("valid id");
        let unit = ch
            .read_unit(tenant, Unit::Session(session), &[CoreTable::Session])
            .await;
        let ancestors = ch.read_session_ancestors(tenant, session).await;
        let descendants = ch.read_session_descendants(tenant, session, &owner).await;
        assert!(unit.is_err() && ancestors.is_err() && descendants.is_err());

        let lines: Vec<String> = requests.try_iter().collect();
        assert_eq!(lines.len(), 3, "{lines:?}");
        for line in lines {
            assert!(line.contains("use_query_cache=0"), "{line}");
        }
    }

    #[test]
    fn a_drop_removes_the_readers_before_their_row_policies_and_the_database_last() {
        let database = DatabaseName::for_target(&Target::Install);
        let policies = [("tenant".to_owned(), "core_session".to_owned())];
        let statements = drop_statements(&database, &policies);
        let position = |prefix: &str| {
            statements
                .iter()
                .position(|sql| sql.starts_with(prefix))
                .unwrap_or_else(|| panic!("no {prefix} in {statements:?}"))
        };
        assert!(position("DROP USER") < position("DROP ROW POLICY"));
        assert!(position("DROP SETTINGS PROFILE") < position("DROP ROW POLICY"));
        assert_eq!(position("DROP DATABASE"), statements.len() - 1);
    }

    // A compiled metric reads as one row shape whatever its counts of dimensions and values,
    // in fill order, each filled row carrying its group's dimension values.
    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_compiled_metric_reads_in_fill_order_with_its_filled_rows_dimensions() {
        use scry_query::{
            Dimension, EmptyBucket, MetricDef, MetricQuery, MetricRow, MetricUnit, MetricValue,
            Records, TimeRange,
        };

        let ch = test_util::TestStores::migrated_for(&[crate::core_migrations()])
            .await
            .clickhouse;
        let tenant = test_util::site_tenant();
        // Enough groups that an unordered read would return them in hash order: labels 0 to 98
        // and an unknown one, each with a record at hours 0, 2 and 4.
        let records = format!(
            "SELECT toUUID('{tenant}') AS tenant_id, \
             toDateTime64('2026-01-02 00:00:00', 9, 'UTC') + toIntervalHour(intDiv(number, 100) * 2) AS ts, \
             number AS sample, if(number % 100 = 99, NULL, toString(number % 100)) AS label, \
             toFloat64(number) AS n FROM numbers(300)"
        );
        let value = |name: &str, sql: &str, is_additive, empty_bucket| MetricValue {
            name: name.parse().expect("an identifier"),
            description: "v".into(),
            unit: MetricUnit::Count,
            sql: sql.into(),
            is_additive,
            empty_bucket,
        };
        let def = MetricDef {
            id: "test.labels".parse().expect("a valid id"),
            description: "Labels".into(),
            class: scry_schema::DataClass::Meta,
            dimensions: Box::new([Dimension {
                name: "label".parse().expect("an identifier"),
                description: "d".into(),
                class: scry_schema::DataClass::Meta,
                is_required: false,
            }]),
            records: Records(records.into()),
            values: Box::new([
                value("total", "toFloat64(sum(n))", true, EmptyBucket::Zero),
                value("largest", "maxOrNull(n)", false, EmptyBucket::Gap),
            ]),
        };
        let start = Utc
            .with_ymd_and_hms(2026, 1, 2, 0, 0, 0)
            .single()
            .expect("a valid time");
        let query = MetricQuery {
            range: TimeRange::new(start, start + TimeDelta::hours(6)).expect("a valid range"),
            shape: scry_query::QueryShape::Series {
                bucket: "1h".parse().expect("a bucket"),
                time_zone: scry_query::test_util::time_zone("UTC"),
            },
            filters: Box::new([]),
            group_by: None,
            page: scry_query::Page::default(),
        };
        let rows = ch
            .fetch(&def.compile(&query).expect("compiles").query)
            .await
            .expect("reads");

        let mut labels: Vec<Option<String>> = (0..99).map(|n| Some(n.to_string())).collect();
        labels.sort_unstable();
        labels.push(None);
        let expected: Vec<MetricRow> = labels
            .iter()
            .flat_map(|label| {
                let n = label
                    .as_deref()
                    .map_or(99, |text| text.parse::<u32>().expect("a number"));
                (0..6).map(move |hour| {
                    let record = (hour % 2 == 0).then(|| f64::from(n + 50 * hour));
                    MetricRow {
                        start: start + TimeDelta::hours(hour.into()),
                        dimensions: Box::new([label.clone()]),
                        samples: u64::from(record.is_some()),
                        values: Box::new([Some(record.unwrap_or(0.0)), record]),
                    }
                })
            })
            .collect();
        assert_eq!(rows.len(), 600);
        assert_eq!(rows, expected);
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_metric_read_keeps_its_first_rows_and_what_clickhouse_read() {
        let ch = test_util::TestStores::migrated_for(&[crate::core_migrations()])
            .await
            .clickhouse;
        let labels = CompiledQuery::new(
            "SELECT toDateTime64('2026-01-02 00:00:00', 9, 'UTC') AS start, \
             [toNullable(toString(number % 100))] AS dimensions, count() AS samples, \
             [toNullable(toFloat64(count()))] AS `values` FROM numbers(3000) \
             GROUP BY dimensions ORDER BY dimensions",
            vec![],
        );
        let read = |rows_max| {
            ch.fetch_metric_answer(
                &labels,
                rows_max,
                Uuid::from_u128(test_util::random()),
                Duration::from_secs(30),
            )
        };
        let whole = read(1000).await.expect("reads");
        assert_eq!(whole.rows.len(), 100);
        assert!(!whole.is_truncated);
        // ClickHouse's own summary of the read, not an estimate.
        assert_eq!(whole.read.map(|read| read.rows_read), Some(3000));
        // A cut answer keeps its first rows and says more followed.
        let cut = read(2).await.expect("reads");
        assert_eq!(cut.rows, whole.rows[..2]);
        assert!(cut.is_truncated);
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_metric_read_past_its_timeout_is_killed() {
        let ch = test_util::TestStores::migrated_for(&[crate::core_migrations()])
            .await
            .clickhouse;
        // A count of 10^11 rows, which aggregates for tens of seconds before it sends a row.
        let slow = CompiledQuery::new(
            "SELECT count() AS samples FROM (SELECT arrayJoin(range(100000))) a, \
             (SELECT arrayJoin(range(100000))) b, (SELECT arrayJoin(range(10))) c",
            vec![],
        );
        let query_id = Uuid::from_u128(test_util::random());
        let timeout = Duration::from_millis(500);
        let answer = ch.fetch_metric_answer(&slow, 10, query_id, timeout).await;
        assert!(
            matches!(answer, Err(FetchMetricAnswerError::TimedOut(ran_past)) if ran_past == timeout),
            "{answer:?}"
        );
        test_util::assert_killed(&ch, query_id).await;
    }
}
