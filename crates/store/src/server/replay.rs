//! Per-session replay's store calls: the session index, a replay batch's rows and raw blocks, and
//! the replay runs and their queues.
#![expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse query parameters are spelled {name:Type}"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::num::{NonZeroU32, NonZeroUsize};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{DateTime, Utc};

use clickhouse::Row;
use futures_util::{StreamExt as _, future, stream};
use scry_schema::{
    CoreRow, CoreTable, EventId, ExtId, HarnessKind, LinkRow, LinkerId, NormalizerId,
    PipelineRangeRow, RangeCountKey, RawTable, SessionBlockRow, SessionColumn, SessionId,
    StreamName, TableRows, TenantId, TurnId,
};
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, FromRow};
use uuid::Uuid;

use crate::clickhouse::rows::{PipelineRange, SessionBlock, id, tenant};
use crate::clickhouse::{
    BLOCK_RANGE, CORE_INSERT_BUDGET_BYTES, CoreTarget, IDS, IDS_PER_QUERY, KeyPrefix,
    MutationFailedError, SESSIONS, SessionSet, TurnColumn, stored_condition,
};
use crate::postgres::{AdvisoryLock, LockKey, REWRITTEN_SESSION, stored_version};
use crate::server::pipeline_health::ClickHouseMemory;
use crate::server::purge::{
    PartitionId, PartitionRewrite, PurgeReach, PurgedTable, TablePartition,
};
use crate::server::readings::IS_DUE;
use crate::token::{DedupToken, replay_counts_token};
use crate::{
    BlockRange, ClickHouse, ClickHouseError, CursorKey, CursorRow, InsertCoreError, PlannedCursor,
    Postgres, PostgresError, QueueEntry, TableHead, Written,
};

/// The most blocks one block step holds: a step replays them in one go, so this bounds its
/// staging reads and its swap.
///
/// Each step reads the block number of every row of the parts its blocks sit in, up to a day's
/// whole partition, so small steps cost a scan each. 256 blocks of a busy day's Codex spans are
/// about 60 MiB, half of what one read may stream.
pub const STEP_BLOCKS: usize = 256;

/// The most tables one swap changes at once. A step holds one of the scan passes' permits through
/// its swap, and each table's delete and insert touch one swap group's rows, at most the
/// swap's group budget unless one session alone passes it, inserted by one reader, so a few at a
/// time cut the step's round trips without loading ClickHouse much more than one pass does.
const TABLES_SWAPPED_AT_ONCE: NonZeroUsize = NonZeroUsize::new(4).expect("4 is not zero");

/// Runs `run` on each of `items`, up to `at_once` at a time, until one fails.
///
/// Returns every result, in the order the runs ended, or the failure that ended first, once every
/// run begun has ended. No run begins after one fails, so a store that stops answering fails the
/// call after one round of runs rather than one round per `at_once` items.
pub async fn run_until_first_failure<T: Send, R: Send, E: Send, Run>(
    items: Vec<T>,
    at_once: NonZeroUsize,
    run: impl Fn(T) -> Run + Send,
) -> Result<Vec<R>, E>
where
    Run: Future<Output = Result<R, E>> + Send,
{
    let has_failed = AtomicBool::new(false);
    let has_failed = &has_failed;
    let ended: Vec<Result<R, E>> = stream::iter(items)
        // `buffer_unordered` takes the next item once a run ends, after that run set the flag.
        .take_while(|_| future::ready(!has_failed.load(Ordering::Relaxed)))
        .map(move |item| {
            let ran = run(item);
            async move {
                let result = ran.await;
                if result.is_err() {
                    has_failed.store(true, Ordering::Relaxed);
                }
                result
            }
        })
        .buffer_unordered(at_once.get())
        .collect()
        .await;
    ended.into_iter().collect()
}

/// A replay run's id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ReplayId(pub i64);

impl fmt::Display for ReplayId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A replay run's random key: the id the API and `scry replay` show, which its insert tokens
/// name too.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ReplayKey(pub Uuid);

impl fmt::Display for ReplayKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A run [`Postgres::start_replay`] started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StartedReplay {
    /// The run's row.
    pub replay: ReplayId,
    /// Its key.
    pub key: ReplayKey,
}

/// What started a run, without its details.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayTriggerKind {
    /// Normalizers changed version at a start.
    VersionBump,
    /// `scry replay --session`.
    Session,
    /// `scry replay --owner`.
    Owner,
    /// `scry replay --all`.
    All,
    /// A session purge: its one step deletes the session.
    PurgeSession,
    /// A secret purge: it masks the secret in raw, then replays each session it sits in.
    PurgeSecret,
}

impl ReplayTriggerKind {
    /// The `replays.trigger` text.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::VersionBump => "version_bump",
            Self::Session => "session",
            Self::Owner => "owner",
            Self::All => "all",
            Self::PurgeSession => "purge_session",
            Self::PurgeSecret => "purge_secret",
        }
    }
}

impl FromStr for ReplayTriggerKind {
    type Err = UnknownTriggerError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "version_bump" => Ok(Self::VersionBump),
            "session" => Ok(Self::Session),
            "owner" => Ok(Self::Owner),
            "all" => Ok(Self::All),
            "purge_session" => Ok(Self::PurgeSession),
            "purge_secret" => Ok(Self::PurgeSecret),
            _ => Err(UnknownTriggerError(text.to_owned())),
        }
    }
}

/// A stored `replays.trigger` that names no trigger.
#[derive(Debug, thiserror::Error)]
#[error("unknown replay trigger {0}")]
pub struct UnknownTriggerError(String);

/// Why a run replays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayTrigger {
    /// A start found normalizers of `owner`, a harness or a connector, at other versions than
    /// those that wrote its history, or created a scan cursor it lacked: its history
    /// re-normalizes in the background.
    VersionBump {
        /// The normalizers' harness or connector.
        owner: ExtId,
        /// Each normalizer whose version differs; empty when none does, as for a start that only
        /// created a scan cursor.
        bumps: Vec<Bump>,
        /// The streams whose records it replays; `None` for every stream of `owner`.
        streams: Option<RawStreams>,
    },
    /// One session, asked for by `scry replay --session`.
    Session {
        /// The data owner.
        tenant_id: TenantId,
        /// The session's harness.
        harness: HarnessKind,
        /// The session.
        session_id: SessionId,
    },
    /// Every record of one harness or connector, asked for by `scry replay --owner`.
    Owner {
        /// The harness or connector.
        owner: ExtId,
    },
    /// Every record of every harness and connector, asked for by `scry replay --all`.
    All,
    /// One session's purge.
    PurgeSession {
        /// The data owner.
        tenant_id: TenantId,
        /// The session's harness.
        harness: HarnessKind,
        /// The session.
        session_id: SessionId,
    },
    /// One secret's purge, across harnesses.
    PurgeSecret,
}

impl ReplayTrigger {
    /// What kind of trigger it is.
    const fn kind(&self) -> ReplayTriggerKind {
        match self {
            Self::VersionBump { .. } => ReplayTriggerKind::VersionBump,
            Self::Session { .. } => ReplayTriggerKind::Session,
            Self::Owner { .. } => ReplayTriggerKind::Owner,
            Self::All => ReplayTriggerKind::All,
            Self::PurgeSession { .. } => ReplayTriggerKind::PurgeSession,
            Self::PurgeSecret => ReplayTriggerKind::PurgeSecret,
        }
    }

    /// The harness or connector whose records the run replays; `None` for every one.
    fn owner(&self) -> Option<ExtId> {
        match self {
            Self::VersionBump { owner, .. } | Self::Owner { owner } => Some(owner.clone()),
            Self::Session { harness, .. } | Self::PurgeSession { harness, .. } => {
                Some(ExtId::from(harness))
            }
            Self::All | Self::PurgeSecret => None,
        }
    }
}

/// What one step of a run replays, or, in a session purge's run, deletes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayStep {
    /// Every record of one session of `harness`.
    Session {
        /// The data owner.
        tenant_id: TenantId,
        /// The session's harness.
        harness: HarnessKind,
        /// The session.
        session_id: SessionId,
    },
    /// The records of `owner` in `blocks` of `raw_table` that a session step leaves out: a
    /// harness's records its ids place in no session, or every record of a connector, whose
    /// records a replay places in no session.
    Blocks {
        /// The data owner.
        tenant_id: TenantId,
        /// The records' harness or connector.
        owner: ExtId,
        /// The raw table.
        raw_table: RawTable,
        /// The blocks, ascending.
        blocks: Box<[u64]>,
    },
}

impl ReplayStep {
    /// The data owner.
    pub const fn tenant_id(&self) -> TenantId {
        match self {
            Self::Session { tenant_id, .. } | Self::Blocks { tenant_id, .. } => *tenant_id,
        }
    }

    /// The step's harness or connector.
    fn owner(&self) -> &str {
        match self {
            Self::Session { harness, .. } => harness.as_str(),
            Self::Blocks { owner, .. } => owner.as_str(),
        }
    }
}

/// The rows one replay step rewrites: the rows its swap deletes from each core table, and the
/// only rows its staged copies insert in their place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayScope {
    /// The rows of a batch of sessions that their harness's `streams` wrote. Rows another owner
    /// wrote under a session, such as a connector's, stay.
    Sessions {
        /// The data owner.
        tenant_id: TenantId,
        /// The sessions.
        session_ids: Box<[SessionId]>,
        /// The streams the harness's normalizers read.
        streams: Box<[StreamName]>,
    },
    /// The rows with no session that `streams` wrote from `blocks` of `raw_table`.
    Sessionless {
        /// The data owner.
        tenant_id: TenantId,
        /// The streams the harness's normalizers read of `raw_table`.
        streams: Box<[StreamName]>,
        /// The raw table.
        raw_table: RawTable,
        /// The blocks.
        blocks: Box<[u64]>,
    },
    /// The rows a connector's `streams` wrote from `blocks` of `raw_table`, whatever session
    /// they name: a replay places no connector record in a session, so the blocks hold all of
    /// them. Its staged copies leave out the rows a session purge removed
    /// ([`Self::is_purged`]).
    ConnectorBlocks {
        /// The data owner.
        tenant_id: TenantId,
        /// The streams the connector's normalizers read of `raw_table`.
        streams: Box<[StreamName]>,
        /// The raw table.
        raw_table: RawTable,
        /// The blocks.
        blocks: Box<[u64]>,
        /// The last block of `raw_table` each session the data owner has purged was purged up
        /// to ([`Postgres::read_purge_reach`]): a session purge keeps a connector's raw
        /// record that also names a session still stored, so the scope stages none of a purged
        /// session's rows of a record up to there back.
        purge_reach: PurgeReach,
    },
}

impl ReplayScope {
    /// The data owner.
    pub const fn tenant_id(&self) -> TenantId {
        match self {
            Self::Sessions { tenant_id, .. }
            | Self::Sessionless { tenant_id, .. }
            | Self::ConnectorBlocks { tenant_id, .. } => *tenant_id,
        }
    }

    /// Whether a row or record of `session`, `None` for one that names none, is the scope's to
    /// stage.
    pub fn has_session(&self, session: Option<SessionId>) -> bool {
        match (self, session) {
            (Self::Sessions { session_ids, .. }, Some(session)) => session_ids.contains(&session),
            (Self::Sessionless { .. }, None) | (Self::ConnectorBlocks { .. }, _) => true,
            (Self::Sessions { .. }, None) | (Self::Sessionless { .. }, Some(_)) => false,
        }
    }

    /// Whether a session purge removed `row`, a row the scope's records map to: a connector's
    /// row of a purged session, of a record at or before the last block the purge reached. A
    /// row of a record that arrived after it is the session's again, as a live pass writes it.
    pub fn is_purged(&self, row: &CoreRow) -> bool {
        let Self::ConnectorBlocks { purge_reach, .. } = self else {
            return false;
        };
        purge_reach.is_purged(row)
    }

    /// The scopes one table's swap of it takes in turn: for a sessions scope, its sessions in
    /// order, in groups whose `staged_bytes` stay within `group_bytes`, but for a session that
    /// alone passes them, a session that stages nothing joining the group before it; the whole
    /// scope otherwise.
    fn swap_groups(&self, staged_bytes: &BTreeMap<SessionId, u64>, group_bytes: u64) -> Vec<Self> {
        let Self::Sessions {
            tenant_id,
            session_ids,
            streams,
        } = self
        else {
            return vec![self.clone()];
        };
        let mut groups: Vec<Vec<SessionId>> = Vec::new();
        let mut group_sum = 0;
        for &session in session_ids {
            let bytes = staged_bytes.get(&session).copied().unwrap_or(0);
            match groups.last_mut() {
                Some(group) if bytes == 0 || group_sum + bytes <= group_bytes => {
                    group.push(session);
                    group_sum += bytes;
                }
                _ => {
                    groups.push(vec![session]);
                    group_sum = bytes;
                }
            }
        }
        groups
            .into_iter()
            .map(|group| Self::Sessions {
                tenant_id: *tenant_id,
                session_ids: group.into(),
                streams: streams.clone(),
            })
            .collect()
    }

    /// The core tables that may hold its rows.
    pub(crate) fn tables(&self) -> impl Iterator<Item = CoreTable> + '_ {
        CoreTable::ALL
            .iter()
            .copied()
            .filter(move |table| match self {
                Self::Sessions { .. } | Self::ConnectorBlocks { .. } => true,
                Self::Sessionless { .. } => {
                    table.session_column() == SessionColumn::NullableSessionId
                }
            })
    }

    /// The condition that picks its rows of `table` among one tenant's, with the parameters
    /// [`Self::bind`] binds: true or false for every row, never null, so its negation picks
    /// every other row.
    pub(crate) fn condition(&self, table: CoreTable) -> String {
        match self {
            Self::Sessions { .. } => {
                let column = table.session_column();
                let session = format!("{} IN {SCOPE_SESSIONS}", column.name());
                // A null session compares as null, which `NOT` would keep null. The null test rather
                // than `coalesce`, through which ClickHouse can't use a key by session.
                let session = match column {
                    SessionColumn::NullableSessionId => {
                        format!("({} IS NOT NULL AND {session})", column.name())
                    }
                    SessionColumn::EventId | SessionColumn::SessionId => session,
                };
                format!("{session} AND stream IN {{streams:Array(String)}}")
            }
            Self::Sessionless { .. } => format!("session_id IS NULL AND {BLOCK_ROWS}"),
            Self::ConnectorBlocks { .. } => BLOCK_ROWS.to_owned(),
        }
    }

    /// The condition that picks the record counts of its records among one tenant's
    /// `core_pipeline_range` rows, whichever normalizer and version counted them, with the
    /// parameters [`Self::bind`] binds: its sessions' of its streams, or those of its blocks of
    /// its raw table that count records naming no session of its streams, which every record of
    /// a connector's is.
    pub(crate) fn range_count_condition(&self) -> String {
        match self {
            Self::Sessions { .. } => {
                format!("session_id IN {SCOPE_SESSIONS} AND stream IN {{streams:Array(String)}}")
            }
            Self::Sessionless { .. } | Self::ConnectorBlocks { .. } => {
                "session_id IS NULL AND stream IN {streams:Array(String)} \
                 AND raw_table = {raw_table:String} AND block_first IN {blocks:Array(UInt64)}"
                    .to_owned()
            }
        }
    }

    /// `query` with the parameters of [`Self::condition`] and [`Self::range_count_condition`]
    /// bound.
    pub(crate) fn bind(&self, query: clickhouse::query::Query) -> clickhouse::query::Query {
        match self {
            Self::Sessions {
                session_ids,
                streams,
                ..
            } => query
                .param("scope_sessions", session_texts(session_ids))
                .param("streams", stream_names(streams)),
            Self::Sessionless {
                streams,
                raw_table,
                blocks,
                ..
            }
            | Self::ConnectorBlocks {
                streams,
                raw_table,
                blocks,
                ..
            } => query
                .param("streams", stream_names(streams))
                .param("raw_table", raw_table.as_str())
                .param("blocks", blocks),
        }
    }
}

/// The rows of a block scope's streams it wrote from its blocks of its raw table, with the
/// parameters [`ReplayScope::bind`] binds.
const BLOCK_ROWS: &str = "stream IN {streams:Array(String)} \
     AND raw_ref.table = {raw_table:String} AND raw_ref.block IN {blocks:Array(UInt64)}";

/// A sessions scope's sessions, as [`ReplayScope::bind`] binds them, as a set for `IN`. Its
/// parameter isn't [`SESSIONS`]'s, which an existence check binds beside a scope's condition.
const SCOPE_SESSIONS: &str =
    "(SELECT toFixedString(unhex(arrayJoin({scope_sessions:Array(String)})), 16))";

/// The hex texts of `sessions`, as an `Array(String)` parameter binds them.
fn session_texts(sessions: &[SessionId]) -> Vec<String> {
    sessions.iter().map(ToString::to_string).collect()
}

/// The staging copy of `table`, which holds a replay step's rows of it until its swap.
pub(crate) fn staging_table(table: CoreTable) -> String {
    format!("staging_{table}")
}

/// The texts of `streams`, as an `Array(String)` parameter binds them.
fn stream_names(streams: &[StreamName]) -> Vec<&str> {
    streams.iter().map(StreamName::as_str).collect()
}

/// The turns of one session each turn linker links, by linker.
pub type LinkedTurns = BTreeMap<LinkerId, BTreeSet<TurnId>>;

/// The work a block step owes across all its swap attempts.
#[derive(Debug, PartialEq, Eq)]
pub struct BlockRefresh {
    /// Every old or new session, including those with no prior turns.
    pub linked: BTreeMap<SessionId, LinkedTurns>,
    /// The tables whose readers need to run again.
    pub tables: BTreeSet<CoreTable>,
}

/// A step a run has begun: its place in the queue and the try it is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedStep {
    /// The run's row.
    pub replay: ReplayId,
    /// The run's key, which its insert tokens name.
    pub key: ReplayKey,
    /// What started the run, which says what the step does.
    pub trigger: ReplayTriggerKind,
    /// The step's place in the run's queue.
    pub ordinal: u32,
    /// The try, from 1, raised each time the step begins.
    pub(crate) attempt: u32,
    /// The step.
    pub step: ReplayStep,
}

impl QueuedStep {
    /// This try's insert group `group`.
    pub const fn insert_group(&self, group: u32) -> ReplayInsertGroup {
        ReplayInsertGroup {
            run_key: self.key,
            ordinal: self.ordinal,
            attempt: self.attempt,
            group,
        }
    }
}

/// Which steps [`Postgres::begin_next_batch`] may begin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatchScope {
    /// Any run's.
    Any,
    /// A session purge's alone, which a low disk doesn't hold back.
    SessionPurges,
}

/// The steps [`Postgres::begin_next_batch`] began together, which one pass replays or purges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueuedBatch {
    /// A session purge's one step.
    SessionPurge(SessionPurgeStep),
    /// One block step.
    Blocks(BlockStep),
    /// Session steps of one run, of one tenant and harness, replayed together.
    Sessions(SessionBatch),
}

/// A session purge's step, with the session it purges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionPurgeStep {
    queued: QueuedStep,
    tenant_id: TenantId,
    harness: HarnessKind,
    session_id: SessionId,
}

impl SessionPurgeStep {
    /// The step.
    pub const fn queued(&self) -> &QueuedStep {
        &self.queued
    }

    /// The session's data owner.
    pub const fn tenant_id(&self) -> TenantId {
        self.tenant_id
    }

    /// The session's harness.
    pub const fn harness(&self) -> &HarnessKind {
        &self.harness
    }

    /// The session.
    pub const fn session_id(&self) -> SessionId {
        self.session_id
    }
}

/// A block step: the records of one harness or connector in some blocks of one raw table that
/// its session steps leave out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockStep {
    queued: QueuedStep,
    tenant_id: TenantId,
    owner: ExtId,
    raw_table: RawTable,
    blocks: Box<[u64]>,
}

impl BlockStep {
    /// The step.
    pub const fn queued(&self) -> &QueuedStep {
        &self.queued
    }

    /// The records' data owner.
    pub const fn tenant_id(&self) -> TenantId {
        self.tenant_id
    }

    /// The records' harness or connector.
    pub const fn owner(&self) -> &ExtId {
        &self.owner
    }

    /// The raw table.
    pub const fn raw_table(&self) -> RawTable {
        self.raw_table
    }

