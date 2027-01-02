//! The Postgres client: tenants, cursors and the link queue.

mod locks;
mod set_aside;

pub use self::set_aside::SetAsideError;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use scry_query::{CompiledQuery, Param, ParamValue, Statement};
use scry_schema::{
    CoreRow, CoreTable, EventId, ExtId, LinkBatch, LinkerId, NormalizerId, RangeCountKey, RawTable,
    SessionId, TenantId, TurnId, Unit, UnitKind,
};
use serde::de::DeserializeOwned;
use sqlx::migrate::{AppliedMigration, Migrate, Migrator};
use sqlx::postgres::{PgArguments, PgConnectOptions, PgConnection, PgPool, PgPoolOptions};
use sqlx::{AssertSqlSafe, Connection, FromRow, Row};
use thiserror::Error;
use uuid::Uuid;

use crate::clickhouse::DaysBatch;
pub(crate) use crate::postgres::locks::AdvisoryLock;
use crate::postgres::locks::{LockMode, LockSession};
use crate::token::{DedupToken, pass_counts_token};
use crate::{
    BlockRange, ConsumerBatch, DatabaseName, InvalidStoredValueError, MigrateError, Password,
    PendingMigration, PostgresConfig, SourceTable, TableHead,
};

/// The Postgres migrations, embedded at build time.
pub(crate) static MIGRATOR: Migrator = sqlx::migrate!("./migrations/postgres");

/// The statement that takes a transaction's advisory lock on a key alone, waiting while another
/// session holds it.
pub(crate) const XACT_LOCK_SQL: &str = "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))";

/// The statement that takes a transaction's advisory lock on a key shared, waiting while another
/// session holds it alone.
pub(crate) const XACT_LOCK_SHARED_SQL: &str =
    "SELECT pg_advisory_xact_lock_shared(hashtextextended($1, 0))";

/// The statements that wait for an advisory lock as long as another session holds it.
///
/// That wait is how the locks keep passes and replays apart, so the log leaves out sqlx's
/// slow-statement events for them. Each is at most 4 words, so sqlx's `summary` of it, its first 4
/// words, is the whole statement.
pub const LOCK_WAITING_STATEMENTS: [&str; 2] = [XACT_LOCK_SQL, XACT_LOCK_SHARED_SQL];

/// SQLSTATE `duplicate_database`.
const DUPLICATE_DATABASE: &str = "42P04";
/// SQLSTATE `invalid_catalog_name`: the database to connect to doesn't exist.
const INVALID_CATALOG_NAME: &str = "3D000";

/// Whether the session of the link queue entry `q` has a replay step that a try began and that
/// isn't done, so its rows may be swapped in part. Each try raises a step's attempt, and a hold
/// gives back the attempt of the try it held, so a step no try ran stays at 0.
pub(crate) const REWRITTEN_SESSION: &str = "EXISTS (SELECT 1 FROM replay_steps s WHERE s.state <> 'done' \
     AND s.attempt > 0 AND s.tenant_id = q.tenant_id \
     AND (s.session_id = q.session OR s.block_sessions ? encode(q.session, 'hex')))";

/// Whether entry `q` waits for its session's inputs ([`SettleRule::AfterInputs`]): `$10` names
/// the consumer whose due entries hold it back, null when it waits for none, due as
/// [`Postgres::due`] reads them (ended, a backfill entry of pass `$6`, last seen at or before
/// `$12`, or first queued at or before `$13`), and `$11` the consumers whose ended entries don't;
/// every other consumer's ended entry does.
/// Past the longest wait (`$7`), keep a quiet backlog behind its source. A replay queues both
/// entries live. A new row on either side or a failed source postponed past its last row lets
/// the consumer through.
// Every condition sits inside the `EXISTS`, so its `NOT` plans as an anti-join rather than a
// subquery run per entry, which on a queue of 250,000 entries planned at about 40 times the cost.
const WAITING_FOR_INPUTS: &str = "EXISTS (SELECT 1 FROM link_queue i \
     WHERE $10::text IS NOT NULL AND (q.first_seen_at > $7 OR $7 IS NULL \
       OR (i.linker = $10 AND q.last_seen_at <= $7 AND i.last_seen_at <= $7 \
         AND i.first_seen_at <= i.last_seen_at)) \
     AND i.tenant_id = q.tenant_id AND i.session = q.session \
     AND ((i.linker = $10 AND (i.ended OR i.pass = $6 \
       OR i.last_seen_at <= $12 OR i.first_seen_at <= $13)) \
     OR (i.ended AND i.linker <> ALL($11))))";

/// A pool for one database.
#[derive(Debug)]
pub struct Postgres {
    database: DatabaseName,
    /// The store's own user, which owns every table and so bypasses row-level security.
    pub(crate) pool: PgPool,
    /// The lock session: the session every advisory lock this client holds beyond one
    /// transaction is taken on, beside the pool.
    pub(crate) lock_session: Arc<LockSession>,
    /// The site's feature role, which [`Postgres::fetch`] and [`Postgres::execute`] run as. It
    /// connects on first use, since [`Postgres::migrate`] creates the role.
    feature: PgPool,
    feature_password: Password,
}

/// A [`Postgres::fetch`] or [`Postgres::execute`] that failed, named for the step that failed.
#[derive(Debug, Error)]
pub enum PostgresQueryError {
    /// A parameter's value can't be bound as its placeholder's type.
    #[error("cannot bind a parameter of a query on database {database}")]
    Bind {
        /// The database.
        database: DatabaseName,
        /// Which parameter, and why.
        #[source]
        source: Box<dyn Error + Send + Sync>,
    },
    /// The feature role couldn't connect or start its transaction.
    #[error("cannot connect to database {database} as the feature role")]
    Connect {
        /// The database.
        database: DatabaseName,
        /// Postgres's or the network's error.
        #[source]
        source: sqlx::Error,
    },
    /// The transaction's tenant couldn't be set.
    #[error("cannot set the tenant of a query on database {database}")]
    SetTenant {
        /// The database.
        database: DatabaseName,
        /// Postgres's error.
        #[source]
        source: sqlx::Error,
    },
    /// Postgres refused or failed the query.
    #[error("cannot run a query on database {database}")]
    Run {
        /// The database.
        database: DatabaseName,
        /// Postgres's error.
        #[source]
        source: sqlx::Error,
    },
    /// A row of a [`Postgres::fetch`] doesn't match the query's row type: an unknown, a
    /// missing or a mistyped field.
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
    /// A row of a [`Postgres::fetch`] couldn't be read as the JSON text it selects.
    #[error("cannot read row {row} of a query on database {database}")]
    ReadRow {
        /// The database.
        database: DatabaseName,
        /// The row's index, from 0.
        row: usize,
        /// sqlx's error.
        #[source]
        source: sqlx::Error,
    },
    /// The transaction couldn't commit.
    #[error("cannot commit a query on database {database}")]
    Commit {
        /// The database.
        database: DatabaseName,
        /// Postgres's error.
        #[source]
        source: sqlx::Error,
    },
}

/// A `UInt64` parameter above what Postgres's `bigint` holds.
#[derive(Debug, Error)]
#[error("parameter {name} is above what bigint holds")]
struct BigintOutOfRangeError {
    name: Box<str>,
}

/// A Postgres request that failed.
#[derive(Debug, Error)]
#[error("Postgres request on database {database} failed")]
pub struct PostgresError {
    database: DatabaseName,
    #[source]
    source: Box<dyn Error + Send + Sync>,
}

/// A [`Postgres::connect`] that failed, named for the step that failed.
#[derive(Debug, Error)]
pub enum ConnectError {
    /// The pool couldn't connect to the database, before creating it or after.
    #[error("cannot connect to database {database}")]
    Connect {
        /// The database.
        database: DatabaseName,
        /// Postgres's or the network's error.
        #[source]
        source: sqlx::Error,
    },
    /// The database doesn't exist, and the `postgres` maintenance database that creates it
    /// refused the connection.
    #[error("cannot connect to the maintenance database to create {database}")]
    ConnectMaintenance {
        /// The database to create.
        database: DatabaseName,
        /// Postgres's or the network's error.
        #[source]
        source: sqlx::Error,
    },
    /// The database doesn't exist and couldn't be created, for example because the role lacks
    /// `CREATEDB`.
    #[error("cannot create database {database}")]
    CreateDatabase {
        /// The database.
        database: DatabaseName,
        /// Postgres's error.
        #[source]
        source: sqlx::Error,
    },
    /// The maintenance connection couldn't be closed after creating the database.
    #[error("cannot close the maintenance connection after creating {database}")]
    CloseMaintenance {
        /// The database it created.
        database: DatabaseName,
        /// Postgres's or the network's error.
        #[source]
        source: sqlx::Error,
    },
}

/// A [`Postgres::draw_sessions_settle_pass`] that failed, named for the step that failed.
#[derive(Debug, Error)]
pub enum DrawSessionsSettlePassError {
    /// The entries are none, or not all sessions of one tenant, consumer and version, so no one
    /// statement can store them; nothing was drawn.
    #[error("cannot settle entries that aren't one tenant's sessions of one consumer version")]
    NotOneTenantsSessions,
    /// Drawing the batch's generation failed.
    #[error("cannot draw the sessions' generation")]
    DrawGeneration(#[source] PostgresError),
}

/// A [`Postgres::draw_days_settle_pass`] that failed, named for the step that failed.
#[derive(Debug, Error)]
pub enum DrawDaysSettlePassError {
    /// The entries are none, or not all days of one tenant, consumer and version, so no one
    /// statement can store them; nothing was drawn.
    #[error("cannot settle entries that aren't one tenant's days of one consumer version")]
    NotOneTenantsDays,
    /// Drawing the batch's generation failed.
    #[error("cannot draw the days' generation")]
    DrawGeneration(#[source] PostgresError),
}

/// A [`Postgres::drop_database`] that failed, named for the step that failed.
#[derive(Debug, Error)]
pub enum DropDatabaseError {
    /// The `postgres` maintenance database that drops the database refused the connection.
    #[error("cannot connect to the maintenance database to drop {database}")]
    ConnectMaintenance {
        /// The database to drop.
        database: DatabaseName,
        /// Postgres's or the network's error.
        #[source]
        source: sqlx::Error,
    },
    /// The database couldn't be dropped, for example because the role doesn't own it.
    #[error("cannot drop database {database}")]
    Drop {
        /// The database.
        database: DatabaseName,
        /// Postgres's error.
        #[source]
        source: sqlx::Error,
    },
    /// The site's feature role couldn't be dropped after its database.
    #[error("cannot drop the feature role of database {database}")]
    DropRole {
        /// The database whose role it is.
        database: DatabaseName,
        /// Postgres's error.
        #[source]
        source: sqlx::Error,
    },
    /// The maintenance connection couldn't be closed after dropping the database.
    #[error("cannot close the maintenance connection after dropping {database}")]
    CloseMaintenance {
        /// The database it dropped.
        database: DatabaseName,
        /// Postgres's or the network's error.
        #[source]
        source: sqlx::Error,
    },
}

/// [`Postgres::ensure_feature_role`] couldn't create the site's feature role or set its password.
#[derive(Debug, Error)]
#[error("cannot set up the feature role of database {database}")]
pub struct FeatureRoleError {
    database: DatabaseName,
    #[source]
    source: sqlx::Error,
}

/// One cursor, which is also its advisory lock's key.
///
/// A harness's or connector's scan reads a raw table; a linker reads a core table, at a version,
/// and has two passes.
///
/// Stored as `cursors (consumer, version, source_table, pass)`. A raw table's name is a scan's
/// cursor, which its `/scan` suffix tells apart, since no owner or linker id holds a `/`; a core
/// table's is a linker's.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CursorKey {
    /// A harness's or connector's scan of one raw table, which every normalizer of its owner reads
    /// the table through. It has no version: the versions it maps with are stored apart, and a
    /// change replays the owner's history.
    Scan {
        /// The harness or connector.
        owner: ExtId,
        /// The raw table it reads.
        table: RawTable,
    },
    /// A linker's cursor over one of the core tables it reads.
    Linker {
        /// The linker.
        id: LinkerId,
        /// Its version.
        version: u32,
        /// The core table it reads.
        table: CoreTable,
        /// Which of the version's two cursors over `table`.
        pass: CursorPass,
    },
}

/// Which of a linker version's two cursors over one table.
///
/// The live one reads from the table's maximum when the version started; the backfill one
/// replays the blocks below it. A scan's cursor is always live.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CursorPass {
    /// New blocks; its entries settle first.
    Live,
    /// History up to the cursor's stop; its entries settle at a capped rate.
    Backfill,
}

impl CursorPass {
    /// The `cursors.pass` and the stored text.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Backfill => "backfill",
        }
    }

    /// The pass a stored `pass` names.
    fn from_stored(text: &str) -> Result<Self, UnknownTextError> {
        [Self::Live, Self::Backfill]
            .into_iter()
            .find(|pass| pass.as_str() == text)
            .ok_or_else(|| UnknownTextError { text: text.into() })
    }
}

impl CursorKey {
    /// The `cursors.consumer` text: a scan's `<owner>/scan`, or the linker's id.
    pub fn consumer(&self) -> Cow<'_, str> {
        match self {
            Self::Scan { owner, .. } => Cow::Owned(format!("{owner}/scan")),
            Self::Linker { id, .. } => Cow::Borrowed(id.as_str()),
        }
    }

    /// The consumer's version; `None` for a scan, which has none.
    pub const fn version(&self) -> Option<u32> {
        match self {
            Self::Scan { .. } => None,
            Self::Linker { version, .. } => Some(*version),
        }
    }

    /// The `cursors.version` value: the consumer's version, 0 for a scan.
    pub(crate) fn stored_version(&self) -> i32 {
        self.version().map_or(0, stored_version)
    }

    /// `<consumer>@<version>`, or a scan's consumer alone, which no other cursor's consumer
    /// spells: what tells the cursor apart in its lock's and its insert tokens' text.
    pub(crate) fn versioned_consumer(&self) -> String {
        let consumer = self.consumer();
        match self.version() {
            Some(version) => format!("{consumer}@{version}"),
            None => consumer.into_owned(),
        }
    }

    /// The table the cursor reads.
    pub const fn table(&self) -> SourceTable {
        match self {
            Self::Scan { table, .. } => SourceTable::Raw(*table),
            Self::Linker { table, .. } => SourceTable::Core(*table),
        }
    }

    /// The `cursors.source_table` text: the table's name.
    pub const fn source_table(&self) -> &'static str {
        self.table().as_str()
    }

    /// The cursor's pass: a linker's own, live for the others.
    pub const fn pass(&self) -> CursorPass {
        match self {
            Self::Scan { .. } => CursorPass::Live,
            Self::Linker { pass, .. } => *pass,
        }
    }
}

/// The cursor as people read it: `<consumer> v<version> <table> <pass>`, as
/// `synthetic.root_session v1 core_session backfill`, without the version for a scan.
impl fmt::Display for CursorKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (consumer, table, pass) = (self.consumer(), self.source_table(), self.pass().as_str());
        match self.version() {
            Some(version) => write!(f, "{consumer} v{version} {table} {pass}"),
            None => write!(f, "{consumer} {table} {pass}"),
        }
    }
}

/// A live cursor's key, never a linker's: a harness's or connector's scan of a raw table; a
/// linker's two passes [`Postgres::lock_linker_cursor`] locks.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LiveCursorKey(CursorKey);

impl LiveCursorKey {
    /// `owner`'s scan of `table`, a harness's or a connector's.
    pub const fn scan(owner: ExtId, table: RawTable) -> Self {
        Self(CursorKey::Scan { owner, table })
    }

    /// The cursor's key.
    pub const fn key(&self) -> &CursorKey {
        &self.0
    }
}

impl From<LiveCursorKey> for CursorKey {
    fn from(LiveCursorKey(key): LiveCursorKey) -> Self {
        key
    }
}

/// One cursor row, for lag and for a replay's horizons.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CursorRow {
    key: CursorKey,
    table_uuid: Uuid,
    done_hi: u64,
    plan_hi: Option<u64>,
    stop_hi: Option<u64>,
}

impl CursorRow {
    /// A live cursor finished through `done_hi`. Panics for a backfill key.
    #[cfg(feature = "test-util")]
    pub const fn live_for_test(key: CursorKey, done_hi: u64) -> Self {
        assert!(matches!(key.pass(), CursorPass::Live));
        Self {
            key,
            table_uuid: Uuid::nil(),
            done_hi,
            plan_hi: None,
            stop_hi: None,
        }
    }