    /// The blocks, ascending.
    pub fn blocks(&self) -> &[u64] {
        &self.blocks
    }
}

impl QueuedBatch {
    /// The batch's steps, in ordinal order.
    pub fn steps(&self) -> &[QueuedStep] {
        match self {
            Self::SessionPurge(SessionPurgeStep { queued, .. })
            | Self::Blocks(BlockStep { queued, .. }) => std::slice::from_ref(queued),
            Self::Sessions(batch) => batch.steps(),
        }
    }

    /// Groups `steps`, begun together, into their batch, in ordinal order: a session purge's
    /// step or a block step alone, or session steps of one run, tenant and harness; `None`
    /// for none.
    fn of(mut steps: Vec<QueuedStep>) -> Result<Option<Self>, MixedBatchError> {
        steps.sort_by_key(|step| step.ordinal);
        if steps.len() > 1 {
            return SessionBatch::new(steps).map(|batch| Some(Self::Sessions(batch)));
        }
        let Some(queued) = steps.pop() else {
            return Ok(None);
        };
        Ok(Some(match (queued.trigger, &queued.step) {
            (
                ReplayTriggerKind::PurgeSession,
                ReplayStep::Session {
                    tenant_id,
                    harness,
                    session_id,
                },
            ) => Self::SessionPurge(SessionPurgeStep {
                tenant_id: *tenant_id,
                harness: harness.clone(),
                session_id: *session_id,
                queued,
            }),
            (ReplayTriggerKind::PurgeSession, ReplayStep::Blocks { .. }) => {
                return Err(MixedBatchError {
                    steps: vec![queued],
                });
            }
            (
                _,
                ReplayStep::Blocks {
                    tenant_id,
                    owner,
                    raw_table,
                    blocks,
                },
            ) => Self::Blocks(BlockStep {
                tenant_id: *tenant_id,
                owner: owner.clone(),
                raw_table: *raw_table,
                blocks: blocks.clone(),
                queued,
            }),
            (_, ReplayStep::Session { .. }) => Self::Sessions(SessionBatch::new(vec![queued])?),
        }))
    }
}

/// Session steps of one run, of one tenant and harness, in ordinal order: at least one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionBatch {
    tenant_id: TenantId,
    harness: HarnessKind,
    sessions: Vec<SessionId>,
    steps: Vec<QueuedStep>,
}

impl SessionBatch {
    /// The batch of `steps`, sorted by ordinal; an error unless they are session steps of one
    /// run, tenant and harness, at least one, none a session purge's.
    fn new(steps: Vec<QueuedStep>) -> Result<Self, MixedBatchError> {
        let Some(QueuedStep {
            replay,
            step: ReplayStep::Session {
                tenant_id, harness, ..
            },
            ..
        }) = steps.first()
        else {
            return Err(MixedBatchError { steps });
        };
        let (replay, tenant_id, harness) = (*replay, *tenant_id, harness.clone());
        let sessions: Option<Vec<SessionId>> = steps
            .iter()
            .map(|step| match &step.step {
                ReplayStep::Session {
                    tenant_id: tenant,
                    harness: kind,
                    session_id,
                } if step.replay == replay
                    && step.trigger != ReplayTriggerKind::PurgeSession
                    && *tenant == tenant_id
                    && *kind == harness =>
                {
                    Some(*session_id)
                }
                ReplayStep::Session { .. } | ReplayStep::Blocks { .. } => None,
            })
            .collect();
        match sessions {
            Some(sessions) => Ok(Self {
                tenant_id,
                harness,
                sessions,
                steps,
            }),
            None => Err(MixedBatchError { steps }),
        }
    }

    /// Its first step, which names the run and gives the batch its insert tokens.
    pub fn first(&self) -> &QueuedStep {
        &self.steps[0]
    }

    /// Its steps, in ordinal order.
    pub fn steps(&self) -> &[QueuedStep] {
        &self.steps
    }

    /// The data owner of its sessions.
    pub const fn tenant_id(&self) -> TenantId {
        self.tenant_id
    }

    /// The harness of its sessions.
    pub const fn harness(&self) -> &HarnessKind {
        &self.harness
    }

    /// Its sessions, one per step, in the steps' order.
    pub fn sessions(&self) -> &[SessionId] {
        &self.sessions
    }
}

/// Steps begun together that no batch may hold: steps of two runs, tenants or harnesses, or a
/// session purge's or block step beside another.
#[derive(Debug, thiserror::Error)]
#[error("steps {steps} begun together are not one batch", steps = step_names(.steps))]
struct MixedBatchError {
    /// The steps, to demote.
    steps: Vec<QueuedStep>,
}

/// `steps` as `run:ordinal`, comma-separated.
fn step_names(steps: &[QueuedStep]) -> String {
    steps
        .iter()
        .map(|step| format!("{}:{}", step.key, step.ordinal))
        .collect::<Vec<_>>()
        .join(", ")
}

/// One insert group of one try of one replay step, which its insert tokens name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayInsertGroup {
    /// The run's key.
    pub(crate) run_key: ReplayKey,
    /// The step's place in the run's queue.
    pub(crate) ordinal: u32,
    /// The try.
    pub(crate) attempt: u32,
    /// The group of the try's inserts, in the order the try writes them.
    pub(crate) group: u32,
}

/// A run, as pipeline health and the session API show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayRun {
    /// The run.
    pub key: ReplayKey,
    /// Its row's id, which orders the runs by start and which a page token names.
    pub row_id: u64,
    /// What started it.
    pub trigger: ReplayTriggerKind,
    /// The harness or connector whose records it replays; `None` for every one.
    pub owner: Option<ExtId>,
    /// For a version bump, each normalizer whose version changed, empty when none did, as for a
    /// start that only created a scan it lacked; empty for every other trigger.
    pub bumps: Vec<Bump>,
    /// Its steps done.
    pub steps_done: u64,
    /// Its steps; `None` until it has listed them.
    pub steps_total: Option<u64>,
    /// When it started.
    pub started_at: DateTime<Utc>,
    /// When it ended; `None` while it runs.
    pub ended_at: Option<DateTime<Utc>>,
    /// Why it stopped advancing; `None` while it advances.
    pub stall: Option<ReplayStall>,
    /// The first session, in its run's queue, of the batch it is replaying now; `None` between
    /// batches and for a group of records that name no session.
    pub replaying: Option<ReplayingSession>,
}

/// Why a run stopped advancing, from its first failure or held step until a step is done, or from
/// a pause for low disk until the disk has room again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayStall {
    /// Whether it last failed, a step waits, or the runner paused for low disk.
    pub kind: ReplayStallKind,
    /// When it stopped advancing.
    pub since: DateTime<Utc>,
    /// The latest failure's error, what the held step waits for, or how much disk ClickHouse has
    /// free past its reserve against what a replay keeps free.
    pub reason: String,
}

/// Whether a run stopped advancing on a failure, on a wait, or on low disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayStallKind {
    /// A step's try, listing a run's steps or rewriting a purge's partitions failed; a failed step
    /// is tried again behind every step not held, the rest on the next pass.
    Failing,
    /// A step waits for its table's scan: to pass its records that name no session, or to
    /// finish a saved plan.
    Waiting,
    /// The runner begins no batch while ClickHouse's free disk past its reserve is under the
    /// runner's disk headroom.
    LowDisk,
}

impl ReplayStallKind {
    /// The `replays.stall_kind` text.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Failing => "failing",
            Self::Waiting => "waiting",
            Self::LowDisk => "low_disk",
        }
    }
}

impl FromStr for ReplayStallKind {
    type Err = UnknownStallKindError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "failing" => Ok(Self::Failing),
            "waiting" => Ok(Self::Waiting),
            "low_disk" => Ok(Self::LowDisk),
            _ => Err(UnknownStallKindError(text.to_owned())),
        }
    }
}

/// A stored `replays.stall_kind` that names no kind of stall.
#[derive(Debug, thiserror::Error)]
#[error("unknown replay stall kind {0}")]
pub struct UnknownStallKindError(String);

/// How a begun step goes back to pending ([`Postgres::hold_step`], [`Postgres::fail_steps`]).
#[derive(Clone, Copy, Debug)]
enum Demotion {
    /// It waits for its table's scan.
    Held,
    /// Its try failed.
    Failed,
}

/// Where a session stands in a run that hasn't ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionReplay {
    /// The run.
    pub run: ReplayRun,
    /// Whether its step waits or runs.
    pub state: SessionReplayState,
}

/// Whether a session's step waits or runs: until it is done, the session's rows are the ones
/// the normalizers' earlier versions wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionReplayState {
    /// It waits for its turn.
    Pending,
    /// It is being staged and swapped now.
    Replaying,
}

impl FromStr for SessionReplayState {
    type Err = UnknownStepStateError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "pending" => Ok(Self::Pending),
            "replaying" => Ok(Self::Replaying),
            _ => Err(UnknownStepStateError(text.to_owned())),
        }
    }
}

/// A stored `replay_steps.state` that names no state of a step not done.
#[derive(Debug, thiserror::Error)]
#[error("unknown replay step state {0}")]
pub struct UnknownStepStateError(String);

/// A session a step is replaying.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayingSession {
    /// The data owner.
    pub tenant_id: TenantId,
    /// The session.
    pub session_id: SessionId,
}

/// A run whose steps aren't listed yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnlistedReplay {
    /// The run's row.
    pub replay: ReplayId,
    /// Its key.
    pub key: ReplayKey,
    /// What started it.
    pub trigger: ReplayTriggerKind,
    /// The harness or connector whose records it replays; `None` for every one.
    pub owner: Option<ExtId>,
    /// The streams whose records it replays; `None` for every stream of its owners.
    pub streams: Option<RawStreams>,
}

impl UnlistedReplay {
    /// Whether it replays the records of `stream`, a stream of one raw table.
    pub fn replays(&self, stream: &(RawTable, StreamName)) -> bool {
        self.streams
            .as_ref()
            .is_none_or(|streams| streams.contains(stream))
    }
}

/// A normalizer whose version differs between the versions that wrote its owner's history and
/// the running ones.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Bump {
    /// A normalizer that changed version.
    Changed {
        /// The normalizer.
        normalizer: NormalizerId,
        /// The version that wrote the history.
        from_version: u32,
        /// The running version.
        to_version: u32,
    },
    /// A normalizer new to its owner, whose history the run maps for the first time.
    Added {
        /// The normalizer.
        normalizer: NormalizerId,
        /// The running version.
        to_version: u32,
    },
    /// A normalizer its owner no longer runs, whose rows the run removes.
    Removed {
        /// The normalizer.
        normalizer: NormalizerId,
        /// The version that wrote the history.
        from_version: u32,
    },
}

impl Bump {
    /// The bump of `normalizer` from `from_version`, the version that wrote the history, to
    /// `to_version`, the running one, `None` standing for no version; `None` when the two are
    /// equal, both `None` included.
    pub(crate) fn new(
        normalizer: NormalizerId,
        from_version: Option<u32>,
        to_version: Option<u32>,
    ) -> Option<Self> {
        match (from_version, to_version) {
            (Some(from_version), Some(to_version)) if from_version != to_version => {
                Some(Self::Changed {
                    normalizer,
                    from_version,
                    to_version,
                })
            }
            (None, Some(to_version)) => Some(Self::Added {
                normalizer,
                to_version,
            }),
            (Some(from_version), None) => Some(Self::Removed {
                normalizer,
                from_version,
            }),
            (Some(_), Some(_)) | (None, None) => None,
        }
    }

    /// The normalizer whose version differs.
    pub(crate) const fn normalizer(&self) -> &NormalizerId {
        match self {
            Self::Changed { normalizer, .. }
            | Self::Added { normalizer, .. }
            | Self::Removed { normalizer, .. } => normalizer,
        }
    }

    /// The version that wrote the history and the running one.
    pub(crate) const fn versions(&self) -> BumpVersions {
        match self {
            Self::Changed {
                from_version,
                to_version,
                ..
            } => BumpVersions {
                from_version: Some(*from_version),
                to_version: Some(*to_version),
            },
            Self::Added { to_version, .. } => BumpVersions {
                from_version: None,
                to_version: Some(*to_version),
            },
            Self::Removed { from_version, .. } => BumpVersions {
                from_version: Some(*from_version),
                to_version: None,
            },
        }
    }
}

/// The two versions a [`Bump`] spans.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BumpVersions {
    /// The version that wrote the history; `None` for a normalizer new to its owner.
    pub(crate) from_version: Option<u32>,
    /// The running version; `None` for a normalizer its owner no longer runs.
    pub(crate) to_version: Option<u32>,
}

/// A bump whose versions are equal, which names no change.
#[derive(Debug, thiserror::Error)]
#[error("the bump of {0} names no version change")]
struct UnchangedBumpError(NormalizerId);

/// What a start compares and creates for the scans of one harness or connector
/// ([`Postgres::start_scans`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerStart {
    /// The harness or connector.
    pub owner: ExtId,
    /// Its normalizers, at their running versions.
    pub normalizers: Vec<RunningNormalizer>,
    /// The head of each raw table its normalizers read, read just before the start.
    pub heads: BTreeMap<RawTable, TableHead>,
}

/// A normalizer at its running version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningNormalizer {
    /// The normalizer.
    pub normalizer: NormalizerId,
    /// Its running version.
    pub version: u32,
    /// The streams it reads.
    pub streams: RawStreams,
}

/// Some streams, each with the raw table it is read from.
pub type RawStreams = BTreeSet<(RawTable, StreamName)>;

/// A normalizer as its owner's scans last mapped with it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct StoredNormalizer {
    version: u32,
    streams: RawStreams,
}

/// A stream one harness's normalizers read from one raw table: what a recorded index version
/// is kept for ([`Postgres::record_index_version`]).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct IndexedStream {
    /// The harness.
    pub harness: HarnessKind,
    /// The raw table the stream is read from.
    pub table: RawTable,
    /// The stream.
    pub stream: StreamName,
}

impl fmt::Display for IndexedStream {
    /// `<harness>'s <stream> in <raw table>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            harness,
            table,
            stream,
        } = self;
        write!(f, "{harness}'s {stream} in {table}")
    }
}

/// One stream's session index rebuild from raw ([`ClickHouse::insert_rebuilt_session_blocks`]).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct IndexRebuild {
    /// The stream whose records it indexes.
    pub stream: IndexedStream,
    /// The index version its rows are written at.
    pub version: u32,
    /// The raw table's `system.tables.uuid`, read with its head.
    pub table_uuid: Uuid,
}

/// A normalizer at its running version, reading one raw table, whose replayed record counts
/// [`Self::replay_count_id`] keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NormalizerTable {
    /// The normalizer.
    pub normalizer: NormalizerId,
    /// Its running version.
    pub version: u32,
    /// The raw table it reads.
    pub table: RawTable,
}

impl NormalizerTable {
    /// The `event_id` of a replay's record count of `key` by the normalizer
    /// ([`EventId::for_range_count`] of the replay's counts token), the same in every replay of
    /// the normalizer's version and apart from every pass's ([`PlannedCursor::range_count_id`]).
    pub fn replay_count_id(&self, key: &RangeCountKey) -> EventId {
        EventId::for_range_count(&replay_counts_token(self), key)
    }
}

/// ClickHouse's disk, from `system.disks`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Row, Deserialize)]
pub struct ClickHouseDisk {
    /// `free_space`: the bytes free past the reserve, which ClickHouse 26.3 has already taken off
    /// (`DiskLocal::getAvailableSpace`); 0 once inside it.
    pub unreserved_bytes: u64,
    /// `keep_free_space`: the bytes it places no part in (`keep_free_space_bytes`).
    pub reserve_bytes: u64,
}

/// A session the index holds, as a replay lists it.
#[derive(Row, Deserialize)]
struct IndexedSession {
    #[serde(with = "tenant")]
    tenant_id: TenantId,
    #[serde(with = "id")]
    session: SessionId,
}

/// A block a block step replays, as a replay lists it: one holding a harness's records that name
/// no session, or a connector's records.
#[derive(Row, Deserialize)]
pub(crate) struct ListedBlock {
    #[serde(with = "tenant")]
    pub(crate) tenant_id: TenantId,
    pub(crate) raw_table: RawTable,
    pub(crate) block: u64,
}

/// A block holding a session's records.
#[derive(Row, Deserialize)]
struct IndexedBlock {
    raw_table: RawTable,
    block: u64,
}

/// The harness of an indexed session.
#[derive(Row, Deserialize)]
struct IndexedHarness {
    harness: HarnessKind,
}

/// A turn a session's rows name.
#[derive(Row, Deserialize)]
struct SessionTurn {
    #[serde(with = "id")]
    session: SessionId,
    #[serde(with = "id")]
    turn: TurnId,
}

/// A session named by a row in a replay scope.
#[derive(Debug, Row, Deserialize)]
struct ScopeSession {
    #[serde(with = "id")]
    session: SessionId,
}

/// The stored and staged tables one swap replaces under the owner's scan locks.
#[must_use]
pub struct StagedSwap<'a> {
    scope: &'a ReplayScope,
    copy_scope: Option<ReplayScope>,
    tables: Vec<ScopeTable>,
}

impl<'a> StagedSwap<'a> {
    /// The rows for which the table list and byte counts were read.
    pub const fn scope(&self) -> &'a ReplayScope {
        self.scope
    }

    /// Every table that can gain or lose rows, including a table with no staged rows.
    pub fn tables(&self) -> BTreeSet<CoreTable> {
        self.tables.iter().map(|entry| entry.table).collect()
    }

    /// Keep seeds and retained usage when the index listed a session but its
    /// raw records are gone. A reader can legitimately produce no copies.
    pub fn keep_unread_copies(&mut self, counts: &[PipelineRangeRow]) {
        let ReplayScope::Sessions {
            tenant_id,
            session_ids,
            streams,
        } = self.scope
        else {
            return;
        };
        let Some(copies) = self
            .tables
            .iter()
            .find(|entry| entry.table == CoreTable::CallCopy)
        else {
            return;
        };
        // The requester is counted. A separate holder has only staged copies.
        let read: BTreeSet<_> = counts
            .iter()
            .filter_map(|row| row.session_id)
            .chain(copies.staged_bytes.keys().copied())
            .collect();
        self.copy_scope = Some(ReplayScope::Sessions {
            tenant_id: *tenant_id,
            session_ids: session_ids
                .iter()
                .copied()
                .filter(|id| read.contains(id))
                .collect(),
            streams: streams.clone(),
        });
    }
}

/// One table's share of a scope's swap.
struct ScopeTable {
    table: CoreTable,
    /// The bytes it stages per session; a row of no session counts under the zero id.
    staged_bytes: BTreeMap<SessionId, u64>,
}

/// A row of [`ClickHouse::read_staged_swap`]: a table, by its place among the scope's tables,
/// with the bytes it stages of one session, or a row of 0 bytes when it stores the scope's rows.
#[derive(Row, Deserialize)]
struct ScopeTableBytes {
    table_index: u32,
    #[serde(with = "id")]
    session: SessionId,
    bytes: u64,
}

/// How far [`ClickHouse::read_connector_steps`] lists a connector's records in one raw table.
#[derive(Clone, Copy, Debug)]
pub struct StreamsUpTo<'s> {
    /// The streams the connector reads there.
    pub streams: &'s [StreamName],
    /// The last block listed, inclusive.
    pub last: u64,
}

impl ClickHouse {
    /// Inserts `rows`, the session index rows of the records a scan's pass read from `plan`'s
    /// range, under the range's token, so a rerun of the plan writes once; no insert when there
    /// are none.
    pub async fn insert_session_blocks(
        &self,
        rows: &[SessionBlockRow],
        plan: &PlannedCursor,
    ) -> Result<(), ClickHouseError> {
        self.insert_index_rows(rows, &plan.session_blocks_token())
            .await
    }

    /// Inserts `rows`, the session index rows of `rebuild`'s read of `range`, under a token of
    /// the rebuild and the range, so a rebuild that reads the same range again writes them once;
    /// no insert when there are none.
    pub async fn insert_rebuilt_session_blocks(
        &self,
        rows: &[SessionBlockRow],
        rebuild: &IndexRebuild,
        range: BlockRange,
    ) -> Result<(), ClickHouseError> {
        self.insert_index_rows(rows, &DedupToken::for_index_rebuild(rebuild, range))
            .await
    }

    /// Inserts `rows` into the session index under `token`, if there are any.
    async fn insert_index_rows(
        &self,
        rows: &[SessionBlockRow],
        token: &DedupToken,
    ) -> Result<(), ClickHouseError> {
        if rows.is_empty() {
            return Ok(());
        }
        let rows: Vec<SessionBlock> = rows.iter().map(SessionBlock::from).collect();
        self.insert(
            &self.client,
            SessionBlockRow::TABLE,
            &rows,
            &token.to_string(),
        )
        .await
    }

    /// The steps that replay every record of `harness`'s `streams`, each of a raw table, that its
    /// session index version `index_version` holds, newest first: each session, then the records
    /// that name none, in groups of up to `STEP_BLOCKS` blocks of one raw table. A version
    /// bump also clears the rows of sessions the new index no longer names.
    pub async fn read_replay_steps(
        &self,
        harness: &HarnessKind,
        index_version: u32,
        streams: &[(RawTable, StreamName)],
        trigger: ReplayTriggerKind,
    ) -> Result<Vec<ReplayStep>, ClickHouseError> {
        let (tables, streams): (Vec<&str>, Vec<&str>) = streams
            .iter()
            .map(|(table, stream)| (table.as_str(), stream.as_str()))
            .unzip();
        let within = "harness = {harness:String} \
             AND has(arrayZip({tables:Array(String)}, {streams:Array(String)}), \
               (raw_table, stream))";
        let query = |sql: &str| {
            self.client
                .query(sql)
                .param("harness", harness.as_str())
                .param("version", index_version)
                .param("tables", &tables)
                .param("streams", &streams)
        };
        // A copy can be the last record indexed under its old owner. List that owner
        // for the swap too, but read its blocks only from the current index.
        let versions = if trigger == ReplayTriggerKind::VersionBump {
            "index_version <= {version:UInt32}"
        } else {
            "index_version = {version:UInt32}"
        };
        let sessions: Vec<IndexedSession> = query(&format!(
            "SELECT tenant_id, assumeNotNull(session_id) AS session FROM core_session_block \
             WHERE {within} AND {versions} AND session_id IS NOT NULL AND record_count > 0 \
             GROUP BY tenant_id, session_id ORDER BY max(ts) DESC, tenant_id, session_id"
        ))
        .fetch_all()
        .await
        .map_err(|e| self.error(e))?;
        let sessionless: Vec<ListedBlock> = query(&format!(
            "SELECT DISTINCT tenant_id, raw_table, block FROM core_session_block \
             WHERE {within} AND index_version = {{version:UInt32}} AND session_id IS NULL \
             ORDER BY tenant_id, raw_table, block"
        ))
        .fetch_all()
        .await
        .map_err(|e| self.error(e))?;

        let mut steps: Vec<ReplayStep> = sessions
            .into_iter()
            .map(
                |IndexedSession { tenant_id, session }| ReplayStep::Session {
                    tenant_id,
                    harness: harness.clone(),
                    session_id: session,
                },
            )
            .collect();
        steps.extend(block_steps(&ExtId::from(harness), sessionless));
        Ok(steps)
    }

    /// The steps that replay every record of `connector` in each raw table of `up_to`, of the
    /// table's streams there and at or below its last block there, read from the raw table itself:
    /// a connector has no session index, and a replay places none of its records in a session,
    /// so its steps are groups of up to `STEP_BLOCKS` blocks, newest first.
    pub async fn read_connector_steps(
        &self,
        connector: &ExtId,
        up_to: &BTreeMap<RawTable, StreamsUpTo<'_>>,
    ) -> Result<Vec<ReplayStep>, ClickHouseError> {
        let mut blocks = Vec::new();
        for (&table, &StreamsUpTo { streams, last }) in up_to {
            let sql = format!(
                "SELECT DISTINCT tenant_id, {{raw_table:String}} AS raw_table, \
                   _block_number AS block FROM {table} \
                 WHERE {BLOCK_RANGE} AND stream IN {{streams:Array(String)}} \
                 ORDER BY tenant_id, block"
            );
            blocks.extend(
                self.client
                    .query(&sql)
                    .param("raw_table", table.as_str())
                    .param("lo", 0)
                    .param("hi", last)
                    .param("streams", stream_names(streams))
                    .fetch_all::<ListedBlock>()
                    .await
                    .map_err(|e| self.error(e))?,
            );
        }
        Ok(block_steps(connector, blocks))
    }

    /// The blocks of `table` up to `last` holding a record of `tenant`'s `streams`, ascending, read
    /// from the raw table itself: a connector's, whose records no session index lists.
    pub async fn read_stream_blocks(
        &self,
        tenant: TenantId,
        table: RawTable,
        streams: &[StreamName],
        last: u64,
    ) -> Result<Vec<u64>, ClickHouseError> {
        let sql = format!(
            "SELECT DISTINCT toUInt64(_block_number) AS block FROM {table} \
             WHERE {BLOCK_RANGE} AND tenant_id = {{tenant:UUID}} \
               AND stream IN {{streams:Array(String)}} ORDER BY block"
        );
        self.retry_transient(|| {
            self.client
                .query(&sql)
                .param("lo", 0)
                .param("hi", last)
                .param("tenant", tenant.to_string())
                .param("streams", stream_names(streams))
                .fetch_all()
        })
        .await
    }

    /// The harness of `tenant`'s `session` in session index version `index_version`; `None`
    /// when the index holds no record of it.
    pub async fn find_indexed_session(
        &self,
        tenant: TenantId,
        session: SessionId,
        index_version: u32,
    ) -> Result<Option<HarnessKind>, ClickHouseError> {
        let found: Option<IndexedHarness> = self
            .client
            .query(
                "SELECT harness FROM core_session_block \
                 WHERE tenant_id = {tenant:UUID} \
                   AND session_id = toFixedString(unhex({session:String}), 16) \
                   AND index_version = {version:UInt32} \
                 ORDER BY harness LIMIT 1",
            )
            .param("tenant", tenant.to_string())
            .param("session", session.to_string())
            .param("version", index_version)
            .fetch_optional()
            .await
            .map_err(|e| self.error(e))?;
        Ok(found.map(|IndexedHarness { harness }| harness))
    }

    /// The blocks of each raw table holding records of any of `sessions`, ascending, each once,
    /// in session index version `index_version`.
    pub async fn read_session_blocks(
        &self,
        tenant: TenantId,
        sessions: &[SessionId],
        index_version: u32,
    ) -> Result<BTreeMap<RawTable, Vec<u64>>, ClickHouseError> {
        let rows: Vec<IndexedBlock> = self
            .retry_transient(|| {
                self.client
                    .query(&format!(
                        "SELECT DISTINCT raw_table, block FROM core_session_block \
                         WHERE tenant_id = {{tenant:UUID}} AND session_id IN {SESSIONS} \
                           AND index_version = {{version:UInt32}} \
                         ORDER BY raw_table, block"
                    ))
                    .param("tenant", tenant.to_string())
                    .param("sessions", session_texts(sessions))
                    .param("version", index_version)
                    .fetch_all()
            })
            .await?;
        let mut blocks: BTreeMap<RawTable, Vec<u64>> = BTreeMap::new();
        for IndexedBlock { raw_table, block } in rows {
            blocks.entry(raw_table).or_default().push(block);
        }
        Ok(blocks)
    }

    /// The turns of each of `tenant`'s `sessions` that its rows in `tables` name: ids alone, from
    /// rows whose session column names it. A table whose rows name no turn adds none, and a
    /// session no row names a turn of has no entry.
    pub async fn read_session_turns(
        &self,
        tenant: TenantId,
        sessions: &[SessionId],
        tables: &[CoreTable],
    ) -> Result<BTreeMap<SessionId, BTreeSet<TurnId>>, ClickHouseError> {
        // A block step bounds the number of blocks, but each can name thousands of sessions.
        let ids = session_texts(sessions);
        let mut turns: BTreeMap<SessionId, BTreeSet<TurnId>> = BTreeMap::new();
        for &table in tables {
            let Some(turn) = TurnColumn::of(table) else {
                continue;
            };
            let turn = turn.name();
            let session_column = table.session_column().name();
            let sql = format!(
                "SELECT DISTINCT assumeNotNull({session_column}) AS session, \
                   assumeNotNull({turn}) AS turn FROM {table} \
                 WHERE tenant_id = {{tenant:UUID}} AND {session_column} IN {SESSIONS} \
                   AND {turn} IS NOT NULL"
            );
            for chunk in ids.chunks(IDS_PER_QUERY) {
                let rows: Vec<SessionTurn> = self
                    .retry_transient(|| {
                        self.client
                            .query(&sql)
                            .param("tenant", tenant.to_string())
                            .param("sessions", chunk)
                            .fetch_all()
                    })
                    .await?;
                for SessionTurn { session, turn } in rows {
                    turns.entry(session).or_default().insert(turn);
                }
            }
        }
        Ok(turns)
    }

    /// Every session named by `scope`'s stored rows, including sessions its new mapping removes.
    pub async fn read_scope_sessions(
        &self,
        scope: &ReplayScope,
    ) -> Result<BTreeSet<SessionId>, ClickHouseError> {
        // Every row in this scope has a null session. Connector blocks can name sessions.
        if matches!(scope, ReplayScope::Sessionless { .. }) {
            return Ok(BTreeSet::new());
        }
        let selects = scope
            .tables()
            .map(|table| {
                let session = table.session_column().name();
                let condition = scope.condition(table);
                format!(
                    "SELECT assumeNotNull({session}) AS session FROM {table} \
                 WHERE tenant_id = {{tenant:UUID}} AND {condition} AND {session} IS NOT NULL"
                )
            })
            .collect::<Vec<_>>()
            .join(" UNION ALL ");
        let sql = format!("SELECT DISTINCT session FROM ({selects}) ORDER BY session");
        let rows: Vec<ScopeSession> = self
            .retry_transient(|| {
                scope
                    .bind(self.client.query(&sql))
                    .param("tenant", scope.tenant_id().to_string())
                    .fetch_all()
            })
            .await?;
        Ok(rows.into_iter().map(|row| row.session).collect())
    }

    /// Sessions that still have core rows beyond the usage a purge can keep.
    pub async fn read_sessions_with_rows(
        &self,
        tenant: TenantId,
        sessions: &[SessionId],
    ) -> Result<BTreeSet<SessionId>, ClickHouseError> {
        if sessions.is_empty() {
            return Ok(BTreeSet::new());
        }
        let selects = CoreTable::ALL
            .iter()
            // Kept copies alone must not bring a deleted session back.
            .filter(|&&table| table != CoreTable::CallCopy)
            .map(|table| {
                let session = table.session_column().name();
                format!(
                    "SELECT assumeNotNull({session}) AS session FROM {table} \
                     WHERE tenant_id = {{tenant:UUID}} AND {session} IN {SESSIONS}"
                )
            })
            .collect::<Vec<_>>()
            .join(" UNION ALL ");
        let sql = format!("SELECT DISTINCT session FROM ({selects}) ORDER BY session");
        let mut present = BTreeSet::new();
        for chunk in session_texts(sessions).chunks(IDS_PER_QUERY) {
            let rows: Vec<ScopeSession> = self
                .retry_transient(|| {
                    self.client
                        .query(&sql)
                        .param("tenant", tenant.to_string())
                        .param("sessions", chunk)
                        .fetch_all()
                })
                .await?;
            present.extend(rows.into_iter().map(|row| row.session));
        }
        Ok(present)
    }

    /// Creates every core table's staging copy, empty, or empties it when it exists: the core
    /// table's columns, with no key, index or partition, which a replay step stages its rows in.
    /// Run once per process, so each copy matches its core table after a migration changed it.
    pub async fn create_staging_tables(&self) -> Result<(), ClickHouseError> {
        for &table in CoreTable::ALL {
            let staging = staging_table(table);
            // No deduplication window, whose log would hold a 1 MiB buffer per table: a staging
            // insert is one block in an unpartitioned table, so a refused one lands nothing, each
            // try empties the copies and stages only rows not staged already, and a try's tokens
            // name its attempt, so a window never dropped one try's rows for another's.
            let sql = format!(
                "CREATE OR REPLACE TABLE {staging} ENGINE = MergeTree ORDER BY tuple() \
                 EMPTY AS SELECT * FROM {table}"
            );
            self.retry_transient(|| self.client.query(&sql).execute())
                .await?;
        }
        Ok(())
    }

    /// Empties every staging table, so a step's try stages only its own rows.
    pub async fn clear_staging(&self) -> Result<(), ClickHouseError> {
        // A step stages into a few tables, and a truncate costs a round trip even when empty.
        let staging: Vec<String> = CoreTable::ALL.iter().copied().map(staging_table).collect();
        let holding: BTreeSet<String> = self
            .retry_transient(|| {
                self.client
                    .query(
                        "SELECT name FROM system.tables WHERE database = currentDatabase() \
                         AND name IN {staging:Array(String)} AND total_rows > 0 ORDER BY name",
                    )
                    .param("staging", &staging)
                    .fetch_all()
            })
            .await?
            .into_iter()
            .collect();
        for table in staging.iter().filter(|table| holding.contains(*table)) {
            let sql = format!("TRUNCATE TABLE {table}");
            self.retry_transient(|| self.client.query(&sql).execute())
                .await?;
        }
        Ok(())
    }

    /// Stages `rows`, one group of a replay try's rows of their table, in the table's staging
    /// copy, in chunks under `group`'s tokens, leaving out each row whose `event_id` is staged
    /// already or, for a block step's scope, stored outside `scope`, the rows the try's swap
    /// replaces. Returns how many it staged and each given row's first writer, which the step's
    /// record counts read as a live pass's do.
    pub async fn stage_replayed_core(
        &self,
        rows: TableRows,
        group: ReplayInsertGroup,
        scope: &ReplayScope,
    ) -> Result<Written, InsertCoreError> {
        self.insert_new_chunks(
            rows,
            |_| true,
            |table, chunk| DedupToken::for_replay(&group, table, chunk),
            usize::MAX,
            CoreTarget::Staging(scope),
        )
        .await
    }

    /// Replaces the rows in `swap`'s scope with the staged ones in each table that holds them,
    /// stored or staged, a few tables at a time: per table, a lightweight delete of `scope`'s
    /// rows, written as patch parts, then an insert of the table's staged rows whose `event_id`
    /// the table doesn't hold outside `scope`, back to back, so a reader misses `scope`'s rows of
    /// a table only between the two. A table whose staged rows of a sessions scope pass
    /// `group_bytes` swaps in groups of its sessions, each staging at most `group_bytes` unless
    /// one session alone does, so a reader misses a session's rows only while its group swaps.
    /// Every table's swap begun has ended when this returns, and none begins after one fails, so
    /// a failure leaves the tables that failed mid-swap without some of `scope`'s rows, those that
    /// ended swapped and those not begun as they were; swapping again from the same staging puts
    /// every table right. `_cursors` are those of every normalizer that writes `scope`'s rows, so
    /// no row of theirs lands meanwhile, and `_monitor_runs` holds monitor runs off, so none reads
    /// `scope` with its rows missing.
    pub async fn swap_staged(
        &self,
        swap: StagedSwap<'_>,
        group_bytes: u64,
        _cursors: &LockedCursors,
        _monitor_runs: &ExcludedMonitorRuns,
    ) -> Result<(), ClickHouseError> {
        let budget_bytes = CORE_INSERT_BUDGET_BYTES.to_string();
        let budget_bytes = budget_bytes.as_str();
        let StagedSwap {
            scope,
            copy_scope,
            tables,
        } = swap;
        let copies = copy_scope.as_ref().unwrap_or(scope);
        // ClickHouse runs a dropped request's query to its end, so a failed table returns only
        // once every other begun table's swap has ended, rather than leave one to land after a
        // retry's.
        run_until_first_failure(tables, TABLES_SWAPPED_AT_ONCE, |scope_table| async move {
            let ScopeTable {
                table,
                staged_bytes,
            } = scope_table;
            let scope = if table == CoreTable::CallCopy {
                copies
            } else {
                scope
            };
            for group in scope.swap_groups(&staged_bytes, group_bytes) {
                self.swap_table(&group, table, budget_bytes).await?;
            }
            Ok(())
        })
        .await?;
        Ok(())
    }

    /// Swaps `scope`'s staged rows of `table` in for its stored ones, as [`Self::swap_staged`]
    /// does for each table.
    async fn swap_table(
        &self,
        scope: &ReplayScope,
        table: CoreTable,
        budget_bytes: &str,
    ) -> Result<(), ClickHouseError> {
        let condition = scope.condition(table);
        let staging = staging_table(table);
        let delete =
            format!("DELETE FROM {table} WHERE tenant_id = {{tenant:UUID}} AND {condition}");
        // This leaves out the `event_id`s the table holds outside `scope`, by the existence
        // check's own condition: those another owner, or a live pass before the caller's lock,
        // stored, which a block scope's staging also left out when it staged.
        let staged = format!(
            "(SELECT event_id FROM {staging} WHERE tenant_id = {{tenant:UUID}} AND {condition})"
        );
        let session_set = match scope {
            ReplayScope::Sessions { .. } => SessionSet::In(SCOPE_SESSIONS),
            ReplayScope::Sessionless { .. } => SessionSet::Null,
            ReplayScope::ConnectorBlocks { .. } => SessionSet::Any,
        };
        let stored = stored_condition(KeyPrefix::Sessions { table, session_set }, &staged);
        let insert = format!(
            "INSERT INTO {table} SELECT * FROM {staging} \
             WHERE tenant_id = {{tenant:UUID}} AND {condition} AND event_id NOT IN ( \
               SELECT event_id FROM {table} WHERE {stored})"
        );
        // The delete and the insert retry together, so a retried insert that had landed in part
        // never lands twice.
        self.retry_transient(|| async {
            scope
                .bind(self.lightweight_delete(&delete))
                .param("tenant", scope.tenant_id().to_string())
                .execute()
                .await?;
            scope
                .bind(self.client.query(&insert))
                .param("tenant", scope.tenant_id().to_string())
                // A same-version replay stages the very blocks the table holds already, which
                // insert deduplication would drop.
                .with_setting("insert_deduplicate", "0")
                // One reader, and blocks of about a core insert's budget, as a staged session's
                // text can be large.
                .with_setting("max_threads", "1")
                .with_setting("min_insert_block_size_rows", "0")
                .with_setting("min_insert_block_size_bytes", budget_bytes)
                .execute()
                .await
        })
        .await
    }

    /// Replaces the record counts of `scope`'s records with `rows`, those the step counted as it
    /// replayed them: a lightweight delete of the `core_pipeline_range` rows that count them,
    /// whichever normalizer and version counted them, then an insert of `rows`, retried
    /// together, so each record counts once, under the version that replayed it. `_cursors` are
    /// those of every normalizer that counts `scope`'s records, so no count of theirs lands
    /// meanwhile, and `_monitor_runs` holds monitor runs off, so none reads `scope`'s counts while
    /// they are out.
    pub async fn swap_range_counts(
        &self,
        scope: &ReplayScope,
        rows: Vec<PipelineRangeRow>,
        _cursors: &LockedCursors,
        _monitor_runs: &ExcludedMonitorRuns,
    ) -> Result<(), ClickHouseError> {
        let table = PipelineRangeRow::TABLE;
        let delete = format!(
            "DELETE FROM {table} WHERE tenant_id = {{tenant:UUID}} AND {}",
            scope.range_count_condition()
        );
        let rows: Vec<PipelineRange> = rows.into_iter().map(PipelineRange::from).collect();
        self.retry_transient(|| async {
            scope
                .bind(self.lightweight_delete(&delete))
                .param("tenant", scope.tenant_id().to_string())
                .execute()
                .await?;
            if rows.is_empty() {
                return Ok(());
            }
            // A replay of the same version counts the same rows again, which insert
            // deduplication would drop; `deduplicate_insert` overrides `insert_deduplicate`.
            let mut insert = self
                .client
                .insert::<PipelineRange>(table)
                .await?
                .with_setting("deduplicate_insert", "disable")
                .with_setting("async_insert", "0");
            for row in &rows {
                insert.write(row).await?;
            }
            insert.end().await
        })
        .await
    }