    /// A live cursor with a saved plan. Panics for a backfill key or a plan with no new blocks.
    #[cfg(feature = "test-util")]
    pub const fn live_with_plan_for_test(key: CursorKey, done_hi: u64, plan_hi: u64) -> Self {
        assert!(plan_hi > done_hi);
        let mut cursor = Self::live_for_test(key, done_hi);
        cursor.plan_hi = Some(plan_hi);
        cursor
    }

    /// The source table incarnation whose blocks this cursor counts.
    pub const fn table_uuid(&self) -> Uuid {
        self.table_uuid
    }

    /// The cursor.
    pub const fn key(&self) -> &CursorKey {
        &self.key
    }

    /// The last block done.
    pub const fn done_hi(&self) -> u64 {
        self.done_hi
    }

    /// A backfill cursor's last block to read; `None` for a live cursor.
    pub const fn stop_hi(&self) -> Option<u64> {
        self.stop_hi
    }

    /// The last block whose rows may be stored: a saved plan's last block, whose inserts may
    /// have landed in part before its pass failed, else `done_hi`.
    pub const fn landed_hi(&self) -> u64 {
        match self.plan_hi {
            Some(plan_hi) => plan_hi,
            None => self.done_hi,
        }
    }
}

/// A cursor loaded under its advisory lock, in the state its row was left in.
///
/// Every state holds the lock on the store's lock session, and runs its writes there, so a
/// write fails once that session has ended and released the lock. Dropping it, on a `?` return
/// or a panic, releases the lock; a saved plan stays saved for the next run.
#[derive(Debug)]
#[must_use = "the lock is held until the cursor is released or dropped"]
pub enum LockedCursor {
    /// No plan is pending: plan from `done_hi + 1`.
    Idle(IdleCursor),
    /// A plan was saved and not finished: rerun exactly its range.
    Planned(PlannedCursor),
}

/// A linker's cursor loaded under its advisory lock, or the news that its table was recreated.
#[derive(Debug)]
#[must_use = "the lock is held until the cursor is released or dropped"]
pub enum LockedLinkerCursor {
    /// The table is the one the pair was opened over.
    Current(LockedCursor),
    /// The table was recreated since the pair was opened, so this cursor's blocks belong to
    /// the old table. The lock is already released; call [`Postgres::open_linker_cursors`] to
    /// reopen the pair.
    TableRecreated,
}

/// A locked cursor with every block up to `done_hi` done and no plan pending.
#[derive(Debug)]
#[must_use = "the lock is held until the cursor is released or dropped"]
pub struct IdleCursor {
    lock: AdvisoryLock,
    key: CursorKey,
    table_uuid: Uuid,
    done_hi: u64,
    stop_hi: Option<u64>,
}

/// What [`IdleCursor::plan`] did with the blocks up to a table's current maximum.
#[derive(Debug)]
#[must_use = "the lock is held until the cursor is released or dropped"]
pub enum Plan {
    /// New blocks were saved as the plan, from the cursor's `done_hi + 1`.
    Planned(PlannedCursor),
    /// Every block up to the maximum is done: nothing was saved.
    UpToDate(IdleCursor),
}

/// A locked cursor whose plan is saved: read exactly its range, insert, then
/// [`finish`](Self::finish). A read over the read budget may [`shrink`](Self::shrink) the plan
/// before anything of it is inserted.
#[derive(Debug)]
#[must_use = "the lock is held until the plan is finished or the cursor dropped"]
pub struct PlannedCursor {
    lock: AdvisoryLock,
    key: CursorKey,
    table_uuid: Uuid,
    range: BlockRange,
    /// Whether an earlier pass saved the plan, so some of its inserts may have landed.
    is_rerun: bool,
}

/// One unit that gained a row, as a linker's cursor loop reports it to [`Postgres::enqueue`]
/// for that linker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Enqueue {
    /// The tenant.
    pub tenant_id: TenantId,
    /// The turn or session that gained the row.
    pub unit: Unit,
    /// When the loop saw the row, by its own clock; only for the idle timeout.
    pub seen_at: DateTime<Utc>,
    /// Whether the unit settles at once rather than after its idle time: the row is its end fact,
    /// a replay rewrote all its rows, or, for a session consumer, the row changes what the session
    /// is (its own row, a session linker's batch, a new batch of its call lines). A session
    /// consumer's ended entry still waits while its session's inputs are due
    /// ([`SettleRule::AfterInputs`]).
    pub ended: bool,
}

/// Where a new linker version's backfill cursor starts ([`Postgres::open_linker_cursors`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackfillStart {
    /// Just below the table's lowest block, so it queues every unit of the table's history.
    TableStart,
    /// Finished at the table's head, for a consumer whose startup bulk stores every unit the
    /// backfill would queue.
    Finished,
}

/// When a live queue entry's unit has settled, besides its end fact, which settles it at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettleRule {
    /// No new row for at least this long.
    Idle(Duration),
    /// No new row for at least `idle`, or first queued at least `wait_max` ago, so a unit whose
    /// rows keep arriving still settles that often.
    IdleCapped {
        /// How long the unit goes without a new row.
        idle: Duration,
        /// How long the entry waits at most while rows keep arriving.
        wait_max: Duration,
    },
    /// As [`Self::IdleCapped`], but wait for the session's due inputs, even on backfill. Once
    /// `wait_max` elapses, wait only for a due source that hasn't been postponed and only if
    /// neither entry has seen a row for `wait_max`. A day's entry has no session, so only units wait.
    AfterInputs {
        /// How long the unit goes without a new row.
        idle: Duration,
        /// How long the entry waits at most while rows keep arriving or its source keeps failing.
        wait_max: Duration,
        /// The entries it waits behind.
        inputs: SessionInputs,
    },
}

/// The entries of other consumers that hold back an entry of a session consumer until they settle
/// ([`SettleRule::AfterInputs`]). Its ids are `'static`, so the rule stays `Copy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionInputs {
    /// The consumer whose due entries of the session hold the entry back: the call lines, which
    /// the session consumer prices. One of its entries is due as [`Postgres::due`] reads them by
    /// `source`'s own rule, so a live session whose calls keep arriving doesn't hold its
    /// consumers back for its whole longest wait.
    pub source: &'static LinkerId,
    /// How long `source`'s unit goes without a new row before its entry is due.
    pub source_idle: Duration,
    /// How long `source`'s entry waits at most while rows keep arriving.
    pub source_wait_max: Duration,
    /// The linkers whose ended entries never hold it back: the session consumer itself must be
    /// one, and `source`'s due entries hold it back whether it is one or not. Every other
    /// linker's ended entry of the session does, since it settles at once and queues the session
    /// again; one still waiting out its idle time doesn't, so a live session's consumers keep
    /// their own idle time.
    pub exempt: &'static [LinkerId],
}

impl SettleRule {
    /// The cut-offs at `now` that make an entry due.
    fn cutoffs(self, now: DateTime<Utc>) -> SettleCutoffs {
        let since = |wait: Duration| {
            TimeDelta::from_std(wait)
                .ok()
                .and_then(|wait| now.checked_sub_signed(wait))
        };
        match self {
            Self::Idle(idle) => SettleCutoffs {
                idle: since(idle),
                queued: None,
                inputs: None,
            },
            Self::IdleCapped { idle, wait_max } => SettleCutoffs {
                idle: since(idle),
                queued: since(wait_max),
                inputs: None,
            },
            Self::AfterInputs {
                idle,
                wait_max,
                inputs,
            } => SettleCutoffs {
                idle: since(idle),
                queued: since(wait_max),
                inputs: Some(InputCutoffs {
                    source: inputs.source,
                    source_idle: since(inputs.source_idle),
                    source_queued: since(inputs.source_wait_max),
                    exempt: inputs.exempt,
                }),
            },
        }
    }
}

/// A [`SettleRule`] at one instant: the cut-offs that make an entry due, each `None` when its wait
/// is too long for the calendar, so it never makes an entry due, and the inputs a unit's entry
/// waits behind.
struct SettleCutoffs {
    /// An entry whose last row was seen at or before this is due.
    idle: Option<DateTime<Utc>>,
    /// An entry first queued at or before this is due.
    queued: Option<DateTime<Utc>>,
    /// The entries a unit's entry waits behind; `None` when it waits for none.
    inputs: Option<InputCutoffs>,
}

/// [`SessionInputs`] at one instant, with `source`'s cut-offs as [`SettleCutoffs`] holds an
/// entry's own.
struct InputCutoffs {
    source: &'static LinkerId,
    /// A `source` entry whose last row was seen at or before this is due.
    source_idle: Option<DateTime<Utc>>,
    /// A `source` entry first queued at or before this is due.
    source_queued: Option<DateTime<Utc>>,
    exempt: &'static [LinkerId],
}

/// A link queue entry: one unit waiting for one linker at one version.
///
/// Built only by [`Postgres::due`]. A linker's settle pass runs [`settle`](Self::settle), whose
/// batch carries the generation the entry read, then
/// [`ClickHouse::insert_links`](crate::ClickHouse::insert_links), then [`Postgres::dequeue`]; a
/// consumer that stores sessions' rows runs [`Postgres::draw_sessions_settle_pass`], whose batch
/// carries a generation drawn after the read, then
/// [`ClickHouse::settle_sessions`](crate::ClickHouse::settle_sessions), then `dequeue`. Each step
/// takes the one before's result, so an entry can't be dequeued before its batch is in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueEntry {
    tenant_id: TenantId,
    linker: LinkerId,
    linker_version: u32,
    unit: Unit,
    last_seen_at: DateTime<Utc>,
    ended: bool,
    pass: CursorPass,
    generation: u64,
}

impl QueueEntry {
    /// The tenant.
    pub const fn tenant_id(&self) -> TenantId {
        self.tenant_id
    }

    /// The linker the entry waits for.
    pub const fn linker(&self) -> &LinkerId {
        &self.linker
    }

    /// The linker's version.
    pub const fn linker_version(&self) -> u32 {
        self.linker_version
    }

    /// The turn or session waiting.
    pub const fn unit(&self) -> Unit {
        self.unit
    }

    /// When a row of the unit was last seen, by the enqueuing loop's clock, to the
    /// microsecond Postgres keeps; only for the idle timeout and the longest wait.
    pub const fn last_seen_at(&self) -> DateTime<Utc> {
        self.last_seen_at
    }

    /// Whether the unit's end fact has arrived, which settles it at once.
    pub const fn ended(&self) -> bool {
        self.ended
    }

    /// [`CursorPass::Backfill`] while every enqueue of the entry came from the backfill
    /// cursor; one live enqueue makes it live.
    pub const fn pass(&self) -> CursorPass {
        self.pass
    }

    /// The value of the sequence `link_queue_generation` the entry's latest enqueue drew. No
    /// two enqueues share one, even across a dequeue and a new insert, so dequeuing checks it
    /// is unchanged.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    fn key(&self) -> EntryKey<'_> {
        EntryKey {
            tenant_id: self.tenant_id,
            linker: &self.linker,
            linker_version: self.linker_version,
            unit_kind: self.unit.kind().as_str(),
            unit: *self.unit.id().as_bytes(),
        }
    }

    /// Starts the settle pass: the batch of the entry's tenant, linker, version, unit and
    /// generation, from the core rows its linker `read` after the entry was read.
    pub fn settle<'a>(self, read: impl IntoIterator<Item = &'a CoreRow>) -> SettlePass {
        let batch = LinkBatch::new(
            self.tenant_id,
            self.linker.clone(),
            self.linker_version,
            self.unit,
            self.generation,
            read,
        );
        SettlePass { entry: self, batch }
    }
}

/// Queue entries of one tenant's sessions waiting for one consumer version, with their batch.
///
/// The batch stores them all under one generation drawn after they were read. Built only by
/// [`Postgres::draw_sessions_settle_pass`], ready for
/// [`ClickHouse::settle_sessions`](crate::ClickHouse::settle_sessions).
#[derive(Debug)]
#[must_use = "store the sessions' batch, then dequeue the entries"]
pub struct SessionsSettlePass {
    entries: Vec<QueueEntry>,
    batch: ConsumerBatch,
}

impl SessionsSettlePass {
    /// The batch it stores.
    pub const fn batch(&self) -> &ConsumerBatch {
        &self.batch
    }

    /// The entries, once their batch is in; only `settle_sessions` calls it.
    pub(crate) fn inserted(self) -> Vec<Inserted> {
        self.entries
            .into_iter()
            .map(|entry| Inserted { entry })
            .collect()
    }
}

/// A queue entry with the batch that settles it, ready for
/// [`ClickHouse::insert_links`](crate::ClickHouse::insert_links).
#[derive(Debug)]
#[must_use = "insert the batch, then dequeue the entry"]
pub struct SettlePass {
    entry: QueueEntry,
    batch: LinkBatch,
}

impl SettlePass {
    /// The batch to insert.
    pub const fn batch(&self) -> &LinkBatch {
        &self.batch
    }

    /// The entry, once its batch is in; only `insert_links` calls it.
    pub(crate) fn inserted(self) -> Inserted {
        Inserted { entry: self.entry }
    }
}

/// A queue entry whose batch is in `core_link`: the only thing [`Postgres::dequeue`] takes.
#[derive(Debug)]
#[must_use = "dequeue the entry, or it is settled again"]
pub struct Inserted {
    entry: QueueEntry,
}

/// The `unit_kind` of a UTC day's entry, which only the slow thresholds consumer queues.
const DAY_UNIT_KIND: &str = "day";

/// A UTC day as a queue entry's and a batch header's 16-byte unit: its ISO 8601 text, such as
/// `2026-11-11`, padded with zero bytes, as ClickHouse's `toFixedString(toString(day), 16)` writes
/// it.
pub(crate) fn day_unit(day: NaiveDate) -> [u8; 16] {
    let mut unit = [0; 16];
    let text = day.to_string();
    // Chrono writes a year past 9999 with a sign, at most 13 bytes.
    unit[..text.len()].copy_from_slice(text.as_bytes());
    unit
}

/// The UTC day a [`day_unit`] holds; an error when `unit` isn't one.
fn unit_day(unit: &[u8]) -> Result<NaiveDate, Box<dyn Error + Send + Sync>> {
    Ok(std::str::from_utf8(unit)?.trim_end_matches('\0').parse()?)
}

/// A link queue entry of a UTC day: one day waiting for the slow thresholds consumer at one
/// version, which stores the day's thresholds.
///
/// Built only by [`Postgres::due_days`]; settled by [`Postgres::draw_days_settle_pass`], then
/// [`ClickHouse::settle_days`](crate::ClickHouse::settle_days), then [`Postgres::dequeue_day`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DayEntry {
    tenant_id: TenantId,
    linker: LinkerId,
    linker_version: u32,
    day: NaiveDate,
    last_seen_at: DateTime<Utc>,
    generation: u64,
}

impl DayEntry {
    /// A slow thresholds entry for the test tenant, without a database.
    #[cfg(feature = "test-util")]
    pub fn for_test(day: NaiveDate) -> Self {
        Self {
            tenant_id: crate::test_util::site_tenant(),
            linker: scry_query::SLOW_THRESHOLDS_CONSUMER
                .parse()
                .expect("a valid linker id"),
            linker_version: scry_query::SLOW_THRESHOLDS_VERSION,
            day,
            last_seen_at: DateTime::UNIX_EPOCH,
            generation: 1,
        }
    }

    /// The tenant.
    pub const fn tenant_id(&self) -> TenantId {
        self.tenant_id
    }

    /// The UTC day waiting.
    pub const fn day(&self) -> NaiveDate {
        self.day
    }

    fn key(&self) -> EntryKey<'_> {
        EntryKey {
            tenant_id: self.tenant_id,
            linker: &self.linker,
            linker_version: self.linker_version,
            unit_kind: DAY_UNIT_KIND,
            unit: day_unit(self.day),
        }
    }
}

/// Day entries of one tenant waiting for one consumer version, with their batch.
///
/// The batch stores them all under one generation drawn after they were read. Built only by
/// [`Postgres::draw_days_settle_pass`], ready for
/// [`ClickHouse::settle_days`](crate::ClickHouse::settle_days).
#[derive(Debug)]
#[must_use = "store the days' batch, then dequeue the entries"]
pub struct DaysSettlePass {
    entries: Vec<DayEntry>,
    batch: DaysBatch,
}

impl DaysSettlePass {
    /// The batch it stores.
    pub(crate) const fn batch(&self) -> &DaysBatch {
        &self.batch
    }

    /// The entries, once their batch is in; only `settle_days` calls it.
    pub(crate) fn stored(self) -> Vec<StoredDay> {
        self.entries
            .into_iter()
            .map(|entry| StoredDay { entry })
            .collect()
    }
}

/// A day entry whose batch is in: the only thing [`Postgres::dequeue_day`] takes.
#[derive(Debug)]
#[must_use = "dequeue the entry, or it is settled again"]
pub struct StoredDay {
    entry: DayEntry,
}