    /// Reads the tables holding stored or staged rows of `scope` and the bytes staged per
    /// session. Hold the owner's scan cursors from this read through [`Self::swap_staged`]
    /// so the set of tables cannot change between selecting linkers and replacing rows.
    pub async fn read_staged_swap<'a>(
        &self,
        scope: &'a ReplayScope,
    ) -> Result<StagedSwap<'a>, ClickHouseError> {
        let tables: Vec<CoreTable> = scope.tables().collect();
        let holding = tables
            .iter()
            .enumerate()
            .flat_map(|(i, &table)| {
                let condition = scope.condition(table);
                let session = table.session_column().name();
                let staging = staging_table(table);
                [
                    format!(
                        "SELECT toUInt32({i}) AS table_index, toFixedString('', 16) AS session, \
                           toUInt64(0) AS bytes \
                         FROM (SELECT 1 FROM {table} \
                           WHERE tenant_id = {{tenant:UUID}} AND {condition} LIMIT 1)"
                    ),
                    // A row of no session is a sessionless scope's, which swaps in one group.
                    format!(
                        "SELECT toUInt32({i}) AS table_index, assumeNotNull({session}) AS session, \
                           byteSize(*) AS bytes \
                         FROM {staging} WHERE tenant_id = {{tenant:UUID}} AND {condition}"
                    ),
                ]
            })
            .collect::<Vec<_>>()
            .join(" UNION ALL ");
        let sql = format!(
            "SELECT table_index, session, toUInt64(sum(bytes)) AS bytes FROM ({holding}) \
             GROUP BY table_index, session ORDER BY table_index, session"
        );
        let rows: Vec<ScopeTableBytes> = self
            .retry_transient(|| {
                scope
                    .bind(self.client.query(&sql))
                    .param("tenant", scope.tenant_id().to_string())
                    .fetch_all()
            })
            .await?;
        let scope_tables = rows
            .chunk_by(|a, b| a.table_index == b.table_index)
            .filter_map(|group| {
                let [first, ..] = group else { return None };
                let table = *tables.get(usize::try_from(first.table_index).ok()?)?;
                let staged_bytes = group
                    .iter()
                    .filter(|row| row.bytes > 0)
                    .map(|row| (row.session, row.bytes))
                    .collect();
                Some(ScopeTable {
                    table,
                    staged_bytes,
                })
            })
            .collect();
        Ok(StagedSwap {
            scope,
            copy_scope: None,
            tables: scope_tables,
        })
    }

    /// ClickHouse's free memory in bytes before its cap ([`ClickHouseMemory::headroom_bytes`]);
    /// 0 when it refuses this read for memory or concurrency.
    pub async fn read_memory_headroom(&self) -> Result<u64, ClickHouseError> {
        Ok(self
            .read_memory()
            .await?
            .map_or(0, ClickHouseMemory::headroom_bytes))
    }

    /// ClickHouse's default disk, where every table of scry's places its parts.
    pub async fn read_disk(&self) -> Result<ClickHouseDisk, ClickHouseError> {
        self.retry_transient(|| {
            self.client
                .query(
                    "SELECT free_space AS unreserved_bytes, keep_free_space AS reserve_bytes \
                     FROM system.disks WHERE name = 'default'",
                )
                .fetch_one()
        })
        .await
    }

    /// Deletes every batch `linker` wrote for each of `units` of `tenant`, as
    /// [`Self::swap_staged`] deletes, so a unit a replay no longer writes keeps no batch
    /// of rows that are gone.
    pub async fn delete_link_batches(
        &self,
        tenant: TenantId,
        linker: &LinkerId,
        units: &[EventId],
    ) -> Result<(), ClickHouseError> {
        if units.is_empty() {
            return Ok(());
        }
        let units: Vec<String> = units.iter().map(ToString::to_string).collect();
        let sql = format!(
            "DELETE FROM {} WHERE tenant_id = {{tenant:UUID}} AND linker = {{linker:String}} \
             AND unit IN {IDS}",
            LinkRow::TABLE
        );
        for chunk in units.chunks(IDS_PER_QUERY) {
            self.retry_transient(|| {
                self.lightweight_delete(&sql)
                    .param("tenant", tenant.to_string())
                    .param("linker", linker.as_str())
                    .param("ids", chunk)
                    .execute()
            })
            .await?;
        }
        Ok(())
    }

    /// The partitions holding dead rows of the tables a replay run other than a purge's deletes
    /// from, which the compaction after a replay rewrites with [`Self::submit_rewrite`]: those
    /// with a patch part, or with a data part whose dead rows are only masked.
    pub async fn read_partitions_with_dead_rows(
        &self,
    ) -> Result<BTreeSet<TablePartition>, ClickHouseError> {
        let tables: Vec<&str> = tables_a_replay_deletes_from()
            .map(PurgedTable::as_str)
            .collect();
        // A patch part's `partition_id` is `patch-<hash>-` before the id of the partition it
        // patches.
        let found: Vec<(String, String)> = self
            .retry_transient(|| {
                self.client
                    .query(
                        "SELECT DISTINCT table, replaceRegexpOne(partition_id, '^patch-[^-]+-', '') \
                         FROM system.parts WHERE database = currentDatabase() AND active \
                           AND table IN {tables:Array(String)} \
                           AND (startsWith(partition_id, 'patch-') OR has_lightweight_delete)",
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

    /// The partitions of the tables whose consumers delete superseded batches
    /// ([`Self::store_sessions`], [`Self::settle_days`]) holding a patch part not yet applied to
    /// every data part beside it, or a data part whose dead rows are only masked, with their rows.
    /// A patch part drops only once every data part of its partition has a data version at or past
    /// its own, the greatest of its sources' (ClickHouse 26.3,
    /// `MergeTreeData::clearUnusedPatchParts`), which merges seldom reach, so its rows pile up
    /// until [`Self::submit_rewrite`] applies it; applying one partition's patches applies every
    /// partition's, leaving masks in their data parts.
    pub async fn read_patched_partitions(&self) -> Result<Vec<PatchedPartition>, ClickHouseError> {
        let tables = SUPERSEDED_TABLES.map(PurgedTable::as_str);
        // An applied patch stays listed until the cleanup drops it, so it counts no rows.
        let found: Vec<(String, String, u64, u64, bool)> = self
            .retry_transient(|| {
                self.client
                    .query(
                        "SELECT table, partition_of, \
                           toUInt64(sumIf(rows, NOT is_patch)) AS data_rows, \
                           toUInt64(sumIf(rows, is_patch AND data_version > data_version_floor)) \
                             AS patch_rows, \
                           max(has_lightweight_delete AND NOT is_patch) AS has_masked_rows \
                         FROM (SELECT table, startsWith(partition_id, 'patch-') AS is_patch, \
                             replaceRegexpOne(partition_id, '^patch-[^-]+-', '') AS partition_of, \
                             rows, data_version, has_lightweight_delete, \
                             minIf(data_version, NOT is_patch) \
                               OVER (PARTITION BY table, partition_of) AS data_version_floor \
                           FROM system.parts WHERE database = currentDatabase() AND active \
                             AND table IN {tables:Array(String)}) \
                         GROUP BY table, partition_of \
                         HAVING data_rows > 0 AND (patch_rows > 0 OR has_masked_rows) \
                         ORDER BY table, partition_of",
                    )
                    .param("tables", tables.as_slice())
                    .fetch_all()
            })
            .await?;
        found
            .into_iter()
            .map(
                |(table, partition, data_rows, patch_rows, has_masked_rows)| {
                    Ok(PatchedPartition {
                        partition: TablePartition {
                            table: table
                                .parse()
                                .map_err(|e| self.invalid("system.parts", "table", e))?,
                            partition: PartitionId(partition),
                        },
                        data_rows,
                        patch_rows,
                        has_masked_rows,
                    })
                },
            )
            .collect()
    }

    /// Whether a `rewrite` of `partition` is pending. One that has failed fails the read, and
    /// stays pending until [`Self::kill_failed_rewrites`] kills it.
    pub async fn is_compaction_pending(
        &self,
        partition: &TablePartition,
        rewrite: PartitionRewrite,
    ) -> Result<bool, ClickHouseError> {
        let TablePartition { table, partition } = partition;
        // How `system.mutations` writes the command (ClickHouse 26.3).
        let command = format!(
            "({} IN PARTITION ID '{}')",
            rewrite.as_str(),
            partition.as_str()
        );
        self.is_mutation_pending(table.as_str(), &command).await
    }

    /// Submits the link sweep, a mutation that deletes the rows of `core_link` whose batch a newer
    /// one of its unit supersedes, without waiting for it. A linker's headers at the unit's newest
    /// `linker_version` stay, since the units relinked are counted from them.
    ///
    /// No lightweight delete from `core_link` may be running: ClickHouse (26.3) loses one that
    /// started before the mutation and ends after it. One that starts later is kept.
    pub async fn submit_link_sweep(&self) -> Result<(), ClickHouseError> {
        self.retry_transient(|| self.client.query(LINK_SWEEP_SQL).execute())
            .await
    }

    /// Whether a link sweep is pending. One that has failed fails the read, and stays pending
    /// until [`Self::kill_failed_rewrites`] kills it.
    pub async fn is_link_sweep_pending(&self) -> Result<bool, ClickHouseError> {
        self.is_mutation_pending(LinkRow::TABLE, LINK_SWEEP_COMMAND)
            .await
    }

    /// Whether a mutation of `table` whose command starts with `command_prefix` is pending. One
    /// that has failed fails the read.
    async fn is_mutation_pending(
        &self,
        table: &str,
        command_prefix: &str,
    ) -> Result<bool, ClickHouseError> {
        let pending: Vec<(String, String)> = self
            .retry_transient(|| {
                self.client
                    .query(
                        "SELECT mutation_id, latest_fail_reason FROM system.mutations \
                         WHERE database = currentDatabase() AND table = {table:String} \
                           AND startsWith(command, {command_prefix:String}) AND NOT is_done \
                         ORDER BY mutation_id",
                    )
                    .param("table", table)
                    .param("command_prefix", command_prefix)
                    .fetch_all()
            })
            .await?;
        let is_pending = !pending.is_empty();
        let Some((mutation_id, reason)) =
            pending.into_iter().find(|(_, reason)| !reason.is_empty())
        else {
            return Ok(is_pending);
        };
        Err(self.error(MutationFailedError {
            table: table.to_owned(),
            mutation_id,
            reason: reason.into_boxed_str(),
        }))
    }

    /// Kills every pending [`PartitionRewrite`] of the database that has failed, a purge's or the
    /// compaction's, and a failed link sweep, and no other mutation, so none waits behind it: a
    /// purge's rewrite and a migration wait for every mutation of the database.
    pub async fn kill_failed_rewrites(&self) -> Result<(), ClickHouseError> {
        self.retry_transient(|| {
            self.client
                .query(
                    "KILL MUTATION WHERE database = currentDatabase() AND NOT is_done \
                     AND latest_fail_reason != '' \
                     AND (command LIKE '(APPLY % IN PARTITION ID %' \
                       OR table = {link_table:String} AND startsWith(command, {link_sweep:String}))",
                )
                .param("link_table", LinkRow::TABLE)
                .param("link_sweep", LINK_SWEEP_COMMAND)
                .execute()
        })
        .await
    }

    /// The query of `sql`, a `DELETE`, set to write patch parts, never a mutation: a mutation
    /// rewrites every part holding a matching row, and one that deleted 300 sessions wrote 207 GiB.
    pub(crate) fn lightweight_delete(&self, sql: &str) -> clickhouse::query::Query {
        self.client
            .query(sql)
            .with_setting("lightweight_delete_mode", "lightweight_update_force")
    }
}

/// How `system.mutations` starts a link sweep's command (ClickHouse 26.3).
const LINK_SWEEP_COMMAND: &str = "(DELETE WHERE ";

/// [`ClickHouse::submit_link_sweep`]'s statement. One set holds the keys to keep: each unit's
/// newest batch, and its newest `linker_version` with generation 0, which no batch has. A linker's
/// header is looked up with generation 0 whatever its own, so each one at that version stays.
///
/// Each part builds the set itself, about a dozen at once, so the subquery streams in the table's
/// key order on one thread: grouping took 2.5 times the CPU, and more threads twice the memory.
const LINK_SWEEP_SQL: &str = "\
    ALTER TABLE core_link DELETE WHERE \
      (tenant_id, linker, unit, linker_version, \
        if(kind = 'batch' AND NOT startsWith(linker, 'core.'), 0, generation)) NOT IN ( \
        SELECT tenant_id, linker, unit, linker_version, arrayJoin([0, generation]) FROM ( \
          SELECT tenant_id, linker, unit, linker_version, generation FROM core_link \
          WHERE kind = 'batch' \
          ORDER BY tenant_id DESC, linker DESC, unit DESC, linker_version DESC, generation DESC \
          LIMIT 1 BY tenant_id, linker, unit) \
        SETTINGS max_threads = 1)";

/// The tables a replay run other than a purge's deletes from, which the compaction after it
/// rewrites: every core and content table ([`ClickHouse::swap_staged`]), the record counts
/// ([`ClickHouse::swap_range_counts`]), the link batches ([`ClickHouse::delete_link_batches`]),
/// and the superseded batches' tables, whose consumers store a replayed session, or every day's
/// slow thresholds, again.
fn tables_a_replay_deletes_from() -> impl Iterator<Item = PurgedTable> {
    CoreTable::ALL
        .iter()
        .map(|&table| PurgedTable::Core(table))
        .chain([PurgedTable::PipelineRange, PurgedTable::Link])
        .chain(SUPERSEDED_TABLES)
}

/// The tables whose consumers delete each unit's superseded batches with a forced lightweight
/// DELETE: each session's ([`ClickHouse::store_sessions`]) and each UTC day's
/// ([`ClickHouse::settle_days`]).
const SUPERSEDED_TABLES: [PurgedTable; 3] = [
    PurgedTable::CallLine,
    PurgedTable::SessionStep,
    PurgedTable::SlowThreshold,
];

/// A partition holding a patch part not yet applied to every data part beside it, or a data part
/// whose dead rows are only masked ([`ClickHouse::read_patched_partitions`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatchedPartition {
    /// The partition.
    pub partition: TablePartition,
    /// The rows of its data parts, masked ones included.
    pub data_rows: u64,
    /// The rows of its patch parts not yet applied, each deleting a data row or one a merge
    /// already removed.
    pub patch_rows: u64,
    /// Whether a data part holds rows its deleted mask hides.
    pub has_masked_rows: bool,
}

impl PatchedPartition {
    /// A partition is due once its patch parts not yet applied hold at least one row per this
    /// many data rows: its reads then cover up to a tenth more rows than they keep. A partition
    /// whose few patch rows stay below it costs reads little, though a mask another partition's
    /// rewrite left in it makes it due too ([`Self::is_due`]), which [`due_partitions`] keeps
    /// from chaining.
    const DATA_ROWS_PER_DUE_PATCH_ROW: u64 = 10;

    /// Whether the compaction rewrites the partition on a pass after no replay run: once its
    /// patch rows reach a tenth of its data rows, or once it holds masked rows, which only a
    /// rewrite removes and which applying another partition's patches leaves.
    pub const fn is_due(&self) -> bool {
        self.has_masked_rows
            || self
                .patch_rows
                .saturating_mul(Self::DATA_ROWS_PER_DUE_PATCH_ROW)
                >= self.data_rows
    }
}

/// The partitions the compaction rewrites on a pass after no replay run: every partition
/// `patched` lists of each table that has one due ([`PatchedPartition::is_due`]).
///
/// Applying one partition's patches applies every partition's of its table as masks, which would
/// make each due on the next pass by its masks alone, so one pass rewrites them all and removes
/// those masks, rather than a rewrite chaining from partition to partition.
pub fn due_partitions(patched: Vec<PatchedPartition>) -> BTreeSet<TablePartition> {
    let due_tables: BTreeSet<PurgedTable> = patched
        .iter()
        .filter(|partition| partition.is_due())
        .map(|partition| partition.partition.table)
        .collect();
    patched
        .into_iter()
        .map(|patched| patched.partition)
        .filter(|partition| due_tables.contains(&partition.table))
        .collect()
}

/// The block steps that replay `blocks`, those holding the records of `owner` that its session
/// steps leave out, sorted by tenant, raw table and block: for each tenant and raw table, groups
/// of up to [`STEP_BLOCKS`] blocks, newest first.
pub(crate) fn block_steps(owner: &ExtId, blocks: Vec<ListedBlock>) -> Vec<ReplayStep> {
    let mut grouped: BTreeMap<(TenantId, RawTable), Vec<u64>> = BTreeMap::new();
    for ListedBlock {
        tenant_id,
        raw_table,
        block,
    } in blocks
    {
        grouped
            .entry((tenant_id, raw_table))
            .or_default()
            .push(block);
    }
    grouped
        .into_iter()
        .flat_map(|((tenant_id, raw_table), blocks)| {
            blocks
                .rchunks(STEP_BLOCKS)
                .map(|group| ReplayStep::Blocks {
                    tenant_id,
                    owner: owner.clone(),
                    raw_table,
                    blocks: group.into(),
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

impl Postgres {
    /// The streams of `harness` whose session index is whole at `version`: those whose recorded
    /// index version it is.
    pub async fn read_whole_indexes(
        &self,
        harness: &HarnessKind,
        version: u32,
    ) -> Result<BTreeSet<IndexedStream>, PostgresError> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT raw_table, stream FROM session_index_versions \
             WHERE harness = $1 AND version = $2",
        )
        .bind(harness.as_str())
        .bind(stored_version(version))
        .fetch_all(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        rows.into_iter()
            .map(|(table, stream)| {
                Ok(IndexedStream {
                    harness: harness.clone(),
                    table: table.parse().map_err(|e| self.error(e))?,
                    stream: stream.parse().map_err(|e| self.error(e))?,
                })
            })
            .collect()
    }

    /// Records `version` as `stream`'s index version, the version its session index is whole at,
    /// in place of the version recorded before.
    pub async fn record_index_version(
        &self,
        stream: &IndexedStream,
        version: u32,
    ) -> Result<(), PostgresError> {
        sqlx::query(
            "INSERT INTO session_index_versions (harness, raw_table, stream, version) \
             VALUES ($1, $2, $3, $4) \
             ON CONFLICT (harness, raw_table, stream) DO UPDATE SET version = excluded.version",
        )
        .bind(stream.harness.as_str())
        .bind(stream.table.as_str())
        .bind(stream.stream.as_str())
        .bind(stored_version(version))
        .execute(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        Ok(())
    }

    /// Deletes the recorded index version of every stream not in `running`, the streams this
    /// server reads, so a stream that returns in a later start is rebuilt
    /// ([`Self::read_whole_indexes`]): its harness's scan skips its records until then.
    pub async fn retire_stale_index_versions(
        &self,
        running: &[IndexedStream],
    ) -> Result<(), PostgresError> {
        let (harnesses, (tables, streams)): (Vec<&str>, (Vec<&str>, Vec<&str>)) = running
            .iter()
            .map(|running| {
                (
                    running.harness.as_str(),
                    (running.table.as_str(), running.stream.as_str()),
                )
            })
            .unzip();
        sqlx::query(
            "DELETE FROM session_index_versions i WHERE NOT EXISTS ( \
               SELECT 1 FROM unnest($1::text[], $2::text[], $3::text[]) AS r(harness, raw_table, stream) \
               WHERE (r.harness, r.raw_table, r.stream) = (i.harness, i.raw_table, i.stream))",
        )
        .bind(&harnesses)
        .bind(&tables)
        .bind(&streams)
        .execute(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        Ok(())
    }

    /// Starts the scans of each owner, a harness or a connector, all in one transaction. An owner
    /// whose normalizers' versions differ from the stored ones, with none stored on its first
    /// start, or with a scan that has no cursor row yet, gets a version-bump run that replays its
    /// history; its stored versions are replaced, and each missing scan cursor starts at its raw
    /// table's head, so the scan maps forward from there and the run maps what came before. The run
    /// replays only the streams the changed normalizers read, and every stream when it created a
    /// cursor. It supersedes the owner's version-bump runs that haven't ended: each ends once its
    /// begun step, if any, is done, and the new run's bumps start from their oldest versions and
    /// its streams include theirs. Returns the runs.
    pub async fn start_scans(&self, owners: &[OwnerStart]) -> Result<Vec<ReplayId>, PostgresError> {
        let mut tx = self.pool.begin().await.map_err(|e| self.error(e))?;
        let mut runs = Vec::new();
        for OwnerStart {
            owner,
            normalizers,
            heads,
        } in owners
        {
            // Compare the running versions with the ones the history was written with, and
            // create each missing scan cursor at its table's head.
            let stored: Vec<(String, i32, Vec<String>, Vec<String>)> = sqlx::query_as(
                "SELECT normalizer, version, raw_tables, streams FROM normalizer_versions \
                 WHERE owner = $1 ORDER BY normalizer FOR UPDATE",
            )
            .bind(owner.as_str())
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| self.error(e))?;
            let stored = stored
                .into_iter()
                .map(|(normalizer, version, raw_tables, streams)| {
                    Ok((
                        normalizer.parse().map_err(|e| self.error(e))?,
                        StoredNormalizer {
                            version: u32::try_from(version).map_err(|e| self.error(e))?,
                            streams: self.parse_streams(raw_tables, streams)?,
                        },
                    ))
                })
                .collect::<Result<BTreeMap<NormalizerId, StoredNormalizer>, PostgresError>>()?;
            let bumps = version_bumps(&stored, normalizers);
            let mut is_created = false;
            for (&table, &head) in heads {
                is_created |= self.create_scan_cursor(&mut tx, owner, table, head).await?;
            }

            // The running normalizers become the stored ones with the run that replays what they
            // change, or with none to start.
            sqlx::query("DELETE FROM normalizer_versions WHERE owner = $1")
                .bind(owner.as_str())
                .execute(&mut *tx)
                .await
                .map_err(|e| self.error(e))?;
            for running in normalizers {
                let (raw_tables, streams) = stream_columns(&running.streams);
                sqlx::query(
                    "INSERT INTO normalizer_versions \
                       (owner, normalizer, version, raw_tables, streams) \
                     VALUES ($1, $2, $3, $4, $5)",
                )
                .bind(owner.as_str())
                .bind(running.normalizer.as_str())
                .bind(stored_version(running.version))
                .bind(raw_tables)
                .bind(streams)
                .execute(&mut *tx)
                .await
                .map_err(|e| self.error(e))?;
            }
            if bumps.is_empty() && !is_created {
                continue;
            }

            // Start one run in place of the owner's unfinished version-bump runs.
            let streams = if is_created {
                None
            } else {
                bumped_streams(&bumps, &stored, normalizers)
            };
            let superseded = self.supersede_version_bump_runs(&mut tx, owner).await?;
            let trigger = ReplayTrigger::VersionBump {
                owner: owner.clone(),
                bumps: merged_bumps(superseded.bumps, bumps),
                streams: superseded
                    .streams
                    .zip(streams)
                    .map(|(superseded, streams)| &superseded | &streams),
            };
            runs.push(self.insert_replay(&mut tx, &trigger).await?.replay);
        }
        tx.commit().await.map_err(|e| self.error(e))?;
        Ok(runs)
    }

    /// Creates `owner`'s scan cursor of `table` on `tx` at `head`, the table's head, unless it
    /// has a row; whether it created the row.
    async fn create_scan_cursor(
        &self,
        tx: &mut sqlx::PgConnection,
        owner: &ExtId,
        table: RawTable,
        head: TableHead,
    ) -> Result<bool, PostgresError> {
        let key = CursorKey::Scan {
            owner: owner.clone(),
            table,
        };
        let done_hi = i64::try_from(head.block_max.unwrap_or(0)).map_err(|e| self.error(e))?;
        let created = sqlx::query(
            "INSERT INTO cursors (consumer, version, source_table, pass, source_table_uuid, done_hi) \
             VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT DO NOTHING",
        )
        .bind(key.consumer())
        .bind(key.stored_version())
        .bind(key.source_table())
        .bind(key.pass().as_str())
        .bind(head.uuid)
        .bind(done_hi)
        .execute(&mut *tx)
        .await
        .map_err(|e| self.error(e))?;
        Ok(created.rows_affected() > 0)
    }

    /// Supersedes `owner`'s unfinished version-bump runs on `tx` for a new one: drops their
    /// steps no try has begun, ends those with no begun step, clearing a waiting or low-disk
    /// stall but keeping a failing one, and returns what they left to do. A superseded run keeps
    /// its done steps and each step a try has begun, replaying or back to pending after a failed
    /// try, whose session may be swapped in part and whose saved turns its retry relinks, and ends
    /// once those steps are done. A kept failed step is retried after the new run's step for its
    /// session, so links of turns its try took stay stale until then.
    async fn supersede_version_bump_runs(
        &self,
        tx: &mut sqlx::PgConnection,
        owner: &ExtId,
    ) -> Result<SupersededRuns, PostgresError> {
        let superseded: Vec<BumpRunRow> = sqlx::query_as(
            "SELECT replay_id, normalizers, from_versions, to_versions, raw_tables, streams \
             FROM replays WHERE trigger = 'version_bump' AND owner = $1 AND ended_at IS NULL \
             ORDER BY replay_id FOR UPDATE",
        )
        .bind(owner.as_str())
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| self.error(e))?;
        let ids: Vec<i64> = superseded.iter().map(|run| run.replay_id).collect();

        // Each try raises a step's attempt, and only a hold before the try replays lowers it
        // again, so a pending step with an attempt above 0 is one a try began.
        sqlx::query(
            "DELETE FROM replay_steps WHERE replay_id = ANY($1) AND state = 'pending' \
             AND attempt = 0",
        )
        .bind(&ids)
        .execute(&mut *tx)
        .await
        .map_err(|e| self.error(e))?;
        // A run superseded before it listed its steps lists none.
        sqlx::query(
            "UPDATE replays r SET listed_at = coalesce(r.listed_at, now()), \
               ended_at = CASE WHEN NOT EXISTS ( \
                 SELECT 1 FROM replay_steps s WHERE s.replay_id = r.replay_id AND s.state <> 'done') \
               THEN now() END \
             WHERE r.replay_id = ANY($1)",
        )
        .bind(&ids)
        .execute(&mut *tx)
        .await
        .map_err(|e| self.error(e))?;
        // A run that ended here keeps no wait or low-disk stall, as any run that ends doesn't; a
        // failing one keeps its error.
        sqlx::query(
            "UPDATE replays SET stalled_since = NULL, stall_kind = NULL, stall_reason = NULL \
             WHERE replay_id = ANY($1) AND ended_at IS NOT NULL AND stall_kind <> $2",
        )
        .bind(&ids)
        .bind(ReplayStallKind::Failing.as_str())
        .execute(&mut *tx)
        .await
        .map_err(|e| self.error(e))?;

        let mut runs = SupersededRuns {
            bumps: Vec::new(),
            streams: Some(BTreeSet::new()),
        };
        for run in superseded {
            runs.bumps.extend(self.parse_bumps(
                run.normalizers,
                run.from_versions,
                run.to_versions,
            )?);
            let streams = run
                .raw_tables
                .zip(run.streams)
                .map(|(raw_tables, streams)| self.parse_streams(raw_tables, streams))
                .transpose()?;
            runs.streams = runs
                .streams
                .zip(streams)
                .map(|(runs, streams)| &runs | &streams);
        }
        Ok(runs)
    }

    /// The streams stored as `raw_tables` and `streams` columns ([`stream_columns`]).
    fn parse_streams(
        &self,
        raw_tables: Vec<String>,
        streams: Vec<String>,
    ) -> Result<RawStreams, PostgresError> {
        raw_tables
            .into_iter()
            .zip(streams)
            .map(|(raw_table, stream)| {
                Ok((
                    raw_table.parse().map_err(|e| self.error(e))?,
                    stream.parse().map_err(|e| self.error(e))?,
                ))
            })
            .collect()
    }

    /// Locks the cursors of `keys`, in one order every caller shares, waiting while a pass holds
    /// one, and reads each one's row under the lock.
    pub async fn lock_cursors(&self, keys: &[CursorKey]) -> Result<LockedCursors, PostgresError> {
        let mut sorted: Vec<&CursorKey> = keys.iter().collect();
        sorted.sort_by_cached_key(|key| LockKey::Cursor(key).to_string());
        let lock_keys: Vec<LockKey<'_>> = sorted.iter().map(|key| LockKey::Cursor(key)).collect();
        let lock = self.lock(&lock_keys).await?;
        let rows = self.cursors(keys).await?;
        Ok(LockedCursors { lock, rows })
    }

    /// Holds the settle passes' lock shared while a settle pass links those of `entries` still
    /// queued and of no session a replay is rewriting, as [`Self::due`] leaves such an entry out,
    /// and returns them in the hold; `None`, holding nothing, when none is left. A replay that
    /// marks a session while the lock is held waits for the pass to release it
    /// ([`Self::wait_for_settle_passes`]). Taken after a replay marked the session, the lock
    /// finds the mark; taken after a replay ended that removed the unit, it finds the entry gone,
    /// so no batch is linked for a unit the replay left without rows.
    pub async fn lock_settle_entries(
        &self,
        entries: Vec<QueueEntry>,
    ) -> Result<Option<SettleHold>, PostgresError> {
        let lock = self.lock_shared(LockKey::SettlePasses).await?;
        let tenants: Vec<Uuid> = entries.iter().map(|e| *e.tenant_id().as_uuid()).collect();
        let linkers: Vec<&str> = entries.iter().map(|e| e.linker().as_str()).collect();
        let versions: Vec<i32> = entries
            .iter()
            .map(|e| stored_version(e.linker_version()))
            .collect();
        let kinds: Vec<&str> = entries.iter().map(|e| e.unit().kind().as_str()).collect();
        let units: Vec<EventId> = entries.iter().map(|e| e.unit().id()).collect();
        let units: Vec<&[u8]> = units
            .iter()
            .map(|unit| unit.as_bytes().as_slice())
            .collect();
        let settleable: Vec<i64> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT e.i FROM unnest($1::uuid[], $2::text[], $3::int[], $4::text[], $5::bytea[]) \
               WITH ORDINALITY AS e(tenant_id, linker, linker_version, unit_kind, unit, i) \
             WHERE EXISTS (SELECT 1 FROM link_queue q \
               WHERE q.tenant_id = e.tenant_id AND q.linker = e.linker \
                 AND q.linker_version = e.linker_version AND q.unit_kind = e.unit_kind \
                 AND q.unit = e.unit AND NOT {REWRITTEN_SESSION}) \
             ORDER BY e.i"
        )))
        .bind(&tenants)
        .bind(&linkers)
        .bind(&versions)
        .bind(&kinds)
        .bind(&units)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        // `WITH ORDINALITY` counts from 1, in `entries`' order.
        let kept: Vec<QueueEntry> = (1..)
            .zip(entries)
            .filter(|(position, _)| settleable.binary_search(position).is_ok())
            .map(|(_, entry)| entry)
            .collect();
        if kept.is_empty() {
            lock.release().await?;
            return Ok(None);
        }
        Ok(Some(SettleHold {
            lock,
            entries: kept,
        }))
    }

    /// Holds the settle passes' lock shared while a bulk batch stores those of `sessions` of
    /// `tenant_id` no replay is rewriting, as [`Self::lock_settle_entries`] leaves out such a
    /// session's entry, and returns them in the hold, in `sessions`' order; `None`, holding
    /// nothing, when none is left. A replay that marks a session while the lock is held waits for
    /// the batch to release it ([`Self::wait_for_settle_passes`]); taken after the mark, the lock
    /// leaves the session out.
    pub async fn lock_bulk_sessions(
        &self,
        tenant_id: TenantId,
        sessions: &[SessionId],
    ) -> Result<Option<BulkHold>, PostgresError> {
        let lock = self.lock_shared(LockKey::SettlePasses).await?;
        let units: Vec<&[u8]> = sessions
            .iter()
            .map(|session| session.as_bytes().as_slice())
            .collect();
        let kept: Vec<i64> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT q.i FROM (SELECT $1::uuid AS tenant_id, u.session, u.i \
               FROM unnest($2::bytea[]) WITH ORDINALITY AS u(session, i)) q \
             WHERE NOT {REWRITTEN_SESSION} ORDER BY q.i"
        )))
        .bind(tenant_id.as_uuid())
        .bind(&units)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        // `WITH ORDINALITY` counts from 1, in `sessions`' order.
        let kept: Box<[SessionId]> = (1..)
            .zip(sessions)
            .filter(|(position, _)| kept.binary_search(position).is_ok())
            .map(|(_, &session)| session)
            .collect();
        if kept.is_empty() {
            lock.release().await?;
            return Ok(None);
        }
        Ok(Some(BulkHold {
            lock,
            sessions: kept,
        }))
    }

    /// Waits until every settle pass that was linking an entry when the call began is done with
    /// it. A replay calls it once its step is marked, so no pass links the session from rows the
    /// replay is rewriting.
    pub async fn wait_for_settle_passes(&self) -> Result<(), PostgresError> {
        self.exclude_settle_passes().await?.release().await
    }

    /// Excludes other servers' replay passes through the last write of this pass. Otherwise a
    /// second server could submit a rewrite after the first checked for pending mutations.
    pub async fn lock_replay_pass(&self) -> Result<PassHold, PostgresError> {
        Ok(PassHold {
            lock: self.lock(&[LockKey::ReplayPass]).await?,
        })
    }

    /// Holds the settle passes' lock alone while a mutation that removes rows is submitted: waits
    /// for every statement that may delete superseded batches, and holds new ones off until
    /// released, so each delete ends before the mutation or finds it pending
    /// ([`ClickHouse::wait_for_row_removals`]).
    pub async fn exclude_settle_passes(&self) -> Result<PassHold, PostgresError> {
        Ok(PassHold {
            lock: self.lock(&[LockKey::SettlePasses]).await?,
        })
    }

    /// Holds the settle passes' lock shared while a statement of days settles.
    pub async fn share_settle_passes(&self) -> Result<PassHold, PostgresError> {
        Ok(PassHold {
            lock: self.lock_shared(LockKey::SettlePasses).await?,
        })
    }

    /// Holds the monitor runs' lock alone, for one swap: waits for every monitor run reading
    /// ClickHouse now, and holds new ones off until released.
    pub async fn exclude_monitor_runs(&self) -> Result<ExcludedMonitorRuns, PostgresError> {
        Ok(ExcludedMonitorRuns {
            lock: self.lock(&[LockKey::MonitorRuns]).await?,
        })
    }

    /// Creates a run of `trigger`; a session's run lists its one step at once. Fails on a version
    /// bump whose versions are equal.
    pub async fn start_replay(
        &self,
        trigger: &ReplayTrigger,
    ) -> Result<StartedReplay, PostgresError> {
        let mut tx = self.pool.begin().await.map_err(|e| self.error(e))?;
        let replay = self.start_replay_in(&mut tx, trigger).await?;
        tx.commit().await.map_err(|e| self.error(e))?;
        Ok(replay)
    }

    /// [`Self::start_replay`] on `tx`.
    pub(crate) async fn start_replay_in(
        &self,
        tx: &mut sqlx::PgConnection,
        trigger: &ReplayTrigger,
    ) -> Result<StartedReplay, PostgresError> {
        let replay = self.insert_replay(tx, trigger).await?;
        if let ReplayTrigger::Session {
            tenant_id,
            harness,
            session_id,
        } = trigger
        {
            let step = ReplayStep::Session {
                tenant_id: *tenant_id,
                harness: harness.clone(),
                session_id: *session_id,
            };
            self.list_steps_in(tx, replay.replay, &[step]).await?;
        }
        Ok(replay)
    }

    /// Inserts a run of `trigger` on `tx`, its steps not listed yet.
    pub(crate) async fn insert_replay(
        &self,
        tx: &mut sqlx::PgConnection,
        trigger: &ReplayTrigger,
    ) -> Result<StartedReplay, PostgresError> {
        let (bumps, streams) = match trigger {
            ReplayTrigger::VersionBump { bumps, streams, .. } => {
                (Some(bumps.as_slice()), streams.as_ref())
            }
            ReplayTrigger::Session { .. }
            | ReplayTrigger::Owner { .. }
            | ReplayTrigger::All
            | ReplayTrigger::PurgeSession { .. }
            | ReplayTrigger::PurgeSecret => (None, None),
        };
        // Reading a run rebuilds its bumps through `Bump::new`, so a bump it wouldn't build is
        // refused here rather than stored.
        let unchanged = bumps.into_iter().flatten().find(|bump| {
            let BumpVersions {
                from_version,
                to_version,
            } = bump.versions();
            Bump::new(bump.normalizer().clone(), from_version, to_version).is_none()
        });
        if let Some(bump) = unchanged {
            return Err(self.error(UnchangedBumpError(bump.normalizer().clone())));
        }
        let normalizers: Option<Vec<&str>> = bumps.map(|bumps| {
            bumps
                .iter()
                .map(|bump| bump.normalizer().as_str())
                .collect()
        });
        let from_versions: Option<Vec<Option<i32>>> = bumps.map(|bumps| {
            bumps
                .iter()
                .map(|bump| bump.versions().from_version.map(stored_version))
                .collect()
        });
        let to_versions: Option<Vec<Option<i32>>> = bumps.map(|bumps| {
            bumps
                .iter()
                .map(|bump| bump.versions().to_version.map(stored_version))
                .collect()
        });
        let (raw_tables, streams) = streams.map(stream_columns).unzip();
        let (id, key): (i64, Uuid) = sqlx::query_as(
            "INSERT INTO replays \
               (trigger, owner, normalizers, from_versions, to_versions, raw_tables, streams) \
             VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING replay_id, run_key",
        )
        .bind(trigger.kind().as_str())
        .bind(trigger.owner().as_ref().map(ExtId::as_str))
        .bind(normalizers)
        .bind(from_versions)
        .bind(to_versions)
        .bind(raw_tables)
        .bind(streams)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| self.error(e))?;
        Ok(StartedReplay {
            replay: ReplayId(id),
            key: ReplayKey(key),
        })
    }

    /// The runs whose steps aren't listed yet, oldest first.
    pub async fn read_unlisted_replays(&self) -> Result<Vec<UnlistedReplay>, PostgresError> {
        let rows: Vec<UnlistedRunRow> = sqlx::query_as(
            "SELECT replay_id, run_key, trigger, owner, raw_tables, streams FROM replays \
             WHERE listed_at IS NULL ORDER BY replay_id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        rows.into_iter()
            .map(|run| {
                Ok(UnlistedReplay {
                    replay: ReplayId(run.replay_id),
                    key: ReplayKey(run.run_key),
                    trigger: run.trigger.parse().map_err(|e| self.error(e))?,
                    owner: run
                        .owner
                        .map(|owner| owner.parse())
                        .transpose()
                        .map_err(|e| self.error(e))?,
                    streams: run
                        .raw_tables
                        .zip(run.streams)
                        .map(|(raw_tables, streams)| self.parse_streams(raw_tables, streams))
                        .transpose()?,
                })
            })
            .collect()
    }

    /// Whether any run, a purge's included, hasn't ended. The runner checks this on every
    /// poll and between rewrites, without needing the progress of each run's steps.
    pub async fn has_unfinished_replay(&self) -> Result<bool, PostgresError> {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM replays WHERE ended_at IS NULL)")
            .fetch_one(&self.pool)
            .await
            .map_err(|e| self.error(e))
    }

    /// Whether anything still needs the runner: a run that hasn't ended, an ended one
    /// [`Self::read_uncompacted_replays`] returns, or a file reading
    /// [`Self::read_due_readings`] returns.
    pub async fn has_replay_work(&self) -> Result<bool, PostgresError> {
        let sql = format!(
            "SELECT EXISTS (SELECT 1 FROM replays r WHERE r.ended_at IS NULL \
             OR (r.compacted_at IS NULL AND {ENDS_AT_LAST_STEP})) \
             OR EXISTS (SELECT 1 FROM file_readings WHERE {IS_DUE})"
        );
        sqlx::query_scalar(AssertSqlSafe(sql))
            .fetch_one(&self.pool)
            .await
            .map_err(|e| self.error(e))
    }

    /// The runs that haven't ended, oldest first.
    pub async fn read_unfinished_replays(&self) -> Result<Vec<ReplayRun>, PostgresError> {
        let sql = run_query("WHERE r.ended_at IS NULL ORDER BY r.replay_id");
        let rows: Vec<RunRow> = sqlx::query_as(AssertSqlSafe(sql))
            .fetch_all(&self.pool)
            .await
            .map_err(|e| self.error(e))?;
        rows.into_iter().map(|row| self.replay_run(row)).collect()
    }

    /// Every ended run but a purge's whose `compacted_at` is null, which
    /// [`Self::mark_replays_compacted`] sets, oldest first. A purge rewrites its own partitions
    /// before it ends.
    pub async fn read_uncompacted_replays(&self) -> Result<Vec<ReplayId>, PostgresError> {
        let sql = format!(
            "SELECT r.replay_id FROM replays r \
             WHERE r.ended_at IS NOT NULL AND r.compacted_at IS NULL AND {ENDS_AT_LAST_STEP} \
             ORDER BY r.replay_id"
        );
        let ids: Vec<i64> = sqlx::query_scalar(AssertSqlSafe(sql))
            .fetch_all(&self.pool)
            .await
            .map_err(|e| self.error(e))?;
        Ok(ids.into_iter().map(ReplayId).collect())
    }

    /// Sets `compacted_at` on `replays`, once the runner has rewritten every partition holding
    /// dead rows.
    pub async fn mark_replays_compacted(&self, replays: &[ReplayId]) -> Result<(), PostgresError> {
        let ids: Vec<i64> = replays.iter().map(|replay| replay.0).collect();
        sqlx::query("UPDATE replays SET compacted_at = now() WHERE replay_id = ANY($1)")
            .bind(ids)
            .execute(&self.pool)
            .await
            .map_err(|e| self.error(e))?;
        Ok(())
    }

    /// Runs of every trigger, ended or not, newest first, at most `limit` of them, those whose
    /// row id is below `before` when given.
    pub async fn read_newest_replays(
        &self,
        before: Option<u64>,
        limit: u32,
    ) -> Result<Vec<ReplayRun>, PostgresError> {
        let before = before
            .map(i64::try_from)
            .transpose()
            .map_err(|e| self.error(e))?;
        let sql = run_query(
            "WHERE $1::bigint IS NULL OR r.replay_id < $1 ORDER BY r.replay_id DESC LIMIT $2",
        );
        let rows: Vec<RunRow> = sqlx::query_as(AssertSqlSafe(sql))
            .bind(before)
            .bind(i64::from(limit))
            .fetch_all(&self.pool)
            .await
            .map_err(|e| self.error(e))?;
        rows.into_iter().map(|row| self.replay_run(row)).collect()
    }

    /// The bumps a run stores as its `normalizers`, `from_versions` and `to_versions` columns.
    fn parse_bumps(
        &self,
        normalizers: Vec<String>,
        from_versions: Vec<Option<i32>>,
        to_versions: Vec<Option<i32>>,
    ) -> Result<Vec<Bump>, PostgresError> {
        normalizers
            .into_iter()
            .zip(from_versions.into_iter().zip(to_versions))
            .map(|(normalizer, (from, to))| {
                let normalizer: NormalizerId = normalizer.parse().map_err(|e| self.error(e))?;
                let from_version = from
                    .map(u32::try_from)
                    .transpose()
                    .map_err(|e| self.error(e))?;
                let to_version = to
                    .map(u32::try_from)
                    .transpose()
                    .map_err(|e| self.error(e))?;
                Bump::new(normalizer.clone(), from_version, to_version)
                    .ok_or_else(|| self.error(UnchangedBumpError(normalizer)))
            })
            .collect()
    }

    /// The run `row` holds.
    fn replay_run(&self, row: RunRow) -> Result<ReplayRun, PostgresError> {
        let RunRow {
            replay_id,
            run_key,
            trigger,
            owner,
            normalizers,
            from_versions,
            to_versions,
            steps_done,
            steps_total,
            started_at,
            ended_at,
            stalled_since,
            stall_kind,
            stall_reason,
            replaying_tenant,
            replaying_session,
        } = row;
        let bumps = self.parse_bumps(
            normalizers.unwrap_or_default(),
            from_versions.unwrap_or_default(),
            to_versions.unwrap_or_default(),
        )?;
        let replaying = match (replaying_tenant, replaying_session) {
            (Some(tenant), Some(session)) => Some(ReplayingSession {
                tenant_id: TenantId::from_uuid(tenant),
                session_id: self.parse_session_id(session)?,
            }),
            _ => None,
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
        Ok(ReplayRun {
            key: ReplayKey(run_key),
            row_id: u64::try_from(replay_id).map_err(|e| self.error(e))?,
            trigger: trigger.parse().map_err(|e| self.error(e))?,
            owner: owner
                .map(|owner| owner.parse())
                .transpose()
                .map_err(|e| self.error(e))?,
            bumps,
            steps_done: u64::try_from(steps_done).map_err(|e| self.error(e))?,
            steps_total: steps_total
                .map(u64::try_from)
                .transpose()
                .map_err(|e| self.error(e))?,
            started_at,
            ended_at,
            stall,
            replaying,
        })
    }

    /// Where each of `sessions` of `tenant`, each with its harness, stands in a run that hasn't
    /// ended, with the run: pending or replaying in a run that lists its step, and pending in
    /// each run of its harness, or of every owner, that hasn't listed its steps yet; a secret
    /// purge marks only the sessions its matches sit in, once it lists them. A session no such
    /// run will replay is absent. A session in several runs shows the one replaying it, else the
    /// oldest.
    pub async fn read_session_replays(
        &self,
        tenant: TenantId,
        sessions: &[(SessionId, HarnessKind)],
    ) -> Result<BTreeMap<SessionId, SessionReplay>, PostgresError> {
        let (ids, harnesses): (Vec<&[u8]>, Vec<&str>) = sessions
            .iter()
            .map(|(id, harness)| (id.as_bytes().as_slice(), harness.as_str()))
            .unzip();
        // One statement, so each session's state and its run come from one snapshot. Each run's
        // columns are read once, however many of the sessions it marks.
        let runs = run_query("WHERE r.replay_id IN (SELECT replay_id FROM shown)");
        let sql = format!(
            "WITH marks AS ( \
               SELECT session_id, state, replay_id FROM replay_steps \
               WHERE tenant_id = $1 AND session_id = ANY($2) AND state <> 'done' \
               UNION ALL \
               SELECT a.session_id, 'pending', u.replay_id \
               FROM unnest($2::bytea[], $3::text[]) AS a (session_id, owner) \
               JOIN replays u ON u.listed_at IS NULL \
                 AND (u.trigger = 'all' OR u.owner = a.owner)), \
             shown AS ( \
               SELECT DISTINCT ON (k.session_id) k.session_id, k.state, k.replay_id \
               FROM marks k JOIN replays r USING (replay_id) WHERE r.ended_at IS NULL \
               ORDER BY k.session_id, k.state = 'replaying' DESC, k.replay_id), \
             runs AS MATERIALIZED ({runs}) \
             SELECT k.session_id, k.state, u.* FROM shown k JOIN runs u USING (replay_id)"
        );
        let rows: Vec<SessionRunRow> = sqlx::query_as(AssertSqlSafe(sql))
            .bind(tenant.as_uuid())
            .bind(ids)
            .bind(harnesses)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| self.error(e))?;
        rows.into_iter()
            .map(
                |SessionRunRow {
                     session_id,
                     state,
                     run,
                 }| {
                    let replay = SessionReplay {
                        run: self.replay_run(run)?,
                        state: state.parse().map_err(|e| self.error(e))?,
                    };
                    Ok((self.parse_session_id(session_id)?, replay))
                },
            )
            .collect()
    }

    /// The session id stored as `bytes`.
    pub(crate) fn parse_session_id(&self, bytes: Vec<u8>) -> Result<SessionId, PostgresError> {
        let bytes: [u8; 16] = bytes
            .try_into()
            .map_err(|_| self.error(SessionBytesError))?;
        Ok(SessionId::from_bytes(bytes))
    }

    /// Lists `replay`'s steps, in replay order; a run with no steps but a purge's ends at once.
    pub async fn list_steps(
        &self,
        replay: ReplayId,
        steps: &[ReplayStep],
    ) -> Result<(), PostgresError> {
        let mut tx = self.pool.begin().await.map_err(|e| self.error(e))?;
        self.list_steps_in(&mut tx, replay, steps).await?;
        tx.commit().await.map_err(|e| self.error(e))
    }

    pub(crate) async fn list_steps_in(
        &self,
        tx: &mut sqlx::PgConnection,
        replay: ReplayId,
        steps: &[ReplayStep],
    ) -> Result<(), PostgresError> {
        // Listing is progress past a failed listing, so the run's stall clears as a step's does.
        let listed = format!(
            "UPDATE replays r SET listed_at = now(), \
               stalled_since = NULL, stall_kind = NULL, stall_reason = NULL, \
               ended_at = CASE WHEN $2 AND {ENDS_AT_LAST_STEP} THEN now() END \
             WHERE r.replay_id = $1"
        );
        let query = if let [
            ReplayStep::Session {
                tenant_id,
                harness,
                session_id,
            },
        ] = steps
        {
            // A session replay or purge always lists one session. Save the round trip and
            // the array bindings by listing its step in the same statement.
            sqlx::query(AssertSqlSafe(format!(
                "WITH step AS (INSERT INTO replay_steps \
                    (replay_id, ordinal, tenant_id, owner, session_id) VALUES ($1, 0, $3, $4, $5)) \
                 {listed}"
            )))
            .bind(replay.0)
            .bind(false)
            .bind(tenant_id.as_uuid())
            .bind(harness.as_str())
            .bind(session_id.as_bytes().as_slice())
        } else {
            self.insert_steps(tx, replay, steps).await?;
            sqlx::query(AssertSqlSafe(listed))
                .bind(replay.0)
                .bind(steps.is_empty())
        };
        query.execute(tx).await.map_err(|e| self.error(e))?;
        Ok(())
    }

    /// Inserts `steps` in bounded batches, preserving their positions across inserts.
    async fn insert_steps(
        &self,
        tx: &mut sqlx::PgConnection,
        replay: ReplayId,
        steps: &[ReplayStep],
    ) -> Result<(), PostgresError> {
        // Bound the arrays even when every step carries STEP_BLOCKS block numbers.
        const STEPS_PER_INSERT: usize = 1024;
        for (index, batch) in steps.chunks(STEPS_PER_INSERT).enumerate() {
            let first_ordinal =
                i32::try_from(index * STEPS_PER_INSERT).map_err(|e| self.error(e))?;
            let mut tenants = Vec::with_capacity(batch.len());
            let mut owners = Vec::with_capacity(batch.len());
            let mut sessions = Vec::with_capacity(batch.len());
            let mut tables = Vec::with_capacity(batch.len());
            // Postgres arrays are rectangular. Keep variable-length block lists as slices
            // of one array, with one-based inclusive bounds.
            let mut first_positions = Vec::with_capacity(batch.len());
            let mut last_positions = Vec::with_capacity(batch.len());
            let mut block_numbers = Vec::new();
            for step in batch {
                tenants.push(*step.tenant_id().as_uuid());
                owners.push(step.owner());
                first_positions
                    .push(i32::try_from(block_numbers.len() + 1).map_err(|e| self.error(e))?);
                match step {
                    ReplayStep::Session { session_id, .. } => {
                        sessions.push(Some(session_id.as_bytes().as_slice()));
                        tables.push(None);
                    }
                    ReplayStep::Blocks {
                        raw_table, blocks, ..
                    } => {
                        sessions.push(None);
                        tables.push(Some(raw_table.as_str()));
                        for &block in blocks {
                            block_numbers.push(i64::try_from(block).map_err(|e| self.error(e))?);
                        }
                    }
                }
                last_positions.push(i32::try_from(block_numbers.len()).map_err(|e| self.error(e))?);
            }
            sqlx::query(
                "INSERT INTO replay_steps (replay_id, ordinal, tenant_id, owner, session_id, raw_table, blocks, source_is_unread) \
                 SELECT $1, $2::int + ord - 1, tenant, owner, session_id, raw_table, \
                        CASE WHEN raw_table IS NOT NULL THEN ($9::bigint[])[first_position:last_position] END, \
                        raw_table IS NOT NULL \
                 FROM unnest($3::uuid[], $4::text[], $5::bytea[], $6::text[], $7::int[], $8::int[]) \
                    WITH ORDINALITY AS s(tenant, owner, session_id, raw_table, first_position, last_position, ord)",
            )
            .bind(replay.0)
            .bind(first_ordinal)
            .bind(tenants)
            .bind(owners)
            .bind(sessions)
            .bind(tables)
            .bind(first_positions)
            .bind(last_positions)
            .bind(block_numbers)
            .execute(&mut *tx)
            .await
            .map_err(|e| self.error(e))?;
        }
        Ok(())
    }

    /// Begins the next steps to replay, in ordinal order. The first is chosen as one step: a step
    /// still replaying first, so a try that a stop cut off, or one that waits for a live pass's
    /// saved plan, is retried before any other step touches its session; then, of the steps not
    /// done in listed runs that haven't ended, the one earliest in its run's queue across every
    /// listed run, the oldest run's on a tie, so a run listed behind a long one, such as another
    /// owner's version bump or a purge's one step, starts at once, takes every turn until its queue
    /// position catches up with the other runs', and then the runs alternate; held and failed steps
    /// only once no other step is left, the longest held first, so a step that waits for its scan
    /// or fails on every try holds back no other one. A step still replaying begins again with
    /// every other step of its run still replaying, its batch. A replay's session step neither held
    /// nor replaying begins with the session steps after it in its run's queue, of its tenant and
    /// harness and neither held nor replaying, up to `sessions_max` steps in all: one batch, which
    /// a step's try replays together. Any other step begins alone, so a failed step is retried
    /// without the others of its batch. Raises each step's attempt and marks it replaying, so live
    /// passes leave its session's rows to the replay from their next lock on. `None` when no step
    /// in `scope` is left. Begun steps that make no batch ([`QueuedBatch`]) are demoted, as a failed batch is,
    /// and are an error.
    pub async fn begin_next_batch(
        &self,
        sessions_max: NonZeroU32,
        scope: BatchScope,
    ) -> Result<Option<QueuedBatch>, PostgresError> {
        let rows: Vec<BegunStepRow> = sqlx::query_as(
            "WITH head AS ( \
               SELECT q.replay_id, q.ordinal, q.state, q.held_at, q.tenant_id, q.owner, \
                 q.session_id, p.trigger \
               FROM replay_steps q JOIN replays p USING (replay_id) \
               WHERE p.ended_at IS NULL AND q.state <> 'done' \
                 AND ($2 OR p.trigger = 'purge_session') \
               ORDER BY q.state = 'replaying' DESC, q.held_at NULLS FIRST, q.ordinal, q.replay_id \
               LIMIT 1), \
             batch AS ( \
               SELECT replay_id, ordinal FROM head \
               UNION SELECT q.replay_id, q.ordinal FROM replay_steps q JOIN head h USING (replay_id) \
                 WHERE h.state = 'replaying' AND q.state = 'replaying' \
               UNION (SELECT q.replay_id, q.ordinal FROM replay_steps q JOIN head h USING (replay_id) \
                 WHERE h.state = 'pending' AND h.held_at IS NULL AND h.session_id IS NOT NULL \
                   AND h.trigger <> 'purge_session' \
                   AND q.state = 'pending' AND q.held_at IS NULL AND q.session_id IS NOT NULL \
                   AND q.tenant_id = h.tenant_id AND q.owner = h.owner AND q.ordinal > h.ordinal \
                 ORDER BY q.ordinal LIMIT $1 - 1)) \
             UPDATE replay_steps s SET attempt = s.attempt + 1, state = 'replaying' \
             FROM replays r, batch b \
             WHERE r.replay_id = s.replay_id AND s.replay_id = b.replay_id AND s.ordinal = b.ordinal \
             RETURNING s.replay_id, r.run_key, r.trigger, s.ordinal, s.attempt, s.tenant_id, \
               s.owner, s.session_id, s.raw_table, s.blocks",
        )
        .bind(i64::from(sessions_max.get()))
        .bind(scope == BatchScope::Any)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        let steps = rows
            .into_iter()
            .map(|row| self.queued_step(row))
            .collect::<Result<Vec<_>, _>>()?;
        match QueuedBatch::of(steps) {
            Ok(batch) => Ok(batch),
            Err(mixed) => {
                // Held, each is begun again alone, a batch of one, so none holds back the runs.
                self.fail_steps(&mixed.steps, &mixed.to_string()).await?;
                Err(self.error(mixed))
            }
        }
    }

    /// The step `row` of [`Self::begin_next_batch`] began.
    fn queued_step(&self, row: BegunStepRow) -> Result<QueuedStep, PostgresError> {
        let BegunStepRow {
            replay_id,
            run_key,
            trigger,
            ordinal,
            attempt,
            tenant_id,
            owner,
            session_id,
            raw_table,
            blocks,
        } = row;
        let tenant_id = TenantId::from_uuid(tenant_id);
        let step = match session_id {
            Some(session) => ReplayStep::Session {
                tenant_id,
                harness: owner.parse().map_err(|e| self.error(e))?,
                session_id: self.parse_session_id(session)?,
            },
            None => ReplayStep::Blocks {
                tenant_id,
                owner: owner.parse().map_err(|e| self.error(e))?,
                raw_table: raw_table
                    .unwrap_or_default()
                    .parse()
                    .map_err(|e| self.error(e))?,
                blocks: blocks
                    .unwrap_or_default()
                    .into_iter()
                    .map(u64::try_from)
                    .collect::<Result<_, _>>()
                    .map_err(|e| self.error(e))?,
            },
        };
        Ok(QueuedStep {
            replay: ReplayId(replay_id),
            key: ReplayKey(run_key),
            trigger: trigger.parse().map_err(|e| self.error(e))?,
            ordinal: u32::try_from(ordinal).map_err(|e| self.error(e))?,
            attempt: u32::try_from(attempt).map_err(|e| self.error(e))?,
            step,
        })
    }

    /// Adds `found`, the turns each turn linker links of each session that a try of `batch`
    /// found before its delete, to those its earlier tries found, and returns them all, by
    /// session and linker: an entry for each step's session, empty when no try found a turn of
    /// it.
    pub async fn save_linked_turns(
        &self,
        batch: &SessionBatch,
        found: &BTreeMap<SessionId, LinkedTurns>,
    ) -> Result<BTreeMap<SessionId, LinkedTurns>, PostgresError> {
        let StepKeys { replays, ordinals } = self.step_keys(batch.steps())?;
        // Each found turn, under its step's key.
        let mut turn_keys = StepKeys {
            replays: Vec::new(),
            ordinals: Vec::new(),
        };
        let (mut linkers, mut turns): (Vec<&str>, Vec<&[u8]>) = (Vec::new(), Vec::new());
        for ((session_id, &replay), &ordinal) in
            batch.sessions().iter().zip(&replays).zip(&ordinals)
        {
            for (linker, linked) in found.get(session_id).into_iter().flatten() {
                for turn in linked {
                    turn_keys.replays.push(replay);
                    turn_keys.ordinals.push(ordinal);
                    linkers.push(linker.as_str());
                    turns.push(turn.as_bytes().as_slice());
                }
            }
        }
        let rows: Vec<SavedTurnsRow> = sqlx::query_as(
            "UPDATE replay_steps s SET turn_linkers = m.linkers, linked_turns = m.turns \
             FROM (SELECT k.replay_id, k.ordinal, \
                     coalesce(array_agg(u.linker ORDER BY u.linker, u.turn) \
                       FILTER (WHERE u.linker IS NOT NULL), '{}') AS linkers, \
                     coalesce(array_agg(u.turn ORDER BY u.linker, u.turn) \
                       FILTER (WHERE u.linker IS NOT NULL), '{}') AS turns \
                   FROM unnest($1::bigint[], $2::int[]) AS k (replay_id, ordinal) \
                   LEFT JOIN ( \
                     SELECT q.replay_id, q.ordinal, t.linker, t.turn FROM replay_steps q, \
                       unnest(q.turn_linkers, q.linked_turns) AS t (linker, turn) \
                     WHERE (q.replay_id, q.ordinal) IN ( \
                       SELECT * FROM unnest($1::bigint[], $2::int[])) \
                     UNION SELECT * FROM unnest($3::bigint[], $4::int[], $5::text[], $6::bytea[]) \
                   ) AS u ON u.replay_id = k.replay_id AND u.ordinal = k.ordinal \
                   GROUP BY k.replay_id, k.ordinal) m \
             WHERE s.replay_id = m.replay_id AND s.ordinal = m.ordinal \
             RETURNING s.session_id, s.turn_linkers, s.linked_turns",
        )
        .bind(replays)
        .bind(ordinals)
        .bind(turn_keys.replays)
        .bind(turn_keys.ordinals)
        .bind(linkers)
        .bind(turns)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        let mut saved: BTreeMap<SessionId, LinkedTurns> = BTreeMap::new();
        for SavedTurnsRow {
            session_id,
            turn_linkers,
            linked_turns,
        } in rows
        {
            let session = saved.entry(self.parse_session_id(session_id)?).or_default();
            for (linker, turn) in turn_linkers.into_iter().zip(linked_turns) {
                let turn: [u8; 16] = turn.try_into().map_err(|_| self.error(TurnBytesError))?;
                session
                    .entry(linker.parse().map_err(|e| self.error(e))?)
                    .or_default()
                    .insert(TurnId::from_bytes(turn));
            }
        }
        Ok(saved)
    }

    /// Pins an unread block step to `source_table_uuid` and returns its recorded identity on
    /// every retry. Without a pin or durable unread proof, returns `None`: any earlier staging
    /// or partial swap cannot be attributed to the current raw table.
    pub async fn pin_block_source(
        &self,
        step: &QueuedStep,
        source_table_uuid: Uuid,
    ) -> Result<Option<Uuid>, PostgresError> {
        let ordinal = i32::try_from(step.ordinal).map_err(|e| self.error(e))?;
        sqlx::query_scalar(
            "UPDATE replay_steps SET source_table_uuid = coalesce(source_table_uuid, $3), \
                 source_is_unread = false \
             WHERE replay_id = $1 AND ordinal = $2 AND raw_table IS NOT NULL \
               AND (source_table_uuid IS NOT NULL OR source_is_unread) \
             RETURNING source_table_uuid",
        )
        .bind(step.replay.0)
        .bind(ordinal)
        .bind(source_table_uuid)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| self.error(e))
    }

    /// Saves the tables, sessions and turns found before a block step's swap, retaining those saved
    /// by earlier tries, including sessions that no longer have a row. They stay excluded from
    /// settling until the step finishes, so a retry can requeue every refresh obligation.
    pub async fn save_block_sessions(
        &self,
        step: &QueuedStep,
        found: BTreeMap<SessionId, LinkedTurns>,
        mut tables: BTreeSet<CoreTable>,
    ) -> Result<BlockRefresh, PostgresError> {
        let ordinal = i32::try_from(step.ordinal).map_err(|e| self.error(e))?;
        let mut tx = self.pool.begin().await.map_err(|e| self.error(e))?;
        let (stored, prior): (String, Option<Vec<String>>) = sqlx::query_as(
            "SELECT block_sessions::text, block_tables FROM replay_steps \
             WHERE replay_id = $1 AND ordinal = $2 FOR UPDATE",
        )
        .bind(step.replay.0)
        .bind(ordinal)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| self.error(e))?;
        let mut saved: BTreeMap<SessionId, LinkedTurns> =
            serde_json::from_str(&stored).map_err(|e| self.error(e))?;
        if let Some(prior) = prior {
            for table in prior {
                tables.insert(table.parse().map_err(|e| self.error(e))?);
            }
        } else if !saved.is_empty() {
            // Earlier steps saved turns but no evidence of which session inputs disappeared.
            tables.extend(CoreTable::ALL);
        }
        for (session, linkers) in found {
            let saved = saved.entry(session).or_default();
            for (linker, turns) in linkers {
                saved.entry(linker).or_default().extend(turns);
            }
        }
        sqlx::query(
            "UPDATE replay_steps SET block_sessions = $3::jsonb, block_tables = $4 \
                     WHERE replay_id = $1 AND ordinal = $2",
        )
        .bind(step.replay.0)
        .bind(ordinal)
        .bind(serde_json::to_string(&saved).map_err(|e| self.error(e))?)
        .bind(
            tables
                .iter()
                .map(|table| table.as_str())
                .collect::<Vec<_>>(),
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| self.error(e))?;
        tx.commit().await.map_err(|e| self.error(e))?;
        Ok(BlockRefresh {
            linked: saved,
            tables,
        })
    }

    /// Marks `step`, a session purge's, done, with every step of its session not done yet in any
    /// run but another session purge's, so no step queued now replays or relinks the purged
    /// session; clears the stall of each run with a step so marked, and ends each run but a
    /// purge's whose steps are now all done. Stores the identities and block bounds in `heads`,
    /// captured together before deletes, as its reach ([`Self::read_purge_reach`]) in the same
    /// transaction. An absent table or empty head establishes no block bound.
    pub async fn finish_session_purge(
        &self,
        step: &QueuedStep,
        heads: &BTreeMap<RawTable, TableHead>,
    ) -> Result<(), PostgresError> {
        let ordinal = i32::try_from(step.ordinal).map_err(|e| self.error(e))?;
        let captured = heads
            .iter()
            .filter_map(|(table, head)| Some((table, head.uuid, head.block_max?)))
            .map(|(table, uuid, block)| Ok((table.as_str(), uuid, i64::try_from(block)?)))
            .collect::<Result<Vec<_>, std::num::TryFromIntError>>()
            .map_err(|e| self.error(e))?;
        let tables: Vec<&str> = captured.iter().map(|&(table, _, _)| table).collect();
        let uuids: Vec<Uuid> = captured.iter().map(|&(_, uuid, _)| uuid).collect();
        let blocks: Vec<i64> = captured.iter().map(|&(_, _, block)| block).collect();
        let mut tx = self.pool.begin().await.map_err(|e| self.error(e))?;
        sqlx::query(
            "UPDATE purges SET head_tables = $2, head_blocks = $3, head_uuids = $4 \
             WHERE replay_id = $1",
        )
        .bind(step.replay.0)
        .bind(tables)
        .bind(blocks)
        .bind(uuids)
        .execute(&mut *tx)
        .await
        .map_err(|e| self.error(e))?;
        // Another purge of the session keeps its step, so it counts and deletes what it finds.
        let sql = run_advance(
            "UPDATE replay_steps s SET state = 'done' FROM replay_steps p, replays r \
             WHERE p.replay_id = $1 AND p.ordinal = $2 AND s.tenant_id = p.tenant_id \
               AND s.session_id = p.session_id AND s.state <> 'done' \
               AND r.replay_id = s.replay_id \
               AND (s.replay_id = p.replay_id OR r.trigger <> 'purge_session') \
             RETURNING s.replay_id, s.ordinal",
        );
        sqlx::query(AssertSqlSafe(sql))
            .bind(step.replay.0)
            .bind(ordinal)
            .execute(&mut *tx)
            .await
            .map_err(|e| self.error(e))?;
        tx.commit().await.map_err(|e| self.error(e))
    }

    /// Marks `steps`, a batch of one run, done, clears the run's stall, and ends the run after
    /// its last step unless it is a purge's, which ends at its rewrite.
    pub async fn finish_steps(&self, steps: &[QueuedStep]) -> Result<(), PostgresError> {
        let StepKeys { replays, ordinals } = self.step_keys(steps)?;
        let sql = run_advance(
            "UPDATE replay_steps SET state = 'done' \
             WHERE (replay_id, ordinal) IN (SELECT * FROM unnest($1::bigint[], $2::int[])) \
             RETURNING replay_id, ordinal",
        );
        sqlx::query(AssertSqlSafe(sql))
            .bind(replays)
            .bind(ordinals)
            .execute(&self.pool)
            .await
            .map_err(|e| self.error(e))?;
        Ok(())
    }

    /// Each of `steps`' run and ordinal.
    fn step_keys(&self, steps: &[QueuedStep]) -> Result<StepKeys, PostgresError> {
        let ordinals = steps
            .iter()
            .map(|step| i32::try_from(step.ordinal).map_err(|e| self.error(e)))
            .collect::<Result<_, _>>()?;
        Ok(StepKeys {
            replays: steps.iter().map(|step| step.replay.0).collect(),
            ordinals,
        })
    }

    /// Records that listing `replay`'s steps or rewriting its purge's partitions failed with
    /// `error`, as the run's failing stall; the run keeps the time it stalled.
    pub async fn record_replay_failure(
        &self,
        replay: ReplayId,
        error: &str,
    ) -> Result<(), PostgresError> {
        let mut conn = self.pool.acquire().await.map_err(|e| self.error(e))?;
        self.record_stall_in(&mut conn, replay, ReplayStallKind::Failing, error)
            .await
    }

    /// Holds `step`, begun but not replayed, at the attempt it had before it began, behind every
    /// step not held and every step held before it, and records `wait`, what it waits for, as
    /// its run's waiting stall, so the run shows what holds it.
    pub async fn hold_step(&self, step: &QueuedStep, wait: &str) -> Result<(), PostgresError> {
        self.demote_steps(std::slice::from_ref(step), Demotion::Held, wait)
            .await
    }

    /// Demotes `steps`, a batch of one run whose try failed with `error`, at the attempts they
    /// took, behind every step not held and every step held before them, and records `error` as
    /// the run's failing stall. Their sessions are no longer marked, so live passes write their
    /// rows again until each is retried, alone. A step already done, whose try failed after it
    /// finished, stays done.
    pub async fn fail_steps(&self, steps: &[QueuedStep], error: &str) -> Result<(), PostgresError> {
        self.demote_steps(steps, Demotion::Failed, error).await
    }

    /// Returns `steps`, of one run, to pending, held from now, and records `reason` as the run's
    /// stall: a held step's waiting stall at the attempt it had before it began, a failed one's
    /// failing stall at the attempt it took. Leaves a step no longer replaying, such as one
    /// already done, as it is.
    async fn demote_steps(
        &self,
        steps: &[QueuedStep],
        demotion: Demotion,
        reason: &str,
    ) -> Result<(), PostgresError> {
        let Some(first) = steps.first() else {
            return Ok(());
        };
        // A held step replayed nothing, so it gives back the attempt it began with.
        let (kind, attempts_back): (ReplayStallKind, i32) = match demotion {
            Demotion::Held => (ReplayStallKind::Waiting, 1),
            Demotion::Failed => (ReplayStallKind::Failing, 0),
        };
        let StepKeys { replays, ordinals } = self.step_keys(steps)?;
        let mut tx = self.pool.begin().await.map_err(|e| self.error(e))?;
        let demoted = sqlx::query(
            "UPDATE replay_steps SET state = 'pending', attempt = attempt - $3, \
               held_at = clock_timestamp() \
             WHERE (replay_id, ordinal) IN (SELECT * FROM unnest($1::bigint[], $2::int[])) \
               AND state = 'replaying'",
        )
        .bind(replays)
        .bind(ordinals)
        .bind(attempts_back)
        .execute(&mut *tx)
        .await
        .map_err(|e| self.error(e))?
        .rows_affected();
        if demoted == 0 {
            return Ok(());
        }
        self.record_stall_in(&mut tx, first.replay, kind, reason)
            .await?;
        tx.commit().await.map_err(|e| self.error(e))
    }

    /// Records `wait`, what `step`, begun but not replayed, waits for, as its run's waiting
    /// stall, leaving the step replaying: its session stays marked, and the step is begun again
    /// before any step not begun.
    pub async fn wait_step(&self, step: &QueuedStep, wait: &str) -> Result<(), PostgresError> {
        let mut conn = self.pool.acquire().await.map_err(|e| self.error(e))?;
        self.record_stall_in(&mut conn, step.replay, ReplayStallKind::Waiting, wait)
            .await
    }

    /// Records `reason`, that ClickHouse lacks the runner's disk headroom, as the low-disk stall
    /// of each run not ended with a step not done whose stall is none, a wait or low disk, and
    /// returns the keys of those that had no low-disk stall before: a failing run keeps its error,
    /// a run with a low-disk stall already keeps its `since` and takes the new reason, and a
    /// session purge, which runs on a low disk, gets none.
    pub async fn record_low_disk_stalls(
        &self,
        reason: &str,
    ) -> Result<Vec<ReplayKey>, PostgresError> {
        let stalled: Vec<(Uuid, Option<String>)> = sqlx::query_as(
            "UPDATE replays r SET stalled_since = coalesce(stalled_since, now()), \
               stall_kind = $1, stall_reason = $2 \
             WHERE r.ended_at IS NULL AND (r.stall_kind IS NULL OR r.stall_kind IN ($1, $3)) \
               AND r.trigger <> 'purge_session' \
               AND EXISTS (SELECT 1 FROM replay_steps s \
                 WHERE s.replay_id = r.replay_id AND s.state <> 'done') \
             RETURNING r.run_key, old.stall_kind",
        )
        .bind(ReplayStallKind::LowDisk.as_str())
        .bind(reason)
        .bind(ReplayStallKind::Waiting.as_str())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        Ok(stalled
            .into_iter()
            .filter(|(_, was)| was.as_deref() != Some(ReplayStallKind::LowDisk.as_str()))
            .map(|(key, _)| ReplayKey(key))
            .collect())
    }

    /// Clears each run's low-disk stall, once ClickHouse has the runner's disk headroom again,
    /// and returns their keys.
    pub async fn clear_low_disk_stalls(&self) -> Result<Vec<ReplayKey>, PostgresError> {
        let cleared: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE replays SET stalled_since = NULL, stall_kind = NULL, stall_reason = NULL \
             WHERE stall_kind = $1 RETURNING run_key",
        )
        .bind(ReplayStallKind::LowDisk.as_str())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        Ok(cleared.into_iter().map(ReplayKey).collect())
    }

    /// Whether a run that builds sessions from their stored records, as a history import does, has
    /// a low-disk stall.
    pub async fn is_import_on_low_disk(&self) -> Result<bool, PostgresError> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM replays \
             WHERE ended_at IS NULL AND stall_kind = $1 AND trigger <> 'purge_secret')",
        )
        .bind(ReplayStallKind::LowDisk.as_str())
        .fetch_one(&self.pool)
        .await
        .map_err(|e| self.error(e))
    }

    async fn record_stall_in(
        &self,
        conn: &mut sqlx::PgConnection,
        replay: ReplayId,
        kind: ReplayStallKind,
        reason: &str,
    ) -> Result<(), PostgresError> {
        sqlx::query(
            "UPDATE replays SET stalled_since = coalesce(stalled_since, now()), stall_kind = $2, \
             stall_reason = $3 WHERE replay_id = $1",
        )
        .bind(replay.0)
        .bind(kind.as_str())
        .bind(reason)
        .execute(conn)
        .await
        .map_err(|e| self.error(e))?;
        Ok(())
    }

    /// The sessions of `harness` a replay is rewriting now, whose rows a live pass leaves out.
    pub async fn read_replaying_sessions(
        &self,
        harness: &HarnessKind,
    ) -> Result<BTreeSet<(TenantId, SessionId)>, PostgresError> {
        let rows: Vec<(Uuid, Vec<u8>)> = sqlx::query_as(
            "SELECT tenant_id, session_id FROM replay_steps \
             WHERE owner = $1 AND state = 'replaying' AND session_id IS NOT NULL",
        )
        .bind(harness.as_str())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        rows.into_iter()
            .map(|(tenant, session)| {
                Ok((TenantId::from_uuid(tenant), self.parse_session_id(session)?))
            })
            .collect()
    }
}

/// A settle pass's hold on the settle passes' lock while it links the entries the lock kept.
/// Dropped unreleased, it releases the lock on a task of its own.
#[derive(Debug)]
#[must_use = "the lock holds until released or dropped"]
pub struct SettleHold {
    lock: AdvisoryLock,
    entries: Vec<QueueEntry>,
}

impl SettleHold {
    /// The entries the pass may link while the hold lasts, in the order the lock was given them;
    /// never empty.
    pub fn entries(&self) -> &[QueueEntry] {
        &self.entries
    }

    /// Ends the hold.
    pub async fn release(self) -> Result<(), PostgresError> {
        self.lock.release().await
    }
}

/// A bulk batch's hold on the settle passes' lock while it stores the sessions the lock kept.
/// Dropped unreleased, it releases the lock on a task of its own.
#[derive(Debug)]
#[must_use = "the lock holds until released or dropped"]
pub struct BulkHold {
    lock: AdvisoryLock,
    sessions: Box<[SessionId]>,
}

impl BulkHold {
    /// The sessions the batch may store while the hold lasts, in the order the lock was given
    /// them; never empty.
    pub fn sessions(&self) -> &[SessionId] {
        &self.sessions
    }

    /// Ends the hold.
    pub async fn release(self) -> Result<(), PostgresError> {
        self.lock.release().await
    }
}