/// The key of one `link_queue` row, which postponing and dequeuing an entry of any unit find it
/// by.
struct EntryKey<'a> {
    tenant_id: TenantId,
    linker: &'a LinkerId,
    linker_version: u32,
    unit_kind: &'static str,
    unit: [u8; 16],
}

/// Queue entries as the columns of one upsert, each entry's at the same index
/// ([`Postgres::enqueue`]).
struct EntryColumns<'a> {
    tenants: Vec<Uuid>,
    kinds: Vec<&'a str>,
    units: Vec<Vec<u8>>,
    sessions: Vec<Vec<u8>>,
    seen: Vec<DateTime<Utc>>,
    ended: Vec<bool>,
}

impl PostgresConfig {
    /// The server and login, with no database chosen.
    pub(crate) fn connect_options(&self) -> PgConnectOptions {
        PgConnectOptions::new()
            .host(&self.host)
            .port(self.port)
            .username(&self.user)
            .password(self.password.expose())
    }
}

impl Postgres {
    /// The store's own pool size. Every advisory lock beyond a transaction is on the lock
    /// session, so a loop holds at most one pool connection, for one statement or one short
    /// transaction, and no store method waits for a second connection while it holds one: the
    /// pool can't deadlock at any size, and it doesn't grow with the loops. 64 leaves the API's
    /// reads room beside the loops at a burst.
    pub const POOL_SIZE: u32 = 64;

    /// The feature role's pool size: each `fetch` and `execute` holds a connection for one
    /// transaction.
    const FEATURE_POOL_SIZE: u32 = 8;

    /// The most Postgres connections one `Postgres` opens: its pool, its lock session and the
    /// feature pool. The server connects one, so this is its share of `max_connections`.
    pub const CONNECTIONS_MAX: u32 = Self::POOL_SIZE + 1 + Self::FEATURE_POOL_SIZE;

    /// Connects a pool of [`Self::POOL_SIZE`] connections to `database`, creating it from the
    /// `postgres` maintenance database when it doesn't exist yet, so a worktree's databases
    /// appear on first use.
    pub async fn connect(
        config: &PostgresConfig,
        database: DatabaseName,
    ) -> Result<Self, ConnectError> {
        let options = config.connect_options();
        let pool = || {
            PgPoolOptions::new()
                .max_connections(Self::POOL_SIZE)
                .connect_with(options.clone().database(database.as_str()))
        };

        // Only a missing database needs the maintenance database, so a role that may connect
        // to its own database alone still connects.
        let pool = match pool().await {
            Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some(INVALID_CATALOG_NAME) => {
                // A database name is `[a-z0-9_]` only (`DatabaseName`), so it needs no quoting.
                let mut admin = PgConnection::connect_with(&options.clone().database("postgres"))
                    .await
                    .map_err(|source| ConnectError::ConnectMaintenance {
                        database: database.clone(),
                        source,
                    })?;
                let created = sqlx::query(AssertSqlSafe(format!("CREATE DATABASE {database}")))
                    .execute(&mut admin)
                    .await;
                // Another process may have created it since the connect failed.
                match created {
                    Err(sqlx::Error::Database(e))
                        if e.code().as_deref() == Some(DUPLICATE_DATABASE)
                            || e.is_unique_violation() => {}
                    other => {
                        other.map_err(|source| ConnectError::CreateDatabase {
                            database: database.clone(),
                            source,
                        })?;
                    }
                }
                admin
                    .close()
                    .await
                    .map_err(|source| ConnectError::CloseMaintenance {
                        database: database.clone(),
                        source,
                    })?;
                pool().await
            }
            other => other,
        }
        .map_err(|source| ConnectError::Connect {
            database: database.clone(),
            source,
        })?;
        let lock_session = Arc::new(LockSession::new(
            database.clone(),
            options.clone().database(database.as_str()),
        ));
        let feature = PgPoolOptions::new()
            .max_connections(Self::FEATURE_POOL_SIZE)
            .connect_lazy_with(
                options
                    .username(&database.feature_user())
                    .password(config.feature_password.expose())
                    .database(database.as_str()),
            );
        Ok(Self {
            database,
            pool,
            lock_session,
            feature,
            feature_password: config.feature_password.clone(),
        })
    }

    /// Drops `database` from the `postgres` maintenance database, ending its open connections
    /// first, then the site's feature role. Nothing missing is an error.
    pub async fn drop_database(
        config: &PostgresConfig,
        database: &DatabaseName,
    ) -> Result<(), DropDatabaseError> {
        let mut admin = PgConnection::connect_with(&config.connect_options().database("postgres"))
            .await
            .map_err(|source| DropDatabaseError::ConnectMaintenance {
                database: database.clone(),
                source,
            })?;
        // A database name is `[a-z0-9_]` only (`DatabaseName`), so it needs no quoting.
        sqlx::query(AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS {database} WITH (FORCE)"
        )))
        .execute(&mut admin)
        .await
        .map_err(|source| DropDatabaseError::Drop {
            database: database.clone(),
            source,
        })?;
        // The role's grants went with the database, so nothing else depends on it.
        sqlx::query(AssertSqlSafe(format!(
            "DROP ROLE IF EXISTS {}",
            database.feature_user()
        )))
        .execute(&mut admin)
        .await
        .map_err(|source| DropDatabaseError::DropRole {
            database: database.clone(),
            source,
        })?;
        admin
            .close()
            .await
            .map_err(|source| DropDatabaseError::CloseMaintenance {
                database: database.clone(),
                source,
            })
    }

    /// The database this pool uses.
    pub const fn database(&self) -> &DatabaseName {
        &self.database
    }

    /// Runs pending `sqlx` migrations under `sqlx`'s advisory lock on the database. Before
    /// applying anything it refuses a database that records a migration this binary doesn't know,
    /// naming every such version, then one that records a partially applied migration; it refuses
    /// an applied migration whose file changed when it reaches it.
    pub async fn migrate(&self) -> Result<(), MigrateError> {
        self.ensure_feature_role()
            .await
            .map_err(|e| MigrateError::FeatureRole(e.into()))?;
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| MigrateError::Lock(e.into()))?;
        // A run that stops early never unlocks, so the connection holding `sqlx`'s lock closes.
        conn.close_on_drop();
        // The migration files grant to the role this session names.
        sqlx::query("SELECT set_config('scry.feature_role', $1, false)")
            .bind(self.database.feature_user())
            .execute(&mut *conn)
            .await
            .map_err(|e| MigrateError::FeatureRole(e.into()))?;
        run_migrations(&mut *conn, &MIGRATOR).await
    }

    /// Whether migrations have run here before: `_sqlx_migrations` exists.
    pub async fn has_migrated(&self) -> Result<bool, PostgresError> {
        sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
            .bind(SQLX_MIGRATIONS)
            .fetch_one(&self.pool)
            .await
            .map_err(|e| self.error(e))
    }

    /// The migration files `_sqlx_migrations` lacks, in run order, which [`Self::migrate`]
    /// applies; every file before it exists.
    pub(crate) async fn pending_migrations(&self) -> Result<Vec<PendingMigration>, MigrateError> {
        let applied = if self
            .has_migrated()
            .await
            .map_err(|e| MigrateError::ReadProgress(e.into()))?
        {
            let mut conn = self
                .pool
                .acquire()
                .await
                .map_err(|e| MigrateError::ReadProgress(e.into()))?;
            conn.list_applied_migrations(SQLX_MIGRATIONS)
                .await
                .map_err(|e| MigrateError::ReadProgress(e.into()))?
        } else {
            Vec::new()
        };
        Ok(up_migrations(&MIGRATOR)
            .filter(|migration| applied_record(&applied, migration).is_none())
            .map(|migration| PendingMigration {
                owner: postgres_owner(),
                name: file_name(migration),
            })
            .collect())
    }

    /// Creates the site's feature role when it is missing and sets its password to the
    /// config's. A restore runs it before `pg_restore`, whose grants name the role.
    pub async fn ensure_feature_role(&self) -> Result<(), FeatureRoleError> {
        let role = self.database.feature_user();
        let error = |source| FeatureRoleError {
            database: self.database.clone(),
            source,
        };
        // Two runners of one site would update the role at once, which Postgres refuses.
        let mut tx = self.pool.begin().await.map_err(error)?;
        sqlx::query(XACT_LOCK_SQL)
            .bind(LockKey::FeatureRole.to_string())
            .execute(&mut *tx)
            .await
            .map_err(error)?;
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_roles WHERE rolname = $1)")
                .bind(&role)
                .fetch_one(&mut *tx)
                .await
                .map_err(error)?;
        if !exists {
            // A role name is `[a-z0-9_]` only (`DatabaseName`), so it needs no quoting.
            sqlx::query(AssertSqlSafe(format!("CREATE ROLE {role}")))
                .execute(&mut *tx)
                .await
                .map_err(error)?;
        }
        // `ALTER ROLE` can't bind a password, so Postgres builds the statement from
        // transaction-local settings and runs it: the password is only ever bound, never in a
        // statement's text, which sqlx logs.
        sqlx::query(
            "SELECT set_config('scry.feature_role_name', $1, true), \
                    set_config('scry.feature_password', $2, true)",
        )
        .bind(&role)
        .bind(self.feature_password.expose())
        .execute(&mut *tx)
        .await
        .map_err(error)?;
        sqlx::query(
            "DO $$ BEGIN EXECUTE format('ALTER ROLE %I WITH LOGIN PASSWORD %L', \
             current_setting('scry.feature_role_name'), current_setting('scry.feature_password')); \
             END $$",
        )
        .execute(&mut *tx)
        .await
        .map_err(error)?;
        tx.commit().await.map_err(error)
    }

    /// The feature role's password, which the price dictionaries read Postgres with.
    pub(crate) const fn feature_password(&self) -> &Password {
        &self.feature_password
    }

    /// Runs a feature's query as the site's feature role, in a transaction whose tenant is
    /// `tenant`, so the tables' row-level security shows only its rows, and decodes each row
    /// strictly into `R` through `to_jsonb`: instants arrive as RFC 3339 text, `bytea` as `\x` hex.
    /// Postgres placeholders are numbered (`$1`), bound in `params` order. Postgres has no range
    /// settings, so the query's range goes unused.
    pub async fn fetch<R: DeserializeOwned>(
        &self,
        tenant: TenantId,
        query: &CompiledQuery<R>,
    ) -> Result<Vec<R>, PostgresQueryError> {
        // Feature SQL is this repository's reviewed code, and its values are bound.
        let sql = format!("SELECT to_jsonb(q)::text FROM ({}) AS q", query.sql());
        let bound = self.bind(sqlx::query(AssertSqlSafe(sql)), query.params())?;
        let mut tx = self.begin_as(tenant).await?;
        let rows = bound
            .fetch_all(&mut *tx)
            .await
            .map_err(|source| PostgresQueryError::Run {
                database: self.database.clone(),
                source,
            })?;
        self.commit(tx).await?;
        rows.iter()
            .enumerate()
            .map(|(index, row)| {
                let text: &str = row
                    .try_get(0)
                    .map_err(|source| PostgresQueryError::ReadRow {
                        database: self.database.clone(),
                        row: index,
                        source,
                    })?;
                serde_json::from_str(text).map_err(|source| PostgresQueryError::Decode {
                    database: self.database.clone(),
                    row: index,
                    source,
                })
            })
            .collect()
    }

    /// Runs a feature's write as [`Postgres::fetch`] runs a query, returning how many rows it
    /// changed.
    pub async fn execute(
        &self,
        tenant: TenantId,
        statement: &Statement,
    ) -> Result<u64, PostgresQueryError> {
        let [changed] = self
            .execute_all(tenant, std::array::from_ref(statement))
            .await?;
        Ok(changed)
    }

    /// Runs a feature's writes in order in one transaction, as [`Postgres::execute`] runs one,
    /// returning how many rows each changed or, for a `SELECT`, returned. Each statement sees
    /// what other transactions committed before it started, so one that waits on a row lock
    /// lets the next read the locking writer's rows.
    pub async fn execute_all<const N: usize>(
        &self,
        tenant: TenantId,
        statements: &[Statement; N],
    ) -> Result<[u64; N], PostgresQueryError> {
        let mut tx = self.begin_as(tenant).await?;
        let mut counts = [0; N];
        for (count, statement) in counts.iter_mut().zip(statements) {
            // Feature SQL is this repository's reviewed code, and its values are bound.
            let bound = self.bind(
                sqlx::query(AssertSqlSafe(statement.sql())),
                statement.params(),
            )?;
            *count = bound
                .execute(&mut *tx)
                .await
                .map_err(|source| PostgresQueryError::Run {
                    database: self.database.clone(),
                    source,
                })?
                .rows_affected();
        }
        self.commit(tx).await?;
        Ok(counts)
    }

    /// A transaction of the feature role whose `scry.tenant` is `tenant`.
    async fn begin_as(
        &self,
        tenant: TenantId,
    ) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, PostgresQueryError> {
        let mut tx = self
            .feature
            .begin()
            .await
            .map_err(|source| PostgresQueryError::Connect {
                database: self.database.clone(),
                source,
            })?;
        sqlx::query("SELECT set_config('scry.tenant', $1, true)")
            .bind(tenant.to_string())
            .execute(&mut *tx)
            .await
            .map_err(|source| PostgresQueryError::SetTenant {
                database: self.database.clone(),
                source,
            })?;
        Ok(tx)
    }

    async fn commit(
        &self,
        tx: sqlx::Transaction<'static, sqlx::Postgres>,
    ) -> Result<(), PostgresQueryError> {
        tx.commit()
            .await
            .map_err(|source| PostgresQueryError::Commit {
                database: self.database.clone(),
                source,
            })
    }

    /// Binds each parameter, in order, as the Postgres type `scry_query::ParamValue` names.
    fn bind<'q>(
        &self,
        query: sqlx::query::Query<'q, sqlx::Postgres, PgArguments>,
        params: &[Param],
    ) -> Result<sqlx::query::Query<'q, sqlx::Postgres, PgArguments>, PostgresQueryError> {
        params
            .iter()
            .try_fold(query, |query, Param { name, value }| {
                Ok(match value {
                    ParamValue::Tenant(tenant) => query.bind(*tenant.as_uuid()),
                    ParamValue::Instant(instant) => query.bind(*instant),
                    ParamValue::UInt32(value) => query.bind(i64::from(*value)),
                    ParamValue::UInt64(value) => {
                        query.bind(i64::try_from(*value).map_err(|_| PostgresQueryError::Bind {
                            database: self.database.clone(),
                            source: BigintOutOfRangeError { name: name.clone() }.into(),
                        })?)
                    }
                    ParamValue::Int64(value) => query.bind(*value),
                    ParamValue::Bool(value) => query.bind(*value),
                    ParamValue::Text(text) => query.bind(text.clone()),
                    ParamValue::TextList(texts) => query.bind(texts.to_vec()),
                })
            })
    }

    /// The install's tenant: the one row of `tenants`, inserting `new` when there is none.
    pub async fn install_tenant(&self, new: TenantId) -> Result<TenantId, PostgresError> {
        let mut tx = self.pool.begin().await.map_err(|e| self.error(e))?;
        // Two servers starting at once must agree on one tenant.
        sqlx::query(XACT_LOCK_SQL)
            .bind(LockKey::Tenants.to_string())
            .execute(&mut *tx)
            .await
            .map_err(|e| self.error(e))?;
        let existing: Option<Uuid> = sqlx::query_scalar(
            "SELECT tenant_id FROM tenants ORDER BY created_at, tenant_id LIMIT 1",
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| self.error(e))?;
        let tenant = if let Some(tenant) = existing {
            TenantId::from_uuid(tenant)
        } else {
            sqlx::query("INSERT INTO tenants (tenant_id) VALUES ($1)")
                .bind(new.as_uuid())
                .execute(&mut *tx)
                .await
                .map_err(|e| self.error(e))?;
            new
        };
        tx.commit().await.map_err(|e| self.error(e))?;
        Ok(tenant)
    }

    /// Takes the advisory lock on the live cursor `key` on the store's lock session, waiting
    /// while another holder has it, and loads the cursor, creating it on first use. When
    /// `table_uuid`, the read table's `system.tables.uuid`, differs from the stored one, the
    /// table was recreated: the cursor resets to `done_hi = 0`, any saved plan is dropped, and
    /// the reset is logged. The cursor keeps `table_uuid` for its plan's insert tokens.
    pub async fn lock_live_cursor(
        &self,
        key: LiveCursorKey,
        table_uuid: Uuid,
    ) -> Result<LockedCursor, PostgresError> {
        let key = CursorKey::from(key);
        let lock = self.lock(&[LockKey::Cursor(&key)]).await?;
        let stored = load_cursor(&lock, &key).await?;
        let stored = match stored {
            None => {
                sqlx::query(
                    "INSERT INTO cursors (consumer, version, source_table, pass, source_table_uuid) \
                     VALUES ($1, $2, $3, $4, $5)",
                )
                .bind(key.consumer())
                .bind(key.stored_version())
                .bind(key.source_table())
                .bind(key.pass().as_str())
                .bind(table_uuid)
                .execute(&mut *lock.claim_session().await?)
                .await
                .map_err(|e| lock.error(e))?;
                None
            }
            Some(stored) if stored.source_table_uuid != table_uuid => {
                sqlx::query(
                    "UPDATE cursors SET source_table_uuid = $5, done_hi = 0, plan_hi = NULL \
                     WHERE consumer = $1 AND version = $2 AND source_table = $3 AND pass = $4",
                )
                .bind(key.consumer())
                .bind(key.stored_version())
                .bind(key.source_table())
                .bind(key.pass().as_str())
                .bind(table_uuid)
                .execute(&mut *lock.claim_session().await?)
                .await
                .map_err(|e| lock.error(e))?;
                tracing::debug!(
                    consumer = &*key.consumer(),
                    table = key.source_table(),
                    "table recreated, cursor reset"
                );
                None
            }
            Some(stored) => Some(stored),
        };
        locked_cursor(lock, key, table_uuid, stored.as_ref())
    }

    /// Takes the advisory lock on one of a linker version's cursors over `table` on the
    /// store's lock session, waiting while another holder has it, and loads the cursor. When
    /// `table_uuid`, the table's `system.tables.uuid`, differs from the stored one, the table
    /// was recreated: the cursor is left as it is and [`LockedLinkerCursor::TableRecreated`]
    /// comes back, because only reopening the pair keeps the new table's history paced. The
    /// cursor keeps `table_uuid` for its plan's insert tokens. The cursors are created by
    /// [`open_linker_cursors`](Self::open_linker_cursors), which runs first; a cursor with no
    /// row is an error.
    pub async fn lock_linker_cursor(
        &self,
        id: &LinkerId,
        version: u32,
        table: CoreTable,
        pass: CursorPass,
        table_uuid: Uuid,
    ) -> Result<LockedLinkerCursor, PostgresError> {
        let key = CursorKey::Linker {
            id: id.clone(),
            version,
            table,
            pass,
        };
        let lock = self.lock(&[LockKey::Cursor(&key)]).await?;
        let Some(stored) = load_cursor(&lock, &key).await? else {
            return Err(lock.error(MissingCursorError {
                linker: id.clone(),
                table,
                pass,
            }));
        };
        if stored.source_table_uuid != table_uuid {
            lock.release().await?;
            return Ok(LockedLinkerCursor::TableRecreated);
        }
        locked_cursor(lock, key, table_uuid, Some(&stored)).map(LockedLinkerCursor::Current)
    }

    /// Opens a linker version's two cursors over `table`, when it has none or the table was
    /// recreated (its stored `system.tables.uuid` differs from `head`'s): the live cursor at
    /// `done_hi = hi`, `head`'s highest block, and the backfill cursor stopping at `hi` from just
    /// below `head`'s lowest block, since no row sits below it, or, for a `start` of
    /// [`BackfillStart::Finished`], already finished at `hi`. `start` applies only to a version
    /// with no pair: a recreated table's backfill always starts below its lowest block, since no
    /// bulk stored its new rows. It first takes both cursors' advisory locks, live then backfill,
    /// so it waits for any plan in flight and none finishes onto the new rows; a saved plan of the
    /// old table is dropped. Both rows are written in one statement, and a current pair is kept,
    /// so two servers starting at once share one `hi`. Half a pair, or a pair whose two rows name
    /// different tables, is an error, never guessed at: both rows stay in `running` for
    /// [`retire_stale`](Self::retire_stale).
    pub async fn open_linker_cursors(
        &self,
        linker: &LinkerId,
        version: u32,
        table: CoreTable,
        head: TableHead,
        start: BackfillStart,
    ) -> Result<(), PostgresError> {
        let TableHead {
            uuid: table_uuid,
            block_min,
            block_max,
        } = head;
        let key = |pass| CursorKey::Linker {
            id: linker.clone(),
            version,
            table,
            pass,
        };
        let (live, backfill) = (key(CursorPass::Live), key(CursorPass::Backfill));
        let lock = self
            .lock(&[LockKey::Cursor(&live), LockKey::Cursor(&backfill)])
            .await?;

        let stored: Vec<(String, Uuid)> = sqlx::query_as(
            "SELECT pass, source_table_uuid FROM cursors \
             WHERE consumer = $1 AND version = $2 AND source_table = $3 ORDER BY pass",
        )
        .bind(linker.as_str())
        .bind(stored_version(version))
        .bind(table.as_str())
        .fetch_all(&mut *lock.claim_session().await?)
        .await
        .map_err(|e| lock.error(e))?;
        let uuid_of = |pass: CursorPass| {
            stored
                .iter()
                .find(|(stored_pass, _)| stored_pass == pass.as_str())
                .map(|(_, uuid)| *uuid)
        };
        // A recreated table's new rows are history no bulk stored, so only a new pair's backfill
        // starts finished.
        let start = match (uuid_of(CursorPass::Live), uuid_of(CursorPass::Backfill)) {
            (Some(l), Some(b)) if l == table_uuid && b == table_uuid => {
                return lock.release().await;
            }
            (None, None) => start,
            (Some(l), Some(b)) if l == b => BackfillStart::TableStart,
            _ => {
                return Err(lock.error(InconsistentCursorPairError {
                    linker: linker.clone(),
                    version,
                    table,
                }));
            }
        };

        let stored_hi = i64::try_from(block_max.unwrap_or(0)).map_err(|e| lock.error(e))?;
        let stored_lo = match start {
            BackfillStart::TableStart => {
                i64::try_from(block_min.map_or(0, |lo| lo.saturating_sub(1)))
                    .map_err(|e| lock.error(e))?
            }
            BackfillStart::Finished => stored_hi,
        };
        sqlx::query(
            "INSERT INTO cursors (consumer, version, source_table, pass, source_table_uuid, done_hi, stop_hi) \
             VALUES ($1, $2, $3, $4, $6, $7, NULL), ($1, $2, $3, $5, $6, $8, $7) \
             ON CONFLICT (consumer, version, source_table, pass) DO UPDATE SET \
               source_table_uuid = EXCLUDED.source_table_uuid, done_hi = EXCLUDED.done_hi, \
               plan_hi = NULL, stop_hi = EXCLUDED.stop_hi",
        )
        .bind(linker.as_str())
        .bind(stored_version(version))
        .bind(table.as_str())
        .bind(CursorPass::Live.as_str())
        .bind(CursorPass::Backfill.as_str())
        .bind(table_uuid)
        .bind(stored_hi)
        .bind(stored_lo)
        .execute(&mut *lock.claim_session().await?)
        .await
        .map_err(|e| lock.error(e))?;
        lock.release().await
    }

    /// The cursors of `keys` in key order, read without their locks: for lag, the ones this
    /// server runs, so a row an older version left behind is never summed, both cursors of
    /// every linker table and finished backfill cursors included; for a replay, a harness's or
    /// connector's cursors. A key with no row is left out.
    pub async fn cursors(&self, keys: &[CursorKey]) -> Result<Vec<CursorRow>, PostgresError> {
        let arrays = KeyArrays::from(keys);
        let rows: Vec<CursorAtOrdinal> = sqlx::query_as(
            "SELECT r.ord, c.source_table_uuid, c.done_hi, c.plan_hi, c.stop_hi \
             FROM cursors c JOIN unnest($1::text[], $2::int[], $3::text[], $4::text[]) \
               WITH ORDINALITY AS r(consumer, version, source_table, pass, ord) \
               USING (consumer, version, source_table, pass) \
             ORDER BY c.consumer, c.version, c.source_table, c.pass",
        )
        .bind(&arrays.consumers)
        .bind(&arrays.versions)
        .bind(&arrays.tables)
        .bind(&arrays.passes)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        rows.into_iter()
            // `ord` counts `keys` from 1.
            .filter_map(|CursorAtOrdinal { ord, cursor }| {
                let key = usize::try_from(ord - 1).ok().and_then(|i| keys.get(i))?;
                Some((key, cursor))
            })
            .map(
                |(
                    key,
                    StoredCursor {
                        source_table_uuid,
                        done_hi,
                        plan_hi,
                        stop_hi,
                    },
                )| {
                    Ok(CursorRow {
                        key: key.clone(),
                        table_uuid: source_table_uuid,
                        done_hi: u64::try_from(done_hi).map_err(|e| self.error(e))?,
                        plan_hi: plan_hi
                            .map(u64::try_from)
                            .transpose()
                            .map_err(|e| self.error(e))?,
                        stop_hi: stop_hi
                            .map(u64::try_from)
                            .transpose()
                            .map_err(|e| self.error(e))?,
                    })
                },
            )
            .collect()
    }

    /// Answers when the server does.
    pub async fn ping(&self) -> Result<(), PostgresError> {
        sqlx::query("SELECT 1")
            .execute(&self.pool)
            .await
            .map(|_| ())
            .map_err(|e| self.error(e))
    }

    /// Units waiting to settle, for link health: distinct (`tenant_id`, `unit_kind`, `unit`) in
    /// `link_queue`, however many linkers queue each.
    pub async fn units_queued(&self) -> Result<u64, PostgresError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM (SELECT DISTINCT tenant_id, unit_kind, unit FROM link_queue) AS units",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        u64::try_from(count).map_err(|e| self.error(e))
    }

    /// Deletes every `cursors` row not in `running`, the cursors this server runs (both cursors
    /// of every linker table, finished backfill cursors included), and every `link_queue` entry
    /// whose (linker, version) is not in `consumers`, the link consumers this server runs, those
    /// with no cursor included: the rows of older versions and of consumers no longer run. The
    /// server calls it at startup, after refusing to start against a newer linker version
    /// ([`ClickHouse::linker_versions`](crate::ClickHouse::linker_versions)), so it never
    /// deletes a newer linker version's rows. A harness's or connector's scans keep one cursor
    /// whatever their normalizers' versions ([`start_scans`](Self::start_scans)).
    pub async fn retire_stale(
        &self,
        running: &[CursorKey],
        consumers: &[(LinkerId, u32)],
    ) -> Result<(), PostgresError> {
        let keys = KeyArrays::from(running);
        let linker_ids: Vec<&str> = consumers.iter().map(|(id, _)| id.as_str()).collect();
        let linker_versions: Vec<i32> = consumers
            .iter()
            .map(|&(_, version)| stored_version(version))
            .collect();

        let mut tx = self.pool.begin().await.map_err(|e| self.error(e))?;
        sqlx::query(
            "DELETE FROM cursors c WHERE NOT EXISTS ( \
               SELECT 1 FROM unnest($1::text[], $2::int[], $3::text[], $4::text[]) \
                 AS r(consumer, version, source_table, pass) \
               WHERE (r.consumer, r.version, r.source_table, r.pass) = (c.consumer, c.version, c.source_table, c.pass))",
        )
        .bind(&keys.consumers)
        .bind(&keys.versions)
        .bind(&keys.tables)
        .bind(&keys.passes)
        .execute(&mut *tx)
        .await
        .map_err(|e| self.error(e))?;
        sqlx::query(
            "DELETE FROM link_queue q WHERE NOT EXISTS ( \
               SELECT 1 FROM unnest($1::text[], $2::int[]) AS r(linker, version) \
               WHERE (r.linker, r.version) = (q.linker, q.linker_version))",
        )
        .bind(&linker_ids)
        .bind(&linker_versions)
        .execute(&mut *tx)
        .await
        .map_err(|e| self.error(e))?;
        tx.commit().await.map_err(|e| self.error(e))
    }

    /// How many backfill entries `linker` at `linker_version` has queued. Its backfill cursor
    /// plans a range only while this is under the configured cap, and each range spans at most
    /// [`IdleCursor::plan`]'s `backfill_blocks`, so the queue holds at most the cap plus one
    /// range's units of history.
    pub async fn backfill_queued(
        &self,
        linker: &LinkerId,
        linker_version: u32,
    ) -> Result<u64, PostgresError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM link_queue WHERE linker = $1 AND linker_version = $2 AND pass = $3",
        )
        .bind(linker.as_str())
        .bind(stored_version(linker_version))
        .bind(CursorPass::Backfill.as_str())
        .fetch_one(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        u64::try_from(count).map_err(|e| self.error(e))
    }

    /// Raises `link_queue_generation` to at least `floor`, the highest generation in
    /// the stored link batches or facts, including facts whose headers failed
    /// ([`ClickHouse::max_link_generation`](crate::ClickHouse::max_link_generation)).
    /// The server calls it at startup, before any enqueue, so a restored or recreated Postgres
    /// never hands out a generation at or below a stored batch's, which would let an old batch win.
    /// It never lowers the sequence below a value already handed out, even while another server
    /// enqueues, and two raises run one after the other.
    pub async fn raise_generation(&self, floor: u64) -> Result<(), PostgresError> {
        let floor = i64::try_from(floor).map_err(|e| self.error(e))?;
        let mut tx = self.pool.begin().await.map_err(|e| self.error(e))?;
        // Every enqueue takes this lock shared, so holding it alone keeps enqueues out, and a
        // second raise waits.
        sqlx::query(XACT_LOCK_SQL)
            .bind(LockKey::Generation.to_string())
            .execute(&mut *tx)
            .await
            .map_err(|e| self.error(e))?;
        // No enqueue draws while the lock is held, so nothing lands between `nextval` and
        // `setval`, and the sequence is written only when it is below `floor`; `nextval` only
        // leaves a gap, and `setval(v)` makes the next `nextval` return v + 1.
        sqlx::query(
            "SELECT CASE WHEN nextval('link_queue_generation') < $1 \
             THEN setval('link_queue_generation', $1) END",
        )
        .bind(floor)
        .execute(&mut *tx)
        .await
        .map_err(|e| self.error(e))?;
        tx.commit().await.map_err(|e| self.error(e))
    }

    /// Generation draws can run together but must wait for [`Self::raise_generation`].
    async fn begin_generation(
        &self,
    ) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, PostgresError> {
        let mut tx = self.pool.begin().await.map_err(|e| self.error(e))?;
        sqlx::query(XACT_LOCK_SHARED_SQL)
            .bind(LockKey::Generation.to_string())
            .execute(&mut *tx)
            .await
            .map_err(|e| self.error(e))?;
        Ok(tx)
    }

    /// Draws a generation from `link_queue_generation`, above every one an enqueue drew before,
    /// for a batch stored outside the queue. It waits while a
    /// [`raise_generation`](Self::raise_generation) runs.
    pub async fn draw_generation(&self) -> Result<u64, PostgresError> {
        let mut tx = self.begin_generation().await?;
        let (generation,): (i64,) = sqlx::query_as("SELECT nextval('link_queue_generation')")
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| self.error(e))?;
        tx.commit().await.map_err(|e| self.error(e))?;
        u64::try_from(generation).map_err(|e| self.error(e))
    }

    /// Starts the settle of `entries`, read by [`Self::due`], under a generation drawn now, after
    /// the read: an enqueue that moves an entry's generation later draws a higher one, so its rows
    /// land in a newer batch.
    pub async fn draw_sessions_settle_pass(
        &self,
        entries: Vec<QueueEntry>,
    ) -> Result<SessionsSettlePass, DrawSessionsSettlePassError> {
        let Some(first) = entries.first() else {
            return Err(DrawSessionsSettlePassError::NotOneTenantsSessions);
        };
        let (tenant_id, consumer, linker_version) =
            (first.tenant_id, first.linker.clone(), first.linker_version);
        let sessions: Option<Box<[SessionId]>> = entries
            .iter()
            .map(|entry| match entry.unit {
                Unit::Session(session)
                    if entry.tenant_id == tenant_id
                        && entry.linker == consumer
                        && entry.linker_version == linker_version =>
                {
                    Some(session)
                }
                Unit::Session(_) | Unit::Turn { .. } => None,
            })
            .collect();
        let sessions = sessions.ok_or(DrawSessionsSettlePassError::NotOneTenantsSessions)?;
        let batch = self
            .draw_consumer_batch(tenant_id, consumer, linker_version, sessions)
            .await
            .map_err(DrawSessionsSettlePassError::DrawGeneration)?;
        Ok(SessionsSettlePass { entries, batch })
    }

    /// The batch of `sessions` of `tenant_id` that `consumer` at `linker_version` stores, under a
    /// generation drawn now ([`Self::draw_generation`]); `sessions` holds each session once.
    pub async fn draw_consumer_batch(
        &self,
        tenant_id: TenantId,
        consumer: LinkerId,
        linker_version: u32,
        sessions: Box<[SessionId]>,
    ) -> Result<ConsumerBatch, PostgresError> {
        Ok(ConsumerBatch {
            tenant_id,
            consumer,
            linker_version,
            generation: self.draw_generation().await?,
            sessions,
        })
    }

    /// Records that units gained rows, for `linker` at `linker_version` only: inserts their
    /// entries or, for an entry already queued, moves `last_seen_at` forward and sets `ended`
    /// when its end fact arrived. Either way the entry's `generation` is set to
    /// `nextval('link_queue_generation')`, drawn in `ON CONFLICT DO UPDATE SET`, never taken
    /// from `EXCLUDED`: only a value drawn under the row lock orders the entry's enqueues.
    /// Entries are deduplicated by the table's key and sorted before one multi-row upsert,
    /// because Postgres rejects a statement that updates one row twice, and two unsorted upserts
    /// can deadlock; two entries for one key merge with `ended` by OR and the later `seen_at`.
    /// The key holds a turn's id without its session, so two entries naming one turn under two
    /// sessions merge too, keeping the first one's session, as a stored entry keeps its own on
    /// a conflict. `pass` is the enqueuing cursor's: the entry is live once any enqueue of it
    /// was live, so a live enqueue makes a queued backfill entry live and a backfill enqueue
    /// leaves a live entry live. It waits while a [`raise_generation`](Self::raise_generation)
    /// runs, never for another enqueue.
    pub async fn enqueue(
        &self,
        linker: &LinkerId,
        linker_version: u32,
        pass: CursorPass,
        entries: &[Enqueue],
    ) -> Result<(), PostgresError> {
        // Deduplicate and sort by the conflict target's columns, in one order every enqueue
        // shares.
        let mut merged: BTreeMap<(TenantId, UnitKind, EventId), Enqueue> = BTreeMap::new();
        for entry in entries {
            let unit = entry.unit;
            merged
                .entry((entry.tenant_id, unit.kind(), unit.id()))
                .and_modify(|first| {
                    first.seen_at = first.seen_at.max(entry.seen_at);
                    first.ended |= entry.ended;
                })
                // Copied once per key: the first entry keeps its session.
                .or_insert_with(|| entry.clone());
        }
        if merged.is_empty() {
            return Ok(());
        }

        let len = merged.len();
        let (mut tenants, mut kinds, mut units, mut sessions, mut seen, mut ended) = (
            Vec::with_capacity(len),
            Vec::with_capacity(len),
            Vec::with_capacity(len),
            Vec::with_capacity(len),
            Vec::with_capacity(len),
            Vec::with_capacity(len),
        );
        for ((tenant, kind, unit), entry) in merged {
            tenants.push(*tenant.as_uuid());
            kinds.push(kind.as_str());
            units.push(unit.as_bytes().to_vec());
            sessions.push(entry.unit.session().as_bytes().to_vec());
            seen.push(entry.seen_at);
            ended.push(entry.ended);
        }
        let entries = EntryColumns {
            tenants,
            kinds,
            units,
            sessions,
            seen,
            ended,
        };
        self.upsert_entries(linker, linker_version, pass, &entries)
            .await
    }

    /// Records that `days` of `tenant_id` changed for `linker` at `linker_version`, as
    /// [`Self::enqueue`] records units: each day's entry is inserted, or its `last_seen_at` moved
    /// forward to `seen_at` and its `ended` set when `ended`, under a new generation. A day's
    /// entry settles at once when `ended`, else after the consumer's idle time; it is always live.
    pub async fn enqueue_days(
        &self,
        linker: &LinkerId,
        linker_version: u32,
        tenant_id: TenantId,
        days: &BTreeSet<NaiveDate>,
        seen_at: DateTime<Utc>,
        ended: bool,
    ) -> Result<(), PostgresError> {
        if days.is_empty() {
            return Ok(());
        }
        // A day is its own session, so a replay's mark of a session never holds it back. The set
        // is sorted, as the upsert needs.
        let units: Vec<Vec<u8>> = days.iter().map(|&day| day_unit(day).to_vec()).collect();
        let entries = EntryColumns {
            tenants: vec![*tenant_id.as_uuid(); days.len()],
            kinds: vec![DAY_UNIT_KIND; days.len()],
            sessions: units.clone(),
            units,
            seen: vec![seen_at; days.len()],
            ended: vec![ended; days.len()],
        };
        self.upsert_entries(linker, linker_version, CursorPass::Live, &entries)
            .await
    }

    /// Upserts `entries`, sorted and each key once, for `linker` at `linker_version` from `pass`
    /// ([`Self::enqueue`]).
    async fn upsert_entries(
        &self,
        linker: &LinkerId,
        linker_version: u32,
        pass: CursorPass,
        entries: &EntryColumns<'_>,
    ) -> Result<(), PostgresError> {
        let EntryColumns {
            tenants,
            kinds,
            units,
            sessions,
            seen,
            ended,
        } = entries;
        let mut tx = self.begin_generation().await?;
        sqlx::query(
            "INSERT INTO link_queue (tenant_id, linker, linker_version, unit_kind, unit, session, first_seen_at, last_seen_at, ended, pass) \
             SELECT tenant_id, $1, $2, unit_kind, unit, session, last_seen_at, last_seen_at, ended, $3 \
             FROM unnest($4::uuid[], $5::text[], $6::bytea[], $7::bytea[], $8::timestamptz[], $9::bool[]) \
               WITH ORDINALITY AS e(tenant_id, unit_kind, unit, session, last_seen_at, ended, ord) \
             ORDER BY ord \
             ON CONFLICT (tenant_id, linker, linker_version, unit_kind, unit) DO UPDATE SET \
               last_seen_at = GREATEST(link_queue.last_seen_at, EXCLUDED.last_seen_at), \
               ended = link_queue.ended OR EXCLUDED.ended, \
               pass = CASE WHEN link_queue.pass = $10 THEN link_queue.pass ELSE EXCLUDED.pass END, \
               generation = nextval('link_queue_generation')",
        )
        .bind(linker.as_str())
        .bind(stored_version(linker_version))
        .bind(pass.as_str())
        .bind(tenants)
        .bind(kinds)
        .bind(units)
        .bind(sessions)
        .bind(seen)
        .bind(ended)
        .bind(CursorPass::Live.as_str())
        .execute(&mut *tx)
        .await
        .map_err(|e| self.error(e))?;
        tx.commit().await.map_err(|e| self.error(e))
    }

    /// `linker`'s entries at `linker_version` whose unit has settled at `now`: ended, or settled
    /// by `rule`; a backfill entry is due at once, because its rows are history.
    /// Read in a statement of its own that commits before the settle pass reads the unit's
    /// rows, so every row enqueued at or below an entry's generation is in ClickHouse when the
    /// pass reads. At most `limit` entries come back: due live entries first, then at most
    /// `backfill_limit` due backfill entries, so a relink never holds back a live one. Each group
    /// is oldest first, by when its entries were first queued: an enqueue doesn't move an entry
    /// back, and a [`postponed`](Self::postpone) one goes behind those that waited longer.
    /// A bounded pass with a longest wait reserves up to a quarter of its places for the
    /// most recently updated live entries within that wait, still returning them in queue order. An
    /// entry of a session waits while a replay step of it that a try has begun isn't done,
    /// replaying or back to pending after a failed try, so no batch is linked from its rows
    /// while only some are back, and one whose rule waits for its session's inputs waits for them
    /// ([`SettleRule::AfterInputs`]). A day's entry never comes back ([`Self::due_days`] reads
    /// them).
    pub async fn due(
        &self,
        linker: &LinkerId,
        linker_version: u32,
        now: DateTime<Utc>,
        rule: SettleRule,
        limit: usize,
        backfill_limit: usize,
    ) -> Result<Vec<QueueEntry>, PostgresError> {
        let SettleCutoffs {
            idle,
            queued,
            inputs,
        } = rule.cutoffs(now);
        let (source, source_idle, source_queued, exempt): (Option<&str>, _, _, Vec<&str>) =
            match inputs {
                Some(InputCutoffs {
                    source,
                    source_idle,
                    source_queued,
                    exempt,
                }) => (
                    Some(source.as_str()),
                    source_idle,
                    source_queued,
                    exempt.iter().map(LinkerId::as_str).collect(),
                ),
                None => (None, None, None, Vec::new()),
            };
        // Rank only eligible work. A retry moved past its last row cannot jump the queue,
        // and an unbounded linker needn't sort by recency at all.
        let priority = if queued.is_some() && limit != usize::MAX {
            "(last_seen_at >= first_seen_at AND last_seen_at > $7 AND \
              row_number() OVER (ORDER BY last_seen_at >= first_seen_at DESC, \
                last_seen_at DESC, generation DESC) <= $8::bigint / 4) DESC,"
        } else {
            ""
        };
        let rows: Vec<StoredEntry> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT * FROM ( \
               (SELECT tenant_id, unit_kind, unit, session, last_seen_at, ended, pass, generation, \
                  first_seen_at \
                FROM link_queue q WHERE linker = $1 AND linker_version = $2 AND pass = $5 \
                  AND unit_kind <> $9 AND (ended OR last_seen_at <= $3 OR first_seen_at <= $7) \
                  AND NOT {REWRITTEN_SESSION} AND NOT {WAITING_FOR_INPUTS} \
                ORDER BY {priority} first_seen_at, generation LIMIT $8) \
               UNION ALL \
               (SELECT tenant_id, unit_kind, unit, session, last_seen_at, ended, pass, generation, \
                  first_seen_at \
                FROM link_queue q WHERE linker = $1 AND linker_version = $2 AND pass = $6 \
                  AND unit_kind <> $9 AND NOT {REWRITTEN_SESSION} AND NOT {WAITING_FOR_INPUTS} \
                ORDER BY first_seen_at, generation LIMIT $4) \
             ) AS due ORDER BY pass = $6, first_seen_at, generation LIMIT $8",
        )))
        .bind(linker.as_str())
        .bind(stored_version(linker_version))
        .bind(idle)
        .bind(i64::try_from(backfill_limit).unwrap_or(i64::MAX))
        .bind(CursorPass::Live.as_str())
        .bind(CursorPass::Backfill.as_str())
        .bind(queued)
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .bind(DAY_UNIT_KIND)
        .bind(source)
        .bind(exempt)
        .bind(source_idle)
        .bind(source_queued)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        rows.into_iter()
            .map(|row| {
                row.into_entry(linker, linker_version)
                    .map_err(|e| self.error(e))
            })
            .collect()
    }

    /// `linker`'s day entries at `linker_version` whose day is due at `now`: ended, or settled by
    /// `rule`, at most `limit`, first queued longest ago first, as [`Self::due`] reads units. A
    /// day waits for no replay: a replay's end queues every day again.
    pub async fn due_days(
        &self,
        linker: &LinkerId,
        linker_version: u32,
        now: DateTime<Utc>,
        rule: SettleRule,
        limit: usize,
    ) -> Result<Vec<DayEntry>, PostgresError> {
        let SettleCutoffs { idle, queued, .. } = rule.cutoffs(now);
        let rows: Vec<(Uuid, Vec<u8>, DateTime<Utc>, i64)> = sqlx::query_as(
            "SELECT tenant_id, unit, last_seen_at, generation FROM link_queue \
             WHERE linker = $1 AND linker_version = $2 AND unit_kind = $3 \
               AND (ended OR last_seen_at <= $4 OR first_seen_at <= $5) \
             ORDER BY first_seen_at, generation LIMIT $6",
        )
        .bind(linker.as_str())
        .bind(stored_version(linker_version))
        .bind(DAY_UNIT_KIND)
        .bind(idle)
        .bind(queued)
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .fetch_all(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        rows.into_iter()
            .map(|(tenant_id, unit, last_seen_at, generation)| {
                let invalid = |column, source: Box<dyn Error + Send + Sync>| {
                    self.error(InvalidStoredValueError::new("link_queue", column, source))
                };
                let day = unit_day(&unit).map_err(|e| invalid("unit", e))?;
                Ok(DayEntry {
                    tenant_id: TenantId::from_uuid(tenant_id),
                    linker: linker.clone(),
                    linker_version,
                    day,
                    last_seen_at,
                    generation: u64::try_from(generation)
                        .map_err(|e| invalid("generation", e.into()))?,
                })
            })
            .collect()
    }

    /// Starts the store of `entries`, read by [`Self::due_days`], under a generation drawn now,
    /// after the read, as [`Self::draw_sessions_settle_pass`] starts sessions'.
    pub async fn draw_days_settle_pass(
        &self,
        entries: Vec<DayEntry>,
    ) -> Result<DaysSettlePass, DrawDaysSettlePassError> {
        let Some(first) = entries.first() else {
            return Err(DrawDaysSettlePassError::NotOneTenantsDays);
        };
        let (tenant_id, consumer, linker_version) =
            (first.tenant_id, first.linker.clone(), first.linker_version);
        if entries.iter().any(|entry| {
            (entry.tenant_id, &entry.linker, entry.linker_version)
                != (tenant_id, &consumer, linker_version)
        }) {
            return Err(DrawDaysSettlePassError::NotOneTenantsDays);
        }
        let days = entries.iter().map(DayEntry::day).collect();
        let batch = DaysBatch {
            tenant_id,
            consumer,
            linker_version,
            generation: self
                .draw_generation()
                .await
                .map_err(DrawDaysSettlePassError::DrawGeneration)?,
            days,
        };
        Ok(DaysSettlePass { entries, batch })
    }

    /// Puts `entry`, whose settle pass failed, behind every entry first queued before `now`: it
    /// counts as first queued at `now`, so a pass that takes only its oldest due entries tries the
    /// others before it again, and its longest wait restarts.
    pub async fn postpone(
        &self,
        entry: &QueueEntry,
        now: DateTime<Utc>,
    ) -> Result<(), PostgresError> {
        self.postpone_key(&entry.key(), now).await
    }

    /// Puts the day `entry`, whose store failed, behind every entry first queued before `now`, as
    /// [`Self::postpone`] does a unit's.
    pub async fn postpone_day(
        &self,
        entry: &DayEntry,
        now: DateTime<Utc>,
    ) -> Result<(), PostgresError> {
        self.postpone_key(&entry.key(), now).await
    }

    async fn postpone_key(
        &self,
        key: &EntryKey<'_>,
        now: DateTime<Utc>,
    ) -> Result<(), PostgresError> {
        sqlx::query(
            "UPDATE link_queue SET first_seen_at = $6 \
             WHERE tenant_id = $1 AND linker = $2 AND linker_version = $3 \
             AND unit_kind = $4 AND unit = $5",
        )
        .bind(key.tenant_id.as_uuid())
        .bind(key.linker.as_str())
        .bind(stored_version(key.linker_version))
        .bind(key.unit_kind)
        .bind(key.unit.as_slice())
        .bind(now)
        .execute(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        Ok(())
    }

    /// Removes an entry whose batch is in, unless it was enqueued again since it was read (its
    /// `generation` moved), in which case it stays queued, first seen no earlier than the newest
    /// row the batch read, so its longest wait counts from there. A generation is never reused,
    /// so a stale read can't remove an entry that was dequeued and enqueued again since.
    pub async fn dequeue(&self, inserted: Inserted) -> Result<(), PostgresError> {
        let entry = inserted.entry;
        self.dequeue_key(&entry.key(), entry.generation, entry.last_seen_at)
            .await
    }

    /// Removes a day entry whose batch is in, unless it was enqueued again since it was read, as
    /// [`Self::dequeue`] removes a unit's.
    pub async fn dequeue_day(&self, stored: StoredDay) -> Result<(), PostgresError> {
        let entry = stored.entry;
        self.dequeue_key(&entry.key(), entry.generation, entry.last_seen_at)
            .await
    }

    async fn dequeue_key(
        &self,
        key: &EntryKey<'_>,
        generation: u64,
        last_seen_at: DateTime<Utc>,
    ) -> Result<(), PostgresError> {
        let generation = i64::try_from(generation).map_err(|e| self.error(e))?;
        let (tenant, linker, version) = (
            key.tenant_id.as_uuid(),
            key.linker.as_str(),
            stored_version(key.linker_version),
        );
        let (kind, unit) = (key.unit_kind, key.unit.as_slice());
        // The update takes the row's lock whatever its generation, so it waits for an enqueue in
        // flight and sees the generation that enqueue committed; holding the lock, the delete then
        // sees the generation no enqueue can move until this transaction ends.
        let mut tx = self.pool.begin().await.map_err(|e| self.error(e))?;
        sqlx::query(
            "UPDATE link_queue SET first_seen_at = CASE WHEN generation = $6 THEN first_seen_at \
               ELSE GREATEST(first_seen_at, $7) END \
             WHERE tenant_id = $1 AND linker = $2 AND linker_version = $3 \
             AND unit_kind = $4 AND unit = $5",
        )
        .bind(tenant)
        .bind(linker)
        .bind(version)
        .bind(kind)
        .bind(unit)
        .bind(generation)
        .bind(last_seen_at)
        .execute(&mut *tx)
        .await
        .map_err(|e| self.error(e))?;
        sqlx::query(
            "DELETE FROM link_queue WHERE tenant_id = $1 AND linker = $2 AND linker_version = $3 \
             AND unit_kind = $4 AND unit = $5 AND generation = $6",
        )
        .bind(tenant)
        .bind(linker)
        .bind(version)
        .bind(kind)
        .bind(unit)
        .bind(generation)
        .execute(&mut *tx)
        .await
        .map_err(|e| self.error(e))?;
        tx.commit().await.map_err(|e| self.error(e))
    }

    /// Removes `linker`'s queued entries of `units` of `tenant`, at every version: units whose
    /// rows are gone, so no pass links them again.
    pub async fn dequeue_units(
        &self,
        tenant: TenantId,
        linker: &LinkerId,
        units: &[EventId],
    ) -> Result<(), PostgresError> {
        if units.is_empty() {
            return Ok(());
        }
        let units: Vec<&[u8]> = units
            .iter()
            .map(|unit| unit.as_bytes().as_slice())
            .collect();
        sqlx::query(
            "DELETE FROM link_queue WHERE tenant_id = $1 AND linker = $2 AND unit = ANY($3)",
        )
        .bind(tenant.as_uuid())
        .bind(linker.as_str())
        .bind(&units)
        .execute(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        Ok(())
    }

    /// Removes `linker`'s queued entries of `sessions` of `tenant`, at every version, enqueued
    /// below `generation`: a batch stored at `generation` outside the queue already holds their
    /// rows, so settling them would only land an older batch after it. An entry enqueued since
    /// that generation was drawn stays.
    pub async fn dequeue_superseded(
        &self,
        tenant: TenantId,
        linker: &LinkerId,
        sessions: &[SessionId],
        generation: u64,
    ) -> Result<(), PostgresError> {
        if sessions.is_empty() {
            return Ok(());
        }
        let generation = i64::try_from(generation).map_err(|e| self.error(e))?;
        let units: Vec<&[u8]> = sessions
            .iter()
            .map(|session| session.as_bytes().as_slice())
            .collect();
        sqlx::query(
            "DELETE FROM link_queue WHERE tenant_id = $1 AND linker = $2 AND unit_kind = $3 \
             AND unit = ANY($4) AND generation < $5",
        )
        .bind(tenant.as_uuid())
        .bind(linker.as_str())
        .bind(UnitKind::Session.as_str())
        .bind(&units)
        .bind(generation)
        .execute(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        Ok(())
    }

    /// Takes the session advisory locks on `keys`, in order, on the store's lock session,
    /// waiting while another holder has one.
    pub(crate) async fn lock(&self, keys: &[LockKey<'_>]) -> Result<AdvisoryLock, PostgresError> {
        let keys = keys.iter().map(ToString::to_string).collect();
        self.lock_session.lock(keys, LockMode::Exclusive).await
    }

    /// Takes the session advisory lock on `key` shared, on the store's lock session, waiting
    /// while another holder has it alone.
    pub(crate) async fn lock_shared(
        &self,
        key: LockKey<'_>,
    ) -> Result<AdvisoryLock, PostgresError> {
        self.lock_session
            .lock(vec![key.to_string()], LockMode::Shared)
            .await
    }

    pub(crate) fn error(&self, source: impl Into<Box<dyn Error + Send + Sync>>) -> PostgresError {
        PostgresError::new(&self.database, source)
    }
}

impl PostgresError {
    fn new(database: &DatabaseName, source: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self {
            database: database.clone(),
            source: source.into(),
        }
    }
}

impl IdleCursor {
    /// The cursor this state locks.
    pub const fn key(&self) -> &CursorKey {
        &self.key
    }

    /// The last block done; 0 before the first range.
    pub const fn done_hi(&self) -> u64 {
        self.done_hi
    }

    /// Whether a backfill cursor has read every block up to its stop; never for a live one.
    /// A finished backfill cursor stays as the record that its version's replay is read.
    pub const fn finished(&self) -> bool {
        matches!(self.stop_hi, Some(stop) if self.done_hi >= stop)
    }

    /// Saves the blocks from `done_hi + 1` to `hi`, the read table's current maximum, as the
    /// plan (`plan_hi`), before any row is read. A backfill cursor's range also stops at
    /// its `stop_hi` and spans at most `backfill_blocks` blocks, so each range queues a bounded
    /// slice of history; a live cursor ignores `backfill_blocks`. [`Plan::UpToDate`] when there is
    /// nothing new to read. The range always starts right after this cursor's own `done_hi`, so a
    /// plan never rereads a block or leaves a gap at its start; `hi` is the caller's reading of
    /// this cursor's table.
    pub async fn plan(self, hi: u64, backfill_blocks: NonZeroU64) -> Result<Plan, PostgresError> {
        let backfill = self.stop_hi.map(|stop| (stop, backfill_blocks));
        let Some(range) = next_range(self.done_hi, hi, backfill) else {
            return Ok(Plan::UpToDate(self));
        };
        let plan_hi = i64::try_from(range.hi()).map_err(|e| self.lock.error(e))?;
        sqlx::query(
            "UPDATE cursors SET plan_hi = $5 \
             WHERE consumer = $1 AND version = $2 AND source_table = $3 AND pass = $4",
        )
        .bind(self.key.consumer())
        .bind(self.key.stored_version())
        .bind(self.key.source_table())
        .bind(self.key.pass().as_str())
        .bind(plan_hi)
        .execute(&mut *self.lock.claim_session().await?)
        .await
        .map_err(|e| self.lock.error(e))?;
        let Self {
            lock,
            key,
            table_uuid,
            ..
        } = self;
        Ok(Plan::Planned(PlannedCursor {
            lock,
            key,
            table_uuid,
            range,
            is_rerun: false,
        }))
    }

    /// Releases the advisory lock.
    pub async fn release(self) -> Result<(), PostgresError> {
        self.lock.release().await
    }
}

/// The blocks from `done_hi + 1` to `hi`; for a backfill cursor, `(stop_hi, max_len)` also
/// ends the range at `stop_hi` and after `max_len` blocks. `None` when nothing is left.
fn next_range(done_hi: u64, hi: u64, backfill: Option<(u64, NonZeroU64)>) -> Option<BlockRange> {
    let lo = done_hi.checked_add(1)?;
    let end = backfill.map_or(hi, |(stop, max_len)| {
        hi.min(stop).min(done_hi.saturating_add(max_len.get()))
    });
    BlockRange::new(lo, end).ok()
}

impl PlannedCursor {
    /// The cursor this state locks.
    pub const fn key(&self) -> &CursorKey {
        &self.key
    }

    /// The saved range, which a rerun reads exactly.
    pub const fn range(&self) -> BlockRange {
        self.range
    }

    /// The read table's `system.tables.uuid` the cursor was locked with.
    pub const fn table_uuid(&self) -> Uuid {
        self.table_uuid
    }

    pub(crate) const fn is_rerun(&self) -> bool {
        self.is_rerun
    }

    /// The `insert_deduplication_token` of the plan's insert of chunk `chunk_index` of its rows of
    /// `target`: the cursor's consumer and version, the read table and the `system.tables.uuid` it
    /// was locked with, the range, `target`, the byte budget and `chunk_index`.
    pub(crate) fn dedup_token(&self, target: CoreTable, chunk_index: usize) -> DedupToken {
        DedupToken::for_range(&self.key, self.table_uuid, self.range, target, chunk_index)
    }

    /// The `insert_deduplication_token` of a scan plan's one insert into `core_session_block`.
    pub(crate) fn session_blocks_token(&self) -> DedupToken {
        DedupToken::for_session_blocks(&self.key, self.table_uuid, self.range)
    }

    /// The `insert_deduplication_token` of the plan's insert of its record counts, which also
    /// keys each count's `event_id` ([`Self::range_count_id`]).
    pub(crate) fn counts_token(&self) -> DedupToken {
        DedupToken::for_range_counts(&self.key, self.table_uuid, self.range)
    }

    /// The `event_id` of `normalizer`'s record count of `key` in the plan
    /// ([`EventId::for_range_count`] of its counts token and the normalizer), so a rerun of the
    /// range gives the same id and two normalizers of one scan counting the same records don't.
    pub fn range_count_id(&self, normalizer: &NormalizerId, key: &RangeCountKey) -> EventId {
        EventId::for_range_count(&pass_counts_token(&self.counts_token(), normalizer), key)
    }

    /// Saves the plan's blocks up to `hi` as the plan, which a rerun then reads exactly, and
    /// whose tokens are the shorter range's. Call it only after a read of the plan's range
    /// streamed more than the read budget, before any insert of the plan. Fails, saving nothing,
    /// unless `hi` is at least the range's first block and below its last.
    pub async fn shrink(self, hi: u64) -> Result<Self, PostgresError> {
        let range = match BlockRange::new(self.range.lo(), hi) {
            Ok(range) if hi < self.range.hi() => range,
            _ => {
                return Err(self.lock.error(ShrinkPlanError {
                    lo: self.range.lo(),
                    plan_hi: self.range.hi(),
                    hi,
                }));
            }
        };
        let plan_hi = i64::try_from(hi).map_err(|e| self.lock.error(e))?;
        // Shrinking is safe: a plan's read precedes every insert of the plan, raw only loses
        // records within a range (a purge deletes them, or masks their text byte for byte) and
        // neither the budget nor a record's counted size changes while a plan is saved
        // (`RAW_READ_BUDGET_BYTES`), so no earlier read of the same plan fitted either,
        // and nothing of the plan has landed under the longer range's tokens.
        sqlx::query(
            "UPDATE cursors SET plan_hi = $5 \
             WHERE consumer = $1 AND version = $2 AND source_table = $3 AND pass = $4",
        )
        .bind(self.key.consumer())
        .bind(self.key.stored_version())
        .bind(self.key.source_table())
        .bind(self.key.pass().as_str())
        .bind(plan_hi)
        .execute(&mut *self.lock.claim_session().await?)
        .await
        .map_err(|e| self.lock.error(e))?;
        Ok(Self { range, ..self })
    }

    /// Marks the plan done: `done_hi = plan_hi`, and `plan_hi` cleared. Call it only once every
    /// insert of the range has landed.
    pub async fn finish(self) -> Result<IdleCursor, PostgresError> {
        let stop_hi: Option<i64> = sqlx::query_scalar(
            "UPDATE cursors SET done_hi = plan_hi, plan_hi = NULL \
             WHERE consumer = $1 AND version = $2 AND source_table = $3 AND pass = $4 \
             RETURNING stop_hi",
        )
        .bind(self.key.consumer())
        .bind(self.key.stored_version())
        .bind(self.key.source_table())
        .bind(self.key.pass().as_str())
        .fetch_one(&mut *self.lock.claim_session().await?)
        .await
        .map_err(|e| self.lock.error(e))?;
        let stop_hi = stop_hi
            .map(u64::try_from)
            .transpose()
            .map_err(|e| self.lock.error(e))?;
        let Self {
            lock,
            key,
            table_uuid,
            range,
            is_rerun: _,
        } = self;
        Ok(IdleCursor {
            lock,
            key,
            table_uuid,
            done_hi: range.hi(),
            stop_hi,
        })
    }
}

/// A [`PlannedCursor::shrink`] to a block that doesn't end a shorter plan.
#[derive(Debug, Error)]
#[error("block {hi} doesn't end a shorter plan than blocks {lo}..={plan_hi}")]
struct ShrinkPlanError {
    lo: u64,
    plan_hi: u64,
    hi: u64,
}

/// The row of `key` in `cursors`, read on `lock`'s session.
async fn load_cursor(
    lock: &AdvisoryLock,
    key: &CursorKey,
) -> Result<Option<StoredCursor>, PostgresError> {
    sqlx::query_as(
        "SELECT source_table_uuid, done_hi, plan_hi, stop_hi FROM cursors \
         WHERE consumer = $1 AND version = $2 AND source_table = $3 AND pass = $4",
    )
    .bind(key.consumer())
    .bind(key.stored_version())
    .bind(key.source_table())
    .bind(key.pass().as_str())
    .fetch_optional(&mut *lock.claim_session().await?)
    .await
    .map_err(|e| lock.error(e))
}

/// The cursor `stored` describes, under `lock`; a new or reset cursor (`None`) has nothing
/// done and no plan.
fn locked_cursor(
    lock: AdvisoryLock,
    key: CursorKey,
    table_uuid: Uuid,
    stored: Option<&StoredCursor>,
) -> Result<LockedCursor, PostgresError> {
    let Some(stored) = stored else {
        return Ok(LockedCursor::Idle(IdleCursor {
            lock,
            key,
            table_uuid,
            done_hi: 0,
            stop_hi: None,
        }));
    };
    let StoredBlocks {
        done_hi,
        stop_hi,
        plan,
    } = stored.blocks().map_err(|e| lock.error(e))?;
    Ok(match plan {
        Some(range) => LockedCursor::Planned(PlannedCursor {
            lock,
            key,
            table_uuid,
            range,
            is_rerun: true,
        }),
        None => LockedCursor::Idle(IdleCursor {
            lock,
            key,
            table_uuid,
            done_hi,
            stop_hi,
        }),
    })
}

#[cfg(test)]
impl Postgres {
    /// A pool that opens no connection until a request needs one, for unit tests that fail
    /// before any Postgres request.
    pub(crate) fn unconnected() -> Self {
        let options = PgConnectOptions::new().host("127.0.0.1").port(9);
        Self {
            database: DatabaseName::for_target(&crate::Target::Install),
            pool: PgPoolOptions::new().connect_lazy_with(options.clone()),
            lock_session: Arc::new(LockSession::new(
                DatabaseName::for_target(&crate::Target::Install),
                options.clone(),
            )),
            feature: PgPoolOptions::new().connect_lazy_with(options),
            feature_password: Password::new("synthetic"),
        }
    }
}

/// The key of a Postgres advisory lock, as its text that `hashtextextended` hashes. Every
/// server version spells a key alike, or two servers don't exclude each other.
#[derive(Clone, Copy, Debug)]
pub(crate) enum LockKey<'a> {
    /// One cursor: one key per (consumer, version, table, pass).
    Cursor(&'a CursorKey),
    /// The ClickHouse migration runner.
    ClickHouseMigrations,
    /// The install's tenant, so two servers starting at once agree on one.
    Tenants,
    /// The site's feature role, so two runners never update it at once.
    FeatureRole,
    /// The sequence `link_queue_generation`: `raise_generation` holds it exclusively and
    /// `enqueue` shared, so no enqueue draws a generation while a raise moves the sequence, and
    /// enqueues never wait for each other.
    Generation,
    /// Only one replay pass may submit rewrites or change rows across all servers.
    ReplayPass,
    /// The settle passes: each holds it shared from before it reads its due entries until its
    /// last batch is in, and a replay that marked a session takes it alone, so it waits for
    /// every pass that may have read the session's entries before the mark. Submitting a
    /// partition's rewrite takes it alone too, so no delete of a superseded batch is running then.
    SettlePasses,
    /// The monitor runs: each holds it shared while it reads ClickHouse, and a replay's swap
    /// takes it alone over the deletes and inserts of its tables, so no run reads a session the
    /// swap has taken out and not yet put back.
    MonitorRuns,
    /// A tenant's kept match rows: a run's write of them holds it shared, and a purge's end,
    /// which deletes them, alone, so the end waits for every write in flight and each later write
    /// sees the purge ended.
    MonitorMatches(TenantId),
}

impl fmt::Display for LockKey<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cursor(key) => {
                let (consumer, table, pass) = (
                    key.versioned_consumer(),
                    key.source_table(),
                    key.pass().as_str(),
                );
                write!(f, "scry.cursor:{consumer}:{table}:{pass}")
            }
            // Never changed, whatever the table is called: an upgrade runs the new binary beside
            // the old one, which must exclude each other.
            Self::ClickHouseMigrations => f.write_str("scry.ch_migrations"),
            Self::Tenants => f.write_str("scry.tenants"),
            Self::FeatureRole => f.write_str("scry.feature_role"),
            Self::Generation => f.write_str("scry.link_queue_generation"),
            Self::ReplayPass => f.write_str("scry.replay_pass"),
            Self::SettlePasses => f.write_str("scry.settle_passes"),
            Self::MonitorRuns => f.write_str("scry.monitor_runs"),
            Self::MonitorMatches(tenant) => write!(f, "scry.monitor_matches:{tenant}"),
        }
    }
}

/// A consumer's version as `integer` stores it. Versions are small
/// counters, so a value past `i32::MAX` is a bug in the caller.
pub(crate) fn stored_version(version: u32) -> i32 {
    i32::try_from(version).expect("a version fits in integer")
}

/// The table where `sqlx` records the applied Postgres migrations.
const SQLX_MIGRATIONS: &str = "_sqlx_migrations";

/// Applies `migrator`'s pending migrations on `conn` with `sqlx`'s steps, reporting each step's
/// failure as its own [`MigrateError`]. It always takes `sqlx`'s lock and records in
/// `_sqlx_migrations`, and reads the record before the partial-migration check, which `sqlx`'s
/// own runner takes first, so unknown versions are refused first. A migration's version is its
/// file name's timestamp, which is all the record keeps of a migration this binary doesn't know.
async fn run_migrations<C: Migrate>(conn: &mut C, migrator: &Migrator) -> Result<(), MigrateError> {
    let owner = postgres_owner();
    let timestamp = |version: i64| -> Box<str> { version.to_string().into() };

    conn.lock()
        .await
        .map_err(|e| MigrateError::Lock(e.into()))?;
    conn.ensure_migrations_table(SQLX_MIGRATIONS)
        .await
        .map_err(|e| MigrateError::CreateProgressTable(e.into()))?;

    // Refuse a record this binary can't continue before applying anything. Unknown versions
    // come first, ahead of the partial migration `sqlx` checks first, so a newer scry's record
    // is named as such.
    let applied = conn
        .list_applied_migrations(SQLX_MIGRATIONS)
        .await
        .map_err(|e| MigrateError::ReadProgress(e.into()))?;
    let unknown: Box<[Box<str>]> = applied
        .iter()
        .filter(|m| !migrator.version_exists(m.version))
        .map(|m| timestamp(m.version))
        .collect();
    if !unknown.is_empty() {
        return Err(MigrateError::Unknown {
            owner,
            names: unknown,
        });
    }
    let dirty = conn
        .dirty_version(SQLX_MIGRATIONS)
        .await
        .map_err(|e| MigrateError::ReadProgress(e.into()))?;
    if let Some(stored) = dirty {
        let file = migrator.iter().find(|m| m.version == stored);
        return Err(MigrateError::PartiallyApplied {
            owner,
            name: file.map_or_else(|| timestamp(stored), file_name),
        });
    }

    for migration in up_migrations(migrator) {
        match applied_record(&applied, migration) {
            Some(a) if a.checksum != migration.checksum => {
                return Err(MigrateError::ChecksumChanged {
                    owner,
                    name: file_name(migration),
                });
            }
            Some(_) => {}
            None => {
                conn.apply(SQLX_MIGRATIONS, migration)
                    .await
                    .map_err(|e| match e {
                        sqlx::migrate::MigrateError::ExecuteMigration(source, _) => {
                            MigrateError::File {
                                owner: owner.clone(),
                                name: file_name(migration),
                                source: source.into(),
                            }
                        }
                        other => MigrateError::RecordProgress(other.into()),
                    })?;
            }
        }
    }

    conn.unlock()
        .await
        .map_err(|e| MigrateError::Unlock(e.into()))
}

/// The owner Postgres's migrations go by in errors and in [`PendingMigration`].
fn postgres_owner() -> ExtId {
    "postgres".parse().expect("`postgres` is a valid id")
}

/// `migrator`'s migrations that run forward, in run order: there are no down migrations.
fn up_migrations(migrator: &Migrator) -> impl Iterator<Item = &sqlx::migrate::Migration> {
    migrator
        .iter()
        .filter(|migration| !migration.migration_type.is_down_migration())
}

/// What `applied`, the record `sqlx` reads, holds of `migration`; `None` while it is pending.
fn applied_record<'a>(
    applied: &'a [AppliedMigration],
    migration: &sqlx::migrate::Migration,
) -> Option<&'a AppliedMigration> {
    applied.iter().find(|a| a.version == migration.version)
}