/// A replay or settle pass's advisory lock. Dropped unreleased, it releases the lock on a task
/// of its own.
#[derive(Debug)]
#[must_use = "the lock holds until released or dropped"]
pub struct PassHold {
    lock: AdvisoryLock,
}

impl PassHold {
    /// Releases the lock.
    pub async fn release(self) -> Result<(), PostgresError> {
        self.lock.release().await
    }
}

/// A swap's hold on the monitor runs' lock, alone. Dropped unreleased, it releases
/// the lock on a task of its own.
#[derive(Debug)]
#[must_use = "the lock holds until released or dropped"]
pub struct ExcludedMonitorRuns {
    lock: AdvisoryLock,
}

impl ExcludedMonitorRuns {
    /// Lets monitor runs read again.
    pub async fn release(self) -> Result<(), PostgresError> {
        self.lock.release().await
    }
}

/// Cursors a replay holds locked, with each one's row when it locked them. Dropped unreleased,
/// it releases the locks on a task of its own.
#[derive(Debug)]
#[must_use = "the locks hold until released or dropped"]
pub struct LockedCursors {
    lock: AdvisoryLock,
    rows: Vec<CursorRow>,
}

impl LockedCursors {
    /// Each locked cursor's row, read under the lock; a cursor with no row yet is absent.
    pub fn rows(&self) -> &[CursorRow] {
        &self.rows
    }