/// `migration`'s file name without `.sql`, from the version and description `sqlx` parsed it
/// into: `sqlx` turns the name's `_`s into spaces.
fn file_name(migration: &sqlx::migrate::Migration) -> Box<str> {
    format!(
        "{}_{}",
        migration.version,
        migration.description.replace(' ', "_")
    )
    .into()
}

/// The cursor keys of `keys` as parallel arrays, for `unnest`.
struct KeyArrays<'a> {
    consumers: Vec<Cow<'a, str>>,
    versions: Vec<i32>,
    tables: Vec<&'static str>,
    passes: Vec<&'static str>,
}

impl<'a> From<&'a [CursorKey]> for KeyArrays<'a> {
    fn from(keys: &'a [CursorKey]) -> Self {
        Self {
            consumers: keys.iter().map(CursorKey::consumer).collect(),
            versions: keys.iter().map(CursorKey::stored_version).collect(),
            tables: keys.iter().map(CursorKey::source_table).collect(),
            passes: keys.iter().map(|key| key.pass().as_str()).collect(),
        }
    }
}

/// A stored cursor at its input key's ordinal, counted from 1 by `WITH ORDINALITY`.
#[derive(FromRow)]
struct CursorAtOrdinal {
    ord: i64,
    #[sqlx(flatten)]
    cursor: StoredCursor,
}

/// A `cursors` row as stored.
#[derive(FromRow)]
struct StoredCursor {
    source_table_uuid: Uuid,
    done_hi: i64,
    plan_hi: Option<i64>,
    stop_hi: Option<i64>,
}

/// A `cursors` row's blocks, parsed.
#[derive(Debug, PartialEq, Eq)]
struct StoredBlocks {
    done_hi: u64,
    stop_hi: Option<u64>,
    /// The saved plan, the blocks from `done_hi + 1` to `plan_hi`; `None` when `plan_hi` is null.
    plan: Option<BlockRange>,
}

impl StoredCursor {
    /// The row's blocks. A value the table's checks forbid is an error naming its column.
    fn blocks(&self) -> Result<StoredBlocks, InvalidStoredValueError> {
        let block = |column, stored: i64| {
            u64::try_from(stored).map_err(|e| InvalidStoredValueError::new("cursors", column, e))
        };
        let done_hi = block("done_hi", self.done_hi)?;
        let stop_hi = self
            .stop_hi
            .map(|stop| block("stop_hi", stop))
            .transpose()?;
        let plan = self
            .plan_hi
            .map(|hi| {
                BlockRange::new(done_hi + 1, block("plan_hi", hi)?)
                    .map_err(|e| InvalidStoredValueError::new("cursors", "plan_hi", e))
            })
            .transpose()?;
        Ok(StoredBlocks {
            done_hi,
            stop_hi,
            plan,
        })
    }
}