    /// Unlocks the cursors.
    pub async fn release(self) -> Result<(), PostgresError> {
        self.lock.release().await
    }
}

/// The statement that selects each run as [`RunRow`] reads it, from `replays r` joined to `m`,
/// the first session of the batch it replays now ([`REPLAYING_STEP`]), and its step counts `n`
/// ([`STEP_COUNTS`]), followed by `clauses`: its `WHERE`, and any `ORDER BY` and `LIMIT`.
fn run_query(clauses: &str) -> String {
    format!("SELECT {RUN_COLUMNS} FROM replays r {REPLAYING_STEP} {STEP_COUNTS} {clauses}")
}

/// The columns [`RunRow`] reads from the joins [`run_query`] makes.
const RUN_COLUMNS: &str = "r.replay_id, r.run_key, r.trigger, r.owner, r.normalizers, r.from_versions, \
     r.to_versions, n.steps_done, n.steps_total, r.started_at, r.ended_at, r.stalled_since, \
     r.stall_kind, r.stall_reason, m.tenant_id AS replaying_tenant, \
     m.session_id AS replaying_session";

/// The join of `n`, the step counts of the run `r`: its steps done, and all of them once it has
/// listed them.
pub(crate) const STEP_COUNTS: &str = "CROSS JOIN LATERAL ( \
     SELECT count(*) FILTER (WHERE state = 'done') AS steps_done, \
       CASE WHEN r.listed_at IS NOT NULL THEN count(*) END AS steps_total \
     FROM replay_steps WHERE replay_id = r.replay_id) n";

/// The statement that marks steps done with `marked`, an update of `replay_steps` that returns
/// the `replay_id` and `ordinal` of each step it marks: it also clears each such run's stall, and
/// ends it once its steps are all done, as [`ENDS_AT_LAST_STEP`] allows.
fn run_advance(marked: &str) -> String {
    // The statement's snapshot shows the marked steps as they were before.
    format!(
        "WITH marked AS ({marked}) \
         UPDATE replays r SET \
           stalled_since = NULL, stall_kind = NULL, stall_reason = NULL, \
           ended_at = CASE WHEN {ENDS_AT_LAST_STEP} AND NOT EXISTS ( \
             SELECT 1 FROM replay_steps s WHERE s.replay_id = r.replay_id AND s.state <> 'done' \
               AND (s.replay_id, s.ordinal) NOT IN (SELECT replay_id, ordinal FROM marked)) \
           THEN now() END \
         WHERE r.replay_id IN (SELECT replay_id FROM marked)"
    )
}

/// Whether the run `r` ends once no step is left to do: every run but a purge's, which ends when
/// its partitions are rewritten.
const ENDS_AT_LAST_STEP: &str = "r.trigger NOT IN ('purge_session', 'purge_secret')";