/// A `link_queue` row as stored.
#[derive(FromRow)]
struct StoredEntry {
    tenant_id: Uuid,
    unit_kind: String,
    unit: Vec<u8>,
    session: Vec<u8>,
    last_seen_at: DateTime<Utc>,
    ended: bool,
    pass: String,
    generation: i64,
}

impl StoredEntry {
    fn into_entry(
        self,
        linker: &LinkerId,
        linker_version: u32,
    ) -> Result<QueueEntry, InvalidStoredValueError> {
        let invalid = |column, source: Box<dyn Error + Send + Sync>| {
            InvalidStoredValueError::new("link_queue", column, source)
        };
        let id = |bytes: &[u8], column| {
            <[u8; 16]>::try_from(bytes).map_err(|e| invalid(column, e.into()))
        };
        let session = SessionId::from_bytes(id(&self.session, "session")?);
        let unit = match self
            .unit_kind
            .parse::<UnitKind>()
            .map_err(|e| invalid("unit_kind", e.into()))?
        {
            UnitKind::Session => Unit::Session(session),
            UnitKind::Turn => Unit::Turn {
                session,
                turn: TurnId::from_bytes(id(&self.unit, "unit")?),
            },
        };
        Ok(QueueEntry {
            tenant_id: TenantId::from_uuid(self.tenant_id),
            linker: linker.clone(),
            linker_version,
            unit,
            last_seen_at: self.last_seen_at,
            ended: self.ended,
            pass: CursorPass::from_stored(&self.pass).map_err(|e| invalid("pass", e.into()))?,
            generation: u64::try_from(self.generation)
                .map_err(|e| invalid("generation", e.into()))?,
        })
    }
}

/// Stored text that names none of its column's values.
#[derive(Debug, Error)]
#[error("{text:?} names no known value")]
struct UnknownTextError {
    text: Box<str>,
}

/// A linker cursor that [`Postgres::open_linker_cursors`] hasn't opened.
#[derive(Debug, Error)]
#[error("no {} cursor of linker {linker} over {table}: open the pair first", .pass.as_str())]
struct MissingCursorError {
    linker: LinkerId,
    table: CoreTable,
    pass: CursorPass,
}

/// A linker version's cursors over one table that aren't a whole pair, or whose two cursors
/// name different table uuids.
#[derive(Debug, Error)]
#[error("linker {linker} version {version} has an inconsistent cursor pair over {table}")]
struct InconsistentCursorPairError {
    linker: LinkerId,
    version: u32,
    table: CoreTable,
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::io::{self, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::pin::Pin;
    use std::sync::mpsc;

    use scry_schema::HarnessKind;
    use sqlx::SqlSafeStr;
    use sqlx::migrate::{AppliedMigration, Migration, MigrationType};

    use super::*;

    #[test]
    fn a_day_unit_holds_its_day() {
        for day in [
            NaiveDate::from_ymd_opt(2026, 11, 11).expect("a date"),
            NaiveDate::MIN,
            NaiveDate::MAX,
        ] {
            assert_eq!(unit_day(&day_unit(day)).ok(), Some(day));
        }
    }

    fn scan_key() -> CursorKey {
        CursorKey::Scan {
            owner: ExtId::from(&HarnessKind::ClaudeCode),
            table: RawTable::Logs,
        }
    }

    #[test]
    fn next_range_starts_after_done_hi() {
        assert_eq!(
            next_range(1200, 1350, None),
            Some(BlockRange::new(1201, 1350).expect("non-empty"))
        );
        assert_eq!(
            next_range(0, 1, None),
            Some(BlockRange::new(1, 1).expect("non-empty"))
        );
        assert_eq!(
            next_range(0, u64::MAX, None),
            Some(BlockRange::new(1, u64::MAX).expect("non-empty"))
        );
        assert_eq!(next_range(1200, 1200, None), None);
        assert_eq!(next_range(1200, 7, None), None);
        assert_eq!(next_range(u64::MAX, u64::MAX, None), None);
    }

    fn backfill(stop_hi: u64, max_len: u64) -> (u64, NonZeroU64) {
        (stop_hi, NonZeroU64::new(max_len).expect("non-zero"))
    }

    #[test]
    fn a_backfill_range_spans_at_most_its_cap() {
        assert_eq!(
            next_range(0, 5000, Some(backfill(1350, 500))),
            Some(BlockRange::new(1, 500).expect("non-empty"))
        );
        assert_eq!(
            next_range(1000, 5000, Some(backfill(1350, 500))),
            Some(BlockRange::new(1001, 1350).expect("non-empty"))
        );
        assert_eq!(
            next_range(u64::MAX - 1, u64::MAX, Some(backfill(u64::MAX, 500))),
            Some(BlockRange::new(u64::MAX, u64::MAX).expect("non-empty"))
        );
    }

    #[test]
    fn a_backfill_range_stops_where_the_live_cursor_started() {
        assert_eq!(
            next_range(0, 5000, Some(backfill(1350, 10_000))),
            Some(BlockRange::new(1, 1350).expect("non-empty"))
        );
        assert_eq!(
            next_range(1200, 1300, Some(backfill(1350, 10_000))),
            Some(BlockRange::new(1201, 1300).expect("non-empty"))
        );
        assert_eq!(next_range(1350, 5000, Some(backfill(1350, 10_000))), None);
        assert_eq!(next_range(0, 5000, Some(backfill(0, 10_000))), None);
    }

    #[test]
    fn a_backfill_cursor_finishes_at_its_stop() {
        let cursor = |done_hi, stop_hi: Option<u64>| IdleCursor {
            lock: AdvisoryLock::unconnected(),
            key: CursorKey::Linker {
                id: "synthetic.root_session".parse().expect("valid id"),
                version: 2,
                table: CoreTable::Session,
                pass: if stop_hi.is_some() {
                    CursorPass::Backfill
                } else {
                    CursorPass::Live
                },
            },
            table_uuid: Uuid::nil(),
            done_hi,
            stop_hi,
        };
        assert!(cursor(1350, Some(1350)).finished());
        assert!(!cursor(1200, Some(1350)).finished());
        assert!(!cursor(1350, None).finished());
    }

    #[test]
    fn a_plan_tokens_its_inserts_with_what_it_was_locked_with() {
        let plan = PlannedCursor {
            lock: AdvisoryLock::unconnected(),
            key: scan_key(),
            table_uuid: Uuid::from_u128(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef),
            range: BlockRange::new(1201, 1350).expect("non-empty"),
            is_rerun: false,
        };
        assert_eq!(
            plan.dedup_token(CoreTable::LlmCallOtel, 2).to_string(),
            "claude-code/scan:raw_otel_logs@01234567-89ab-cdef-0123-456789abcdef:1201-1350:core_llm_call_otel:bytes=1048576:chunk=2"
        );
    }

    #[test]
    fn cursor_keys_store_their_reader_and_table() {
        // A scan has no version, so its text names none.
        let scan = scan_key();
        assert_eq!(
            (&*scan.consumer(), scan.version(), scan.source_table()),
            ("claude-code/scan", None, "raw_otel_logs")
        );
        assert_eq!(scan.pass(), CursorPass::Live);
        let connector = CursorKey::Scan {
            owner: "scry".parse().expect("valid id"),
            table: RawTable::MetricsGauge,
        };
        assert_eq!(
            (&*connector.consumer(), connector.version()),
            ("scry/scan", None)
        );
        assert_eq!(scan.to_string(), "claude-code/scan raw_otel_logs live");
        // No linker's cursor shares a scan's consumer.
        assert!(scan.consumer().parse::<LinkerId>().is_err());
        let link = CursorKey::Linker {
            id: "synthetic.root_session".parse().expect("valid id"),
            version: 1,
            table: CoreTable::Session,
            pass: CursorPass::Backfill,
        };
        assert_eq!(
            (
                &*link.consumer(),
                link.version(),
                link.source_table(),
                link.pass().as_str()
            ),
            (
                "synthetic.root_session",
                Some(1),
                "core_session",
                "backfill"
            )
        );
    }

    #[test]
    fn cursor_errors_name_the_pass_and_cover_a_mismatched_pair() {
        let missing = MissingCursorError {
            linker: "synthetic.root_session".parse().expect("valid id"),
            table: CoreTable::Turn,
            pass: CursorPass::Live,
        };
        assert_eq!(
            missing.to_string(),
            "no live cursor of linker synthetic.root_session over core_turn: open the pair first"
        );
        let pair = InconsistentCursorPairError {
            linker: "synthetic.root_session".parse().expect("valid id"),
            version: 2,
            table: CoreTable::Turn,
        };
        assert_eq!(
            pair.to_string(),
            "linker synthetic.root_session version 2 has an inconsistent cursor pair over core_turn"
        );
    }

    /// A Postgres that reads each connection's startup message, reports the database it names,
    /// then answers `invalid_catalog_name` when that database is `missing` and closes the
    /// connection otherwise. It never authenticates anyone.
    fn postgres_spy(missing: &str) -> (u16, mpsc::Receiver<String>) {
        /// The protocol codes of the SSL and GSS encryption requests a client may send first.
        const ENCRYPTION_REQUESTS: [u32; 2] = [80_877_103, 80_877_104];

        fn startup_database(stream: &mut TcpStream) -> io::Result<String> {
            loop {
                let mut len = [0; 4];
                stream.read_exact(&mut len)?;
                let len = usize::try_from(u32::from_be_bytes(len)).expect("a short message");
                let mut body = vec![0; len - 4];
                stream.read_exact(&mut body)?;
                let (code, params) = body.split_at(4);
                if ENCRYPTION_REQUESTS
                    .contains(&u32::from_be_bytes(code.try_into().expect("4 bytes")))
                {
                    stream.write_all(b"N")?;
                    continue;
                }
                let mut fields = params.split(|&byte| byte == 0);
                while let (Some(key), Some(value)) = (fields.next(), fields.next()) {
                    if key == b"database" {
                        return Ok(String::from_utf8_lossy(value).into_owned());
                    }
                }
                return Ok(String::new());
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
        let port = listener.local_addr().expect("an address").port();
        let (databases, received) = mpsc::channel();
        let missing = missing.to_owned();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let Ok(database) = startup_database(&mut stream) else {
                    continue;
                };
                let answer = database == missing;
                if databases.send(database).is_err() {
                    return;
                }
                if answer {
                    let fields = b"SFATAL\0VFATAL\0C3D000\0Mdatabase does not exist\0\0";
                    let len = u32::try_from(fields.len() + 4).expect("a short message");
                    let mut reply = vec![b'E'];
                    reply.extend(len.to_be_bytes());
                    reply.extend(fields);
                    // The client may have gone; the next connection is what the test reads.
                    let _ = stream.write_all(&reply);
                }
            }
        });
        (port, received)
    }