/// The join of `m`, the first session, in ordinal order, of the batch of the run `r` replaying
/// now; none between batches and for a group of records that name no session.
const REPLAYING_STEP: &str = "LEFT JOIN LATERAL ( \
     SELECT tenant_id, session_id FROM replay_steps \
     WHERE replay_id = r.replay_id AND state = 'replaying' AND session_id IS NOT NULL \
     ORDER BY ordinal LIMIT 1) m ON true";

/// Each normalizer whose running version in `running` differs from its version in `stored`,
/// the versions its owner's scans last mapped with: a changed one, one new to the owner and one
/// it no longer runs, in normalizer order.
fn version_bumps(
    stored: &BTreeMap<NormalizerId, StoredNormalizer>,
    running: &[RunningNormalizer],
) -> Vec<Bump> {
    let running: BTreeMap<&NormalizerId, u32> = running
        .iter()
        .map(|running| (&running.normalizer, running.version))
        .collect();
    let normalizers: BTreeSet<&NormalizerId> =
        running.keys().copied().chain(stored.keys()).collect();
    normalizers
        .into_iter()
        .filter_map(|normalizer| {
            Bump::new(
                normalizer.clone(),
                stored.get(normalizer).map(|stored| stored.version),
                running.get(normalizer).copied(),
            )
        })
        .collect()
}

/// The streams whose records `bumps` can map otherwise than the stored rows: those each bumped
/// normalizer reads in `running`, and those it read in `stored`, whose rows may have to go. `None`,
/// every stream, when `running` no longer reads one of them, since a run lists its steps by the
/// streams its owner reads.
fn bumped_streams(
    bumps: &[Bump],
    stored: &BTreeMap<NormalizerId, StoredNormalizer>,
    running: &[RunningNormalizer],
) -> Option<RawStreams> {
    let is_bumped = |id: &NormalizerId| bumps.iter().any(|bump| bump.normalizer() == id);
    let read_before = stored
        .iter()
        .filter(|(id, _)| is_bumped(id))
        .flat_map(|(_, stored)| &stored.streams);
    let read_now = running
        .iter()
        .filter(|running| is_bumped(&running.normalizer))
        .flat_map(|running| &running.streams);
    let bumped: RawStreams = read_before.chain(read_now).cloned().collect();

    let is_read = |stream| {
        running
            .iter()
            .any(|running| running.streams.contains(stream))
    };
    bumped.iter().all(is_read).then_some(bumped)
}

/// `streams` as the `raw_tables` and `streams` columns store them, in matching order.
pub(crate) fn stream_columns(streams: &RawStreams) -> (Vec<&str>, Vec<&str>) {
    streams
        .iter()
        .map(|(table, stream)| (table.as_str(), stream.as_str()))
        .unzip()
}

/// The bumps of a run that supersedes `superseded`, the bumps of its owner's unfinished runs,
/// oldest run first, with its own `bumps`: per normalizer, from the version its history was first
/// written with to the running one, the newest, leaving out a normalizer whose two are equal.
fn merged_bumps(superseded: Vec<Bump>, bumps: Vec<Bump>) -> Vec<Bump> {
    let mut merged: BTreeMap<NormalizerId, BumpVersions> = BTreeMap::new();
    for bump in superseded.into_iter().chain(bumps) {
        let versions = bump.versions();
        merged
            .entry(bump.normalizer().clone())
            .and_modify(|kept| kept.to_version = versions.to_version)
            .or_insert(versions);
    }
    merged
        .into_iter()
        .filter_map(|(normalizer, versions)| {
            let BumpVersions {
                from_version,
                to_version,
            } = versions;
            Bump::new(normalizer, from_version, to_version)
        })
        .collect()
}

/// The keys of some replay steps, as `bigint[]` and `int[]` parameters bind them: the `i`th
/// step's run is `replays[i]` and its ordinal `ordinals[i]`.
struct StepKeys {
    replays: Vec<i64>,
    ordinals: Vec<i32>,
}

/// A step [`Postgres::begin_next_batch`] began, with its run's key and trigger.
#[derive(FromRow)]
struct BegunStepRow {
    replay_id: i64,
    run_key: Uuid,
    trigger: String,
    ordinal: i32,
    attempt: i32,
    tenant_id: Uuid,
    owner: String,
    session_id: Option<Vec<u8>>,
    raw_table: Option<String>,
    blocks: Option<Vec<i64>>,
}

/// A session step's turns [`Postgres::save_linked_turns`] saved, as parallel arrays.
#[derive(FromRow)]
struct SavedTurnsRow {
    session_id: Vec<u8>,
    turn_linkers: Vec<String>,
    linked_turns: Vec<Vec<u8>>,
}

/// An unfinished version-bump run's bumps, as a newer bump of its owner supersedes it.
#[derive(FromRow)]
struct BumpRunRow {
    replay_id: i64,
    normalizers: Vec<String>,
    from_versions: Vec<Option<i32>>,
    to_versions: Vec<Option<i32>>,
    raw_tables: Option<Vec<String>>,
    streams: Option<Vec<String>>,
}

/// A run whose steps aren't listed yet.
#[derive(FromRow)]
struct UnlistedRunRow {
    replay_id: i64,
    run_key: Uuid,
    trigger: String,
    owner: Option<String>,
    raw_tables: Option<Vec<String>>,
    streams: Option<Vec<String>>,
}

/// What an owner's unfinished version-bump runs left for the run that supersedes them.
struct SupersededRuns {
    /// Their bumps, oldest run first.
    bumps: Vec<Bump>,
    /// The streams they replay; `None` when one replays every stream.
    streams: Option<RawStreams>,
}

/// A run, as [`RUN_COLUMNS`] selects it.
#[derive(FromRow)]
struct RunRow {
    replay_id: i64,
    run_key: Uuid,
    trigger: String,
    owner: Option<String>,
    normalizers: Option<Vec<String>>,
    from_versions: Option<Vec<Option<i32>>>,
    to_versions: Option<Vec<Option<i32>>>,
    steps_done: i64,
    steps_total: Option<i64>,
    started_at: DateTime<Utc>,
    ended_at: Option<DateTime<Utc>>,
    stalled_since: Option<DateTime<Utc>>,
    stall_kind: Option<String>,
    stall_reason: Option<String>,
    replaying_tenant: Option<Uuid>,
    replaying_session: Option<Vec<u8>>,
}

/// A session's state in a run, with the run, as [`Postgres::read_session_replays`] selects it.
#[derive(FromRow)]
struct SessionRunRow {
    session_id: Vec<u8>,
    state: String,
    #[sqlx(flatten)]
    run: RunRow,
}

/// A stored session id that isn't 16 bytes.
#[derive(Debug, thiserror::Error)]
#[error("a stored session id isn't 16 bytes")]
struct SessionBytesError;

/// A stored turn id that isn't 16 bytes.
#[derive(Debug, thiserror::Error)]
#[error("a stored turn id isn't 16 bytes")]
struct TurnBytesError;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// A partition of the stored steps with `data_rows`, `patch_rows` and `has_masked_rows`.
    fn patched(data_rows: u64, patch_rows: u64, has_masked_rows: bool) -> PatchedPartition {
        patched_in(
            PurgedTable::SessionStep,
            "20261102",
            data_rows,
            patch_rows,
            has_masked_rows,
        )
    }

    /// Partition `partition` of `table` with `data_rows`, `patch_rows` and `has_masked_rows`.
    fn patched_in(
        table: PurgedTable,
        partition: &str,
        data_rows: u64,
        patch_rows: u64,
        has_masked_rows: bool,
    ) -> PatchedPartition {
        PatchedPartition {
            partition: TablePartition {
                table,
                partition: PartitionId(partition.to_owned()),
            },
            data_rows,
            patch_rows,
            has_masked_rows,
        }
    }

    #[test]
    fn a_due_partition_brings_every_listed_partition_of_its_table_and_no_other_tables() {
        let (steps, lines) = (PurgedTable::SessionStep, PurgedTable::CallLine);
        let names = |partitions: BTreeSet<TablePartition>| -> Vec<(PurgedTable, String)> {
            partitions
                .into_iter()
                .map(|partition| (partition.table, partition.partition.0))
                .collect()
        };
        // None due: nothing to rewrite, however many are listed.
        assert_eq!(
            names(due_partitions(vec![
                patched_in(steps, "20261026", 100_000, 9_999, false),
                patched_in(lines, "202610", 100_000, 1, false),
            ])),
            []
        );
        // One due by its patch rows: its table's other listed partition goes with it, since its
        // patches would turn into masks; the other table's stays.
        assert_eq!(
            names(due_partitions(vec![
                patched_in(lines, "202610", 100_000, 1, false),
                patched_in(steps, "20261026", 100_000, 10_000, false),
                patched_in(steps, "20261102", 100_000, 1, false),
            ])),
            [
                (steps, "20261026".to_owned()),
                (steps, "20261102".to_owned())
            ]
        );
        // One due by its masks alone brings its table's others too.
        assert_eq!(
            names(due_partitions(vec![
                patched_in(lines, "202610", 17_182, 0, true),
                patched_in(lines, "202611", 100_000, 1, false),
            ])),
            [(lines, "202610".to_owned()), (lines, "202611".to_owned())]
        );
    }

    #[test]
    fn a_partition_is_due_once_its_patch_rows_reach_a_tenth_or_it_holds_masked_rows() {
        // No patch rows and no mask: nothing to rewrite.
        assert!(!patched(100_000, 0, false).is_due());
        // More patch rows than data rows, as merged patch parts can reach.
        assert!(patched(650_000, 1_590_000, false).is_due());
        // The threshold: a tenth of the data rows, and one row short of it.
        assert!(patched(100_000, 10_000, false).is_due());
        assert!(!patched(100_000, 9_999, false).is_due());
        // A cold partition whose patches another partition's rewrite applied: few patch rows
        // left, but masked rows in its data parts.
        assert!(patched(17_182, 0, true).is_due());
    }

    #[tokio::test]
    async fn no_run_begins_after_one_fails_and_every_begun_run_ends() {
        let (begun, ended) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let ended = &ended;
        // The first run fails at once and the others end a poll later, so it fails while the
        // first four are running.
        let at_once = NonZeroUsize::new(4).expect("4 is not zero");
        let result = run_until_first_failure((0..10).collect(), at_once, |item| {
            begun.fetch_add(1, Ordering::Relaxed);
            async move {
                if item == 0 {
                    return Err(item);
                }
                tokio::task::yield_now().await;
                ended.fetch_add(1, Ordering::Relaxed);
                Ok(item)
            }
        })
        .await;
        assert_eq!(result, Err(0));
        assert_eq!(begun.load(Ordering::Relaxed), 4);
        assert_eq!(ended.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn a_superseding_run_bumps_each_normalizer_from_its_oldest_version_to_its_newest() {
        let superseded = vec![changed("test.both", 1, 2), changed("test.older", 4, 5)];
        let bumps = vec![changed("test.both", 2, 3), changed("test.newer", 7, 8)];
        assert_eq!(
            merged_bumps(superseded, bumps),
            [
                changed("test.both", 1, 3),
                changed("test.newer", 7, 8),
                changed("test.older", 4, 5)
            ]
        );
    }

    #[test]
    fn a_superseding_run_leaves_out_a_normalizer_back_at_the_version_that_wrote_its_history() {
        let n = "test.n";
        // The superseded run's bump, the new start's and the merged one.
        let cases = [
            (changed(n, 1, 2), changed(n, 2, 1), None),
            (added(n, 1), removed(n, 1), None),
            (removed(n, 1), added(n, 1), None),
            (removed(n, 1), added(n, 2), Some(changed(n, 1, 2))),
            (added(n, 1), changed(n, 1, 2), Some(added(n, 2))),
            (changed(n, 1, 2), removed(n, 2), Some(removed(n, 1))),
        ];
        for (superseded, bump, merged) in cases {
            assert_eq!(
                merged_bumps(vec![superseded.clone()], vec![bump.clone()]),
                Vec::from_iter(merged),
                "{superseded:?} then {bump:?}"
            );
        }
    }

    fn changed(normalizer: &str, from_version: u32, to_version: u32) -> Bump {
        Bump::Changed {
            normalizer: normalizer.parse().expect("a valid id"),
            from_version,
            to_version,
        }
    }

    fn added(normalizer: &str, to_version: u32) -> Bump {
        Bump::Added {
            normalizer: normalizer.parse().expect("a valid id"),
            to_version,
        }
    }

    fn streams(names: &[&str]) -> RawStreams {
        names
            .iter()
            .map(|name| (RawTable::Logs, name.parse().expect("a valid stream")))
            .collect()
    }

    fn stored(normalizer: &str, version: u32, read: &[&str]) -> (NormalizerId, StoredNormalizer) {
        let streams = streams(read);
        (
            normalizer.parse().expect("a valid id"),
            StoredNormalizer { version, streams },
        )
    }

    fn running(normalizer: &str, version: u32, read: &[&str]) -> RunningNormalizer {
        RunningNormalizer {
            normalizer: normalizer.parse().expect("a valid id"),
            version,
            streams: streams(read),
        }
    }

    fn removed(normalizer: &str, from_version: u32) -> Bump {
        Bump::Removed {
            normalizer: normalizer.parse().expect("a valid id"),
            from_version,
        }
    }

    #[test]
    fn a_start_bumps_each_changed_new_and_removed_normalizer_and_no_other() {
        let stored = BTreeMap::from([
            stored("test.changed", 1, &[]),
            stored("test.kept", 2, &[]),
            stored("test.removed", 3, &[]),
        ]);
        let running = [
            running("test.changed", 2, &[]),
            running("test.kept", 2, &[]),
            running("test.new", 1, &[]),
        ];
        assert_eq!(
            version_bumps(&stored, &running),
            [
                changed("test.changed", 1, 2),
                added("test.new", 1),
                removed("test.removed", 3)
            ]
        );
        assert_eq!(
            version_bumps(&BTreeMap::new(), &running[..1]),
            [added("test.changed", 2)],
            "a harness with no stored versions bumps every normalizer"
        );
    }

    #[test]
    fn a_bump_replays_the_streams_its_normalizers_read_before_and_now() {
        let before = BTreeMap::from([
            stored("test.changed", 1, &["test.old"]),
            stored("test.kept", 1, &["test.old", "test.kept"]),
        ]);
        let now = [
            running("test.changed", 2, &["test.new"]),
            running("test.kept", 1, &["test.old", "test.kept"]),
        ];
        assert_eq!(
            bumped_streams(&[changed("test.changed", 1, 2)], &before, &now),
            Some(streams(&["test.old", "test.new"]))
        );

        // A removed normalizer's rows go, so the streams it read replay.
        assert_eq!(
            bumped_streams(&[removed("test.changed", 1)], &before, &now[1..]),
            Some(streams(&["test.old"]))
        );
        assert_eq!(
            bumped_streams(&[removed("test.kept", 1)], &before, &now[..1]),
            None,
            "no running normalizer reads test.kept, so no step would be listed for it"
        );
    }

    #[test]
    fn records_that_name_no_session_replay_in_groups_of_blocks_newest_first() {
        let owner: ExtId = "test-replay".parse().expect("a valid id");
        let tenant = |n| TenantId::from_uuid(Uuid::from_u128(n));
        let block = |tenant_id, raw_table, block| ListedBlock {
            tenant_id,
            raw_table,
            block,
        };
        // Two steps and two blocks of one tenant's logs, one block of its traces, and one of
        // another tenant's logs.
        let step = u64::try_from(STEP_BLOCKS).expect("a step's blocks fit");
        let blocks = (1..=2 * step + 2)
            .map(|n| block(tenant(1), RawTable::Logs, n))
            .chain([
                block(tenant(1), RawTable::Traces, 7),
                block(tenant(2), RawTable::Logs, 3),
            ])
            .collect();
        let groups: Vec<(TenantId, RawTable, Vec<u64>)> = block_steps(&owner, blocks)
            .into_iter()
            .map(|step| match step {
                ReplayStep::Blocks {
                    tenant_id,
                    raw_table,
                    blocks,
                    ..
                } => (tenant_id, raw_table, blocks.into_vec()),
                ReplayStep::Session { .. } => panic!("a block step"),
            })
            .collect();
        assert_eq!(
            groups,
            [
                (
                    tenant(1),
                    RawTable::Logs,
                    (step + 3..=2 * step + 2).collect()
                ),
                (tenant(1), RawTable::Logs, (3..=step + 2).collect()),
                (tenant(1), RawTable::Logs, vec![1, 2]),
                (tenant(1), RawTable::Traces, vec![7]),
                (tenant(2), RawTable::Logs, vec![3]),
            ]
        );
    }

    #[test]
    fn a_tables_swap_groups_its_sessions_in_order_within_the_byte_budget() {
        let [a, b, c, d] = [1_u8, 2, 3, 4].map(|n| SessionId::from_bytes([n; 16]));
        let scope = ReplayScope::Sessions {
            tenant_id: TenantId::from_uuid(Uuid::nil()),
            session_ids: Box::new([a, b, c, d]),
            streams: Box::new([]),
        };
        // `d` stages nothing: its stored rows go with the group before it.
        let staged = BTreeMap::from([(a, 10), (b, 10), (c, 30)]);
        let groups = |budget| -> Vec<Vec<SessionId>> {
            scope
                .swap_groups(&staged, budget)
                .into_iter()
                .map(|group| match group {
                    ReplayScope::Sessions { session_ids, .. } => session_ids.into_vec(),
                    ReplayScope::Sessionless { .. } | ReplayScope::ConnectorBlocks { .. } => {
                        panic!("a sessions scope")
                    }
                })
                .collect()
        };
        assert_eq!(groups(25), [vec![a, b], vec![c, d]]);
        // A session over the budget swaps alone.
        assert_eq!(groups(5), [vec![a], vec![b], vec![c, d]]);
        assert_eq!(groups(u64::MAX), [vec![a, b, c, d]]);
    }

    #[test]
    fn steps_begun_together_make_a_batch_only_of_one_run_tenant_and_harness() {
        let tenants = [1, 2].map(|n| TenantId::from_uuid(Uuid::from_u128(n)));
        let claude: HarnessKind = "claude-code".parse().expect("a valid kind");
        let codex: HarnessKind = "codex".parse().expect("a valid kind");
        let queued = |replay, ordinal, trigger, step| QueuedStep {
            replay: ReplayId(replay),
            key: ReplayKey(Uuid::from_u128(u128::from(replay.unsigned_abs()))),
            trigger,
            ordinal,
            attempt: 1,
            step,
        };
        let session = |tenant_id, harness: &HarnessKind, n: u8| ReplayStep::Session {
            tenant_id,
            harness: harness.clone(),
            session_id: SessionId::from_bytes([n; 16]),
        };
        let block_step = ReplayStep::Blocks {
            tenant_id: tenants[0],
            owner: ExtId::from(&claude),
            raw_table: RawTable::Logs,
            blocks: Box::new([7]),
        };
        let bump = ReplayTriggerKind::VersionBump;
        let a = queued(1, 0, bump, session(tenants[0], &claude, 1));
        let b = queued(1, 1, bump, session(tenants[0], &claude, 2));

        assert_eq!(QueuedBatch::of(Vec::new()).ok(), Some(None));
        let Ok(Some(QueuedBatch::Sessions(batch))) = QueuedBatch::of(vec![a.clone(), b]) else {
            panic!("a batch of sessions");
        };
        assert_eq!(
            (batch.tenant_id(), batch.harness(), batch.sessions()),
            (
                tenants[0],
                &claude,
                [1, 2].map(|n| SessionId::from_bytes([n; 16])).as_slice()
            )
        );
        let purge = queued(
            2,
            0,
            ReplayTriggerKind::PurgeSession,
            session(tenants[0], &claude, 1),
        );
        assert!(matches!(
            QueuedBatch::of(vec![purge.clone()]),
            Ok(Some(QueuedBatch::SessionPurge(_)))
        ));
        let alone = queued(1, 2, bump, block_step);
        assert!(matches!(
            QueuedBatch::of(vec![alone.clone()]),
            Ok(Some(QueuedBatch::Blocks(_)))
        ));
        for mixed in [
            vec![purge, a.clone()],
            vec![alone, a.clone()],
            vec![
                a.clone(),
                queued(1, 1, bump, session(tenants[1], &claude, 2)),
            ],
            vec![
                a.clone(),
                queued(1, 1, bump, session(tenants[0], &codex, 2)),
            ],
            vec![a, queued(3, 1, bump, session(tenants[0], &claude, 2))],
        ] {
            assert!(QueuedBatch::of(mixed).is_err());
        }
    }
}