    // A role may connect to its own database without being allowed into `postgres`.
    #[tokio::test]
    async fn connect_opens_the_maintenance_database_only_for_a_missing_database() {
        let database = DatabaseName::for_target(&crate::Target::Install);
        let target = database.as_str();
        let cases: [(&str, &[&str]); 2] = [("", &[target]), (target, &[target, "postgres"])];
        for (missing, expected) in cases {
            let (port, databases) = postgres_spy(missing);
            let config = PostgresConfig {
                host: "127.0.0.1".to_owned(),
                port,
                user: "scry".to_owned(),
                password: crate::Password::new("synthetic"),
                feature_password: crate::Password::new("synthetic"),
            };
            Postgres::connect(&config, database.clone())
                .await
                .expect_err("the spy never authenticates");
            let opened: Vec<String> = databases.try_iter().collect();
            assert_eq!(opened, expected, "missing {missing:?}");
        }
    }

    #[tokio::test]
    async fn a_failed_connect_names_the_step_that_failed() {
        let database = DatabaseName::for_target(&crate::Target::Install);
        let target = database.as_str();
        let cases = [
            ("", format!("cannot connect to database {database}")),
            (
                target,
                format!("cannot connect to the maintenance database to create {database}"),
            ),
        ];
        for (missing, expected) in cases {
            // The spy stops answering once its receiver is gone.
            let (port, _databases) = postgres_spy(missing);
            let config = PostgresConfig {
                host: "127.0.0.1".to_owned(),
                port,
                user: "scry".to_owned(),
                password: crate::Password::new("synthetic"),
                feature_password: crate::Password::new("synthetic"),
            };
            let error = Postgres::connect(&config, database.clone())
                .await
                .expect_err("the spy never authenticates");
            assert_eq!(error.to_string(), expected, "missing {missing:?}");
            let (ConnectError::Connect { database: d, .. }
            | ConnectError::ConnectMaintenance { database: d, .. }) = &error
            else {
                panic!("missing {missing:?}: {error:?}");
            };
            assert_eq!(*d, database);
        }
    }

    #[tokio::test]
    async fn a_failed_drop_names_the_maintenance_connection() {
        let database = DatabaseName::for_target(&crate::Target::Install);
        let (port, databases) = postgres_spy("");
        let config = PostgresConfig {
            host: "127.0.0.1".to_owned(),
            port,
            user: "scry".to_owned(),
            password: crate::Password::new("synthetic"),
            feature_password: crate::Password::new("synthetic"),
        };
        let error = Postgres::drop_database(&config, &database)
            .await
            .expect_err("the spy never authenticates");
        assert_eq!(
            error.to_string(),
            format!("cannot connect to the maintenance database to drop {database}")
        );
        assert!(
            matches!(&error, DropDatabaseError::ConnectMaintenance { database: d, .. } if *d == database),
            "{error:?}"
        );
        assert_eq!(databases.try_iter().collect::<Vec<_>>(), ["postgres"]);
    }

    type FakeStep<'e, T> =
        Pin<Box<dyn Future<Output = Result<T, sqlx::migrate::MigrateError>> + Send + 'e>>;

    /// A `sqlx` migration connection over a record of `applied` migrations, with `dirty` as its
    /// partially applied one, that logs each step it takes in `steps` and fails the one named
    /// `fails` (`run` fails a migration file inside `apply`).
    #[derive(Default)]
    struct FakeMigrations {
        applied: Vec<AppliedMigration>,
        dirty: Option<i64>,
        fails: Option<&'static str>,
        steps: Vec<&'static str>,
    }

    impl FakeMigrations {
        fn take(&mut self, step: &'static str) -> Result<(), sqlx::migrate::MigrateError> {
            self.steps.push(step);
            if self.fails == Some(step) {
                return Err(sqlx::Error::Protocol(format!("synthetic {step}")).into());
            }
            Ok(())
        }
    }

    impl Migrate for FakeMigrations {
        fn create_schema_if_not_exists<'e>(&'e mut self, _: &'e str) -> FakeStep<'e, ()> {
            Box::pin(async move { self.take("create schema") })
        }

        fn ensure_migrations_table<'e>(&'e mut self, table: &'e str) -> FakeStep<'e, ()> {
            Box::pin(async move {
                assert_eq!(table, "_sqlx_migrations");
                self.take("ensure")
            })
        }

        fn dirty_version<'e>(&'e mut self, table: &'e str) -> FakeStep<'e, Option<i64>> {
            Box::pin(async move {
                assert_eq!(table, "_sqlx_migrations");
                self.take("dirty")?;
                Ok(self.dirty)
            })
        }

        fn list_applied_migrations<'e>(
            &'e mut self,
            table: &'e str,
        ) -> FakeStep<'e, Vec<AppliedMigration>> {
            Box::pin(async move {
                assert_eq!(table, "_sqlx_migrations");
                self.take("list")?;
                Ok(self.applied.clone())
            })
        }

        fn lock(&mut self) -> FakeStep<'_, ()> {
            Box::pin(async move { self.take("lock") })
        }

        fn unlock(&mut self) -> FakeStep<'_, ()> {
            Box::pin(async move { self.take("unlock") })
        }

        fn apply<'e>(
            &'e mut self,
            table: &'e str,
            migration: &'e Migration,
        ) -> FakeStep<'e, Duration> {
            Box::pin(async move {
                assert_eq!(table, "_sqlx_migrations");
                self.take("apply")?;
                if self.fails == Some("run") {
                    let source = sqlx::Error::Protocol("synthetic run".into());
                    return Err(sqlx::migrate::MigrateError::ExecuteMigration(
                        source,
                        migration.version,
                    ));
                }
                Ok(Duration::ZERO)
            })
        }

        fn revert<'e>(&'e mut self, _: &'e str, _: &'e Migration) -> FakeStep<'e, Duration> {
            Box::pin(async move {
                self.take("revert")?;
                Ok(Duration::ZERO)
            })
        }
    }

    /// Two synthetic migrations, versions 1 and 2.
    fn two_migrations() -> Migrator {
        let migration = |version, sql: &'static str| {
            let description = "synthetic".into();
            Migration::new(
                version,
                description,
                MigrationType::Simple,
                sql.into_sql_str(),
                false,
            )
        };
        Migrator::with_migrations(vec![migration(1, "SELECT 1"), migration(2, "SELECT 2")])
    }

    /// `migrator`'s migration `version` as the record holds it once applied.
    fn applied(migrator: &Migrator, version: i64) -> AppliedMigration {
        let migration = migrator
            .iter()
            .find(|m| m.version == version)
            .expect("a declared version");
        AppliedMigration {
            version,
            checksum: migration.checksum.clone(),
        }
    }

    #[tokio::test]
    async fn a_postgres_run_takes_its_steps_in_order() {
        let migrator = two_migrations();
        let mut fake = FakeMigrations {
            applied: vec![applied(&migrator, 1)],
            ..FakeMigrations::default()
        };
        run_migrations(&mut fake, &migrator).await.expect("runs");
        assert_eq!(
            fake.steps,
            ["lock", "ensure", "list", "dirty", "apply", "unlock"]
        );
    }

    // `sqlx` orders by the number a file name starts with, so a short number would apply first
    // on a new database and last on an old one. `MigrationSet::new` holds the name rule for both
    // stores, and panics on a name that breaks it.
    #[test]
    fn every_postgres_migration_is_named_for_the_time_it_was_written() {
        let files: Vec<scry_schema::Migration> = MIGRATOR
            .iter()
            .map(|migration| scry_schema::Migration {
                name: Box::leak(file_name(migration)),
                sql: "",
            })
            .collect();
        scry_schema::MigrationSet::new("postgres".parse().expect("a valid id"), files.leak());
        // `_sqlx_migrations` keys a file by its timestamp alone.
        let versions: Vec<i64> = MIGRATOR.iter().map(|migration| migration.version).collect();
        assert!(
            versions.windows(2).all(|pair| pair[0] < pair[1]),
            "two Postgres files share a timestamp: {versions:?}"
        );
    }

    #[tokio::test]
    async fn each_failed_postgres_migration_step_stops_the_run_with_its_own_variant() {
        type IsVariant = fn(&MigrateError) -> bool;
        let cases: [(&str, IsVariant); 6] = [
            ("lock", |e| matches!(e, MigrateError::Lock(_))),
            ("ensure", |e| {
                matches!(e, MigrateError::CreateProgressTable(_))
            }),
            ("list", |e| matches!(e, MigrateError::ReadProgress(_))),
            ("dirty", |e| matches!(e, MigrateError::ReadProgress(_))),
            ("apply", |e| matches!(e, MigrateError::RecordProgress(_))),
            ("unlock", |e| matches!(e, MigrateError::Unlock(_))),
        ];
        for (step, is_expected) in cases {
            let mut fake = FakeMigrations {
                fails: Some(step),
                ..FakeMigrations::default()
            };
            let error = run_migrations(&mut fake, &two_migrations())
                .await
                .expect_err("a step fails");
            assert!(is_expected(&error), "{step}: {error:?}");
            assert!(error.source().is_some(), "{step}: {error:?}");
            assert_eq!(fake.steps.last(), Some(&step), "{step}: {:?}", fake.steps);
        }
    }

    #[tokio::test]
    async fn a_failing_postgres_migration_file_is_a_failed_file() {
        let migrator = two_migrations();
        let mut fake = FakeMigrations {
            applied: vec![applied(&migrator, 1)],
            fails: Some("run"),
            ..FakeMigrations::default()
        };
        let error = run_migrations(&mut fake, &migrator)
            .await
            .expect_err("the file fails");
        assert!(
            matches!(
                &error,
                MigrateError::File { owner, name, .. }
                    if owner.as_str() == "postgres" && &**name == "2_synthetic"
            ),
            "{error:?}"
        );
        assert!(error.source().is_some(), "{error:?}");
    }

    #[tokio::test]
    async fn a_changed_postgres_migration_file_is_a_changed_checksum() {
        let migrator = two_migrations();
        let changed = AppliedMigration {
            version: 2,
            checksum: vec![0].into(),
        };
        let mut fake = FakeMigrations {
            applied: vec![applied(&migrator, 1), changed],
            ..FakeMigrations::default()
        };
        let error = run_migrations(&mut fake, &migrator)
            .await
            .expect_err("refuses");
        assert!(
            matches!(
                &error,
                MigrateError::ChecksumChanged { owner, name }
                    if owner.as_str() == "postgres" && &**name == "2_synthetic"
            ),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn a_postgres_record_with_unknown_versions_is_refused_before_its_partial_migration() {
        let unknown = |version| AppliedMigration {
            version,
            checksum: vec![0].into(),
        };
        let mut fake = FakeMigrations {
            applied: vec![unknown(9999), unknown(10_000)],
            dirty: Some(9999),
            ..FakeMigrations::default()
        };
        let error = run_migrations(&mut fake, &two_migrations())
            .await
            .expect_err("refuses");
        assert!(
            matches!(
                &error,
                MigrateError::Unknown { owner, names }
                    if owner.as_str() == "postgres" && **names == ["9999".into(), "10000".into()]
            ),
            "{error:?}"
        );
        assert_eq!(fake.steps, ["lock", "ensure", "list"]);
    }

    #[tokio::test]
    async fn a_partially_applied_postgres_migration_is_refused_before_applying_anything() {
        let migrator = two_migrations();
        let mut fake = FakeMigrations {
            applied: vec![applied(&migrator, 1)],
            dirty: Some(1),
            ..FakeMigrations::default()
        };
        let error = run_migrations(&mut fake, &migrator)
            .await
            .expect_err("refuses");
        assert!(
            matches!(
                &error,
                MigrateError::PartiallyApplied { owner, name }
                    if owner.as_str() == "postgres" && &**name == "1_synthetic"
            ),
            "{error:?}"
        );
        assert_eq!(fake.steps, ["lock", "ensure", "list", "dirty"]);
    }

    fn stored_cursor(done_hi: i64, plan_hi: Option<i64>) -> StoredCursor {
        StoredCursor {
            source_table_uuid: Uuid::nil(),
            done_hi,
            plan_hi,
            stop_hi: None,
        }
    }

    #[test]
    fn a_cursor_row_decodes_its_plan_and_refuses_what_the_checks_forbid() {
        let range = |lo, hi| BlockRange::new(lo, hi).expect("non-empty");
        let plan = |done_hi, plan_hi| stored_cursor(done_hi, plan_hi).blocks().map(|b| b.plan);
        let valid = [
            (1200, None, None),
            (1200, Some(1350), Some(range(1201, 1350))),
            (6, Some(7), Some(range(7, 7))),
        ];
        for (done_hi, plan_hi, expected) in valid {
            assert_eq!(
                plan(done_hi, plan_hi).expect("valid"),
                expected,
                "{expected:?}"
            );
        }
        let invalid = [
            (-1, None, "done_hi"),
            (1, Some(-2), "plan_hi"),
            (5, Some(5), "plan_hi"),
            (5, Some(2), "plan_hi"),
        ];
        for (done_hi, plan_hi, column) in invalid {
            let error = plan(done_hi, plan_hi).expect_err("forbidden by the checks");
            assert_eq!(
                error.to_string(),
                format!("cursors holds an invalid {column}")
            );
            assert!(error.source().is_some(), "{plan_hi:?}");
        }
    }

    fn stored_entry() -> StoredEntry {
        StoredEntry {
            tenant_id: Uuid::from_u128(1),
            unit_kind: "turn".to_owned(),
            unit: vec![2; 16],
            session: vec![3; 16],
            last_seen_at: DateTime::UNIX_EPOCH,
            ended: false,
            pass: "backfill".to_owned(),
            generation: 9,
        }
    }

    #[test]
    fn an_invalid_link_queue_value_names_its_column_and_keeps_its_cause() {
        let linker: LinkerId = "synthetic.root_session".parse().expect("valid id");
        let entry = stored_entry().into_entry(&linker, 1).expect("a valid row");
        assert_eq!(
            (entry.pass(), entry.generation()),
            (CursorPass::Backfill, 9)
        );
        let cases = [
            (
                "session",
                StoredEntry {
                    session: vec![3; 15],
                    ..stored_entry()
                },
            ),
            (
                "unit",
                StoredEntry {
                    unit: vec![2; 17],
                    ..stored_entry()
                },
            ),
            (
                "unit_kind",
                StoredEntry {
                    unit_kind: "step".to_owned(),
                    ..stored_entry()
                },
            ),
            (
                "pass",
                StoredEntry {
                    pass: "replay".to_owned(),
                    ..stored_entry()
                },
            ),
            (
                "generation",
                StoredEntry {
                    generation: -1,
                    ..stored_entry()
                },
            ),
        ];
        for (column, row) in cases {
            let error = row.into_entry(&linker, 1).expect_err("an invalid row");
            assert_eq!(
                error.to_string(),
                format!("link_queue holds an invalid {column}")
            );
            assert!(error.source().is_some(), "{column}");
        }
    }

    #[test]
    fn lock_keys_keep_their_text() {
        let cursor = CursorKey::Linker {
            id: "synthetic.root_session".parse().expect("valid id"),
            version: 2,
            table: CoreTable::Turn,
            pass: CursorPass::Backfill,
        };
        let scan = scan_key();
        let cases = [
            (
                LockKey::Cursor(&cursor),
                "scry.cursor:synthetic.root_session@2:core_turn:backfill",
            ),
            (
                LockKey::Cursor(&scan),
                "scry.cursor:claude-code/scan:raw_otel_logs:live",
            ),
            (LockKey::ClickHouseMigrations, "scry.ch_migrations"),
            (LockKey::Tenants, "scry.tenants"),
            (LockKey::Generation, "scry.link_queue_generation"),
            (LockKey::ReplayPass, "scry.replay_pass"),
            (LockKey::MonitorRuns, "scry.monitor_runs"),
            (
                LockKey::MonitorMatches(TenantId::from_uuid(Uuid::nil())),
                "scry.monitor_matches:00000000-0000-0000-0000-000000000000",
            ),
        ];
        for (key, text) in cases {
            assert_eq!(key.to_string(), text);
        }
    }
}
