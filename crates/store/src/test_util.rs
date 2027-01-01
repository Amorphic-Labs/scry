//! Helpers for the tests against the dev stores.
//!
//! Connection settings read from the environment that `just test-int` sets, this worktree's
//! test databases, databases of a test's own, and the cursor plans and row headers tests write
//! under. The store's tests use them, and other crates' tests through the `test-util` feature.
//! It also holds the sweep of leftover databases and the worktree listing, which the
//! justfile's store examples run.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{BuildHasher as _, RandomState};
use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::num::{NonZeroU32, NonZeroU64};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, NaiveDate, TimeDelta, TimeZone as _, Utc};
use scry_query::test_util::{metric_query, required_dimensions, snapshot_queries};
use scry_query::{
    CompiledQuery, EmptyBucket, MetricDef, MetricQuery, MetricRow, Param, ParamValue,
    PickedRevision, QueryShape, TimeRange,
};
use scry_schema::{
    EventId, ExtId, HostId, MigrationSet, NormalizerId, RawRef, RawTable, RowHeader, SessionId,
    TenantId,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use sqlx::Connection as _;
use sqlx::postgres::PgConnection;
use uuid::Uuid;

pub use crate::clickhouse::raw::time_column;
pub use crate::clickhouse::sorts_by_session;
use crate::migrate::{
    DictionarySource, READ_OUTPUT_SETTINGS, READERS_JOIN_ALGORITHM, READERS_THREADS_MAX, statements,
};
use crate::naming::{TEST_SUFFIX, WORKTREE_PREFIX};
use crate::postgres::{LockKey, XACT_LOCK_SQL};
use crate::server::monitors::{FenceGeneration, MatchColumn, MatchRow, MatchRun};
use crate::server::replay::{
    BatchScope, QueuedBatch, QueuedStep, RunningNormalizer, SessionBatch, stream_columns,
};
use crate::server::secrets::SecretsRow;
use crate::{
    ClickHouse, ClickHouseConfig, CursorKey, DatabaseName, IdleCursor, LiveCursorKey, LockedCursor,
    LockedLinkerCursor, Password, Plan, PlannedCursor, Postgres, PostgresConfig, SourceTable,
    TableHead, Target, WorktreeSlug, core_migrations, migrate_clickhouse,
};

/// The variable `key`, which `just test-int` sets.
fn env(key: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| panic!("{key} is set by `just test-int`"))
}

/// The port in the variable `key`, which `just test-int` sets to the dev stores'.
fn port(key: &str) -> u16 {
    env(key).parse().expect("a port")
}

/// The dev ClickHouse, as the test user. It reaches the dev Postgres on their compose network,
/// as an install's does.
pub fn clickhouse_config() -> ClickHouseConfig {
    ClickHouseConfig {
        url: format!("http://127.0.0.1:{}", port("SCRY_CLICKHOUSE_PORT")),
        user: "scry".to_owned(),
        password: Password::new(env("SCRY_CLICKHOUSE_PASSWORD")),
        reader_password: Password::new(env("SCRY_CLICKHOUSE_READER_PASSWORD")),
        feature_password: Password::new(env("SCRY_CLICKHOUSE_FEATURE_PASSWORD")),
        postgres_host: "postgres".to_owned(),
        postgres_port: 5432,
    }
}

/// The dev Postgres, as the test user.
pub fn postgres_config() -> PostgresConfig {
    PostgresConfig {
        host: "127.0.0.1".to_owned(),
        port: port("SCRY_POSTGRES_PORT"),
        user: "scry".to_owned(),
        password: Password::new(env("SCRY_POSTGRES_PASSWORD")),
        feature_password: Password::new(env("SCRY_POSTGRES_FEATURE_PASSWORD")),
    }
}

/// The tenant every test database's readers read: the site's tenant of the tests. Tests that
/// check the readers write rows of it beside rows of another tenant.
pub fn site_tenant() -> TenantId {
    TenantId::from_uuid(Uuid::from_u128(0x5c27_0000_0000_4000_8000_0000_0000_0001))
}

/// This worktree's test databases, which every test of core's migrations alone shares.
pub fn test_database() -> DatabaseName {
    let slug = env("SCRY_WORKTREE").parse().expect("a valid worktree slug");
    DatabaseName::for_target(&Target::WorktreeTest(slug))
}

/// This worktree's test databases that every test migrating `sets` shares.
///
/// [`test_database`] for core's alone, else ones named for the other sets' owners
/// ([`shared_slug`]), since the migration runner refuses a database that records an owner its
/// sets don't declare.
pub fn test_database_for(sets: &[MigrationSet]) -> DatabaseName {
    let core = core_migrations();
    let owners: Vec<&str> = sets
        .iter()
        .filter(|set| set.owner() != core.owner())
        .map(|set| set.owner().as_str())
        .collect();
    if owners.is_empty() {
        return test_database();
    }
    let worktree = env("SCRY_WORKTREE").parse().expect("a valid worktree slug");
    DatabaseName::for_target(&Target::WorktreeTest(shared_slug(&worktree, &owners)))
}

/// `<site prefix>-s<7 hex digits>`, from the worktree's [`WorktreeSlug::site_prefix`], which
/// names its owner, and a hash of the whole worktree slug and `owners`, so two worktrees whose
/// names share the prefix never share a database. The `s` keeps the tag from ending in
/// [`RANDOM_HEX_DIGITS`] hex digits, which the sweep before every integration run
/// ([`dedicated_name`]) takes for a test's own leftover database.
fn shared_slug(worktree: &WorktreeSlug, owners: &[&str]) -> WorktreeSlug {
    // FNV-1a, which no toolchain update changes, unlike std's hasher, so the name stays put.
    let named = format!("{}/{}", worktree.as_str(), owners.join("/"));
    let hash = named.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    let prefix = WorktreeSlug::site_prefix(worktree.as_str());
    format!("{prefix}-s{:07x}", hash >> 36)
        .parse()
        .expect("a valid slug")
}

/// A random value; each test process seeds `RandomState` afresh.
pub fn random() -> u128 {
    let hash = |n: u8| u128::from(RandomState::new().hash_one(n));
    (hash(0) << 64) | hash(1)
}

/// Databases of one test's own, named after this worktree, a label and a random suffix, and
/// dropped from both stores when the guard drops, a failed test's included.
///
/// For a test that changes state every test shares: the migration record, or every
/// consumer's cursors; or for one whose cost must not depend on the parts other tests leave
/// in the shared database.
#[derive(Debug)]
#[must_use = "the databases are dropped when the guard drops"]
pub struct DedicatedDatabase(DatabaseName);

impl DedicatedDatabase {
    /// A new name under `label`, which is lowercase letters, digits and hyphens. Nothing is
    /// created until a store connects to it.
    pub fn new(label: &str) -> Self {
        let worktree = env("SCRY_WORKTREE").parse().expect("a valid worktree slug");
        let slug = dedicated_slug(&worktree, label, random());
        Self(DatabaseName::for_target(&Target::WorktreeTest(slug)))
    }
}

/// How many hex digits of a random value end a test's own database's slug: the longest suffix a
/// site adds after its prefix, which [`WorktreeSlug::site_prefix`] leaves room for.
const RANDOM_HEX_DIGITS: usize = WorktreeSlug::SITE_SUFFIX_MAX_LEN;

/// `<site prefix>-<label>-<RANDOM_HEX_DIGITS hex digits of random>`, from the worktree's
/// [`WorktreeSlug::site_prefix`], which names its owner. The label is cut short, or left out,
/// where the whole would pass a slug's length.
fn dedicated_slug(worktree: &WorktreeSlug, label: &str, random: u128) -> WorktreeSlug {
    let prefix = WorktreeSlug::site_prefix(worktree.as_str());
    let random = format!(
        "{:0width$x}",
        random >> (u128::BITS as usize - 4 * RANDOM_HEX_DIGITS),
        width = RANDOM_HEX_DIGITS
    );
    // The room left for `-<label>`; a slug is ASCII, so any byte offset is a character boundary.
    let room = WorktreeSlug::MAX_LEN - prefix.len() - "-".len() - random.len();
    let label = label
        .get(..room.saturating_sub(1))
        .unwrap_or(label)
        .trim_end_matches('-');
    let slug = if label.is_empty() {
        format!("{prefix}-{random}")
    } else {
        format!("{prefix}-{label}-{random}")
    };
    slug.parse().expect("a valid slug")
}

impl Deref for DedicatedDatabase {
    type Target = DatabaseName;

    fn deref(&self) -> &DatabaseName {
        &self.0
    }
}

impl Drop for DedicatedDatabase {
    fn drop(&mut self) {
        // The test's runtime can't block on a future inside it, so a thread of its own runs one.
        let database = self.0.clone();
        let dropped = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime")
                .block_on(drop_databases(&database));
        })
        .join();
        // A second panic while a failed test unwinds would abort the run.
        if !std::thread::panicking() {
            dropped.expect("drops the databases");
        }
    }
}

/// Drops `database` from both stores.
pub async fn drop_databases(database: &DatabaseName) {
    ClickHouse::drop_database(&clickhouse_config(), database)
        .await
        .expect("drops the ClickHouse database");
    Postgres::drop_database(&postgres_config(), database)
        .await
        .expect("drops the Postgres database");
}

/// Drops both databases of each of `sites`, `scry_wt_<slug>` and its `_test`, from both stores,
/// once no sweep ([`plan_sweep`]) is running, and keeps a sweep from dropping meanwhile.
pub async fn drop_site_databases(sites: &[WorktreeSlug]) {
    drop_site_databases_holding(SWEEP_LOCK, sites).await;
}

/// [`drop_site_databases`] under the advisory lock `key`.
async fn drop_site_databases_holding(key: &str, sites: &[WorktreeSlug]) {
    // A sweep dropping one of these databases at the same time races this on its role, and the
    // loser fails.
    let _lock = MaintenanceLock::wait(key).await;
    for site in sites {
        for target in [
            Target::Worktree(site.clone()),
            Target::WorktreeTest(site.clone()),
        ] {
            drop_databases(&DatabaseName::for_target(&target)).await;
        }
    }
}

/// How long ago a leftover database was made before a sweep ([`plan_sweep`]) drops it: far longer
/// than any test runs, so a run in progress keeps its databases.
const SWEEP_AGE: Duration = Duration::from_hours(1);

/// The advisory lock on the maintenance database that a sweep or a prune's drops hold, one at a
/// time. Its key keeps the sweep's first name, which every other checkout's sweep takes too.
const SWEEP_LOCK: &str = "sweep_dedicated_databases";

/// When a Postgres database was made, by its `PG_VERSION` file, written as it is made (the dev
/// role may read it); NULL once a drop has removed the file, before the drop commits.
const POSTGRES_MADE_SQL: &str =
    "(pg_stat_file('base/' || oid || '/PG_VERSION', true)).modification";

/// Finds the leftover databases in the dev stores that [`SweepPlan::apply`] drops.
///
/// They are those made more than [`SWEEP_AGE`] ago that tests made for themselves
/// ([`DedicatedDatabase`]), of any worktree, and both databases of each site of a worktree git no
/// longer lists, `scry_wt_<slug>` and its `_test`. The plan holds the sweep lock until it is
/// applied or dropped.
///
/// Fails, before it reaches the stores and so dropping nothing, when git can't list the worktrees
/// of `repo`, a checkout of the repository (a copy without its `.git`, say), or lists none.
///
/// A test drops its own databases when it ends, but a run killed mid-test (Ctrl-C, a timeout, a
/// crash) never runs the drop, and removing a worktree leaves its sites' databases, so each
/// integration run sweeps before it starts. Databases a Postgres connection or a ClickHouse query
/// is open on stay, and so do every listed worktree's own test databases, even one whose name ends
/// as a test's own does. A database old in neither store, such as a ClickHouse one with no tables
/// and no old Postgres twin, stays too: an empty ClickHouse database costs nothing, and the catalog
/// keeps no time for it that tells a killed run's from one a running test has just made. While
/// another sweep runs, the plan is empty, since that one drops the same databases; while
/// [`drop_site_databases`] runs, it is empty too, and the databases it skips wait for the next
/// sweep.
pub async fn plan_sweep(repo: &Path) -> Result<SweepPlan, ListWorktreesError> {
    let worktrees = list_worktrees(repo)?;
    // Two sweeps dropping one database race on its role, and the loser fails.
    let Some(mut lock) = MaintenanceLock::try_take(SWEEP_LOCK).await else {
        return Ok(SweepPlan {
            databases: Vec::new(),
            _lock: None,
        });
    };

    let old_databases: Vec<String> = fetch_clickhouse_databases_older_than(SWEEP_AGE)
        .await
        .into_iter()
        .chain(fetch_postgres_databases_older_than(&mut lock.admin, SWEEP_AGE).await)
        .collect();
    let busy = fetch_busy_databases(&mut lock.admin).await;
    Ok(SweepPlan {
        databases: sweepable_databases(&old_databases, &busy, &worktrees),
        _lock: Some(lock),
    })
}

/// The leftover databases a sweep found ([`plan_sweep`]), which [`SweepPlan::databases`] lists for
/// a dry run and [`SweepPlan::apply`] drops.
#[must_use = "nothing is dropped until the plan is applied"]
pub struct SweepPlan {
    /// The databases to drop, sorted.
    databases: Vec<DatabaseName>,
    /// The sweep lock, held until the drops end; `None` when another sweep or a prune held it, and
    /// the plan is empty.
    _lock: Option<MaintenanceLock>,
}

impl SweepPlan {
    /// The databases [`SweepPlan::apply`] drops, sorted.
    pub fn databases(&self) -> &[DatabaseName] {
        &self.databases
    }

    /// Drops each of the plan's databases from both stores, and returns their names, sorted.
    pub async fn apply(self) -> Vec<DatabaseName> {
        let Self { databases, _lock } = self;
        for database in &databases {
            drop_databases(database).await;
        }
        databases
    }
}

/// The leftover databases among `old_databases` that no connection or query in `busy` is open on,
/// once each, sorted: tests' own, and those of sites of worktrees missing from `worktrees`, every
/// worktree git lists.
fn sweepable_databases(
    old_databases: &[String],
    busy: &BTreeSet<String>,
    worktrees: &Worktrees,
) -> Vec<DatabaseName> {
    let names: BTreeSet<&str> = old_databases
        .iter()
        .map(String::as_str)
        .filter(|name| !busy.contains(*name))
        .collect();
    names
        .into_iter()
        .filter_map(|name| {
            dedicated_name(name, worktrees).or_else(|| dead_site_database(name, worktrees))
        })
        .collect()
}

/// Whether `site` belongs to none of `worktrees`, every worktree git lists.
pub fn is_dead_site(site: &WorktreeSlug, worktrees: &Worktrees) -> bool {
    !worktrees.0.iter().any(|worktree| site.is_site_of(worktree))
}

/// `name` as a database of a dead site ([`is_dead_site`]), `scry_wt_<slug>` or its `_test`, or
/// `None` for an install's, a live site's, or a name no slug's database has.
fn dead_site_database(name: &str, worktrees: &Worktrees) -> Option<DatabaseName> {
    let site = name.strip_prefix(WORKTREE_PREFIX)?;
    let (site, target): (_, fn(WorktreeSlug) -> Target) = match site.strip_suffix(TEST_SUFFIX) {
        Some(site) => (site, Target::WorktreeTest),
        None => (site, Target::Worktree),
    };
    let site: WorktreeSlug = site.replace('_', "-").parse().ok()?;
    if !is_dead_site(&site, worktrees) {
        return None;
    }
    // A name holding a hyphen maps to a slug whose database is another name.
    Some(DatabaseName::for_target(&target(site))).filter(|database| database.as_str() == name)
}

/// The folder name of every worktree git lists for a checkout, at least one ([`list_worktrees`]):
/// with none, every site would read as dead.
#[derive(Debug)]
pub struct Worktrees(Vec<String>);

impl Worktrees {
    /// `names`, or `None` when it holds none.
    fn new(names: Vec<String>) -> Option<Self> {
        (!names.is_empty()).then_some(Self(names))
    }
}

/// The folder name of every worktree git lists for `repo`, a checkout of the repository.
///
/// The main checkout's are included, and so are those of removed folders git hasn't pruned.
/// Fails when git doesn't run, can't list them or lists none, never returning a partial or empty
/// list in their place, so no caller misses a worktree that still exists.
pub fn list_worktrees(repo: &Path) -> Result<Worktrees, ListWorktreesError> {
    let listed = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["worktree", "list", "--porcelain", "-z"])
        .output()
        .map_err(|source| ListWorktreesError::Run {
            repo: repo.to_owned(),
            source,
        })?;
    if !listed.status.success() {
        return Err(ListWorktreesError::Refused {
            repo: repo.to_owned(),
            stderr: String::from_utf8_lossy(&listed.stderr)
                .trim_end()
                .to_owned(),
        });
    }
    Worktrees::new(worktree_names(&String::from_utf8_lossy(&listed.stdout))).ok_or_else(|| {
        ListWorktreesError::Empty {
            repo: repo.to_owned(),
        }
    })
}

/// Why [`list_worktrees`] has no list.
#[derive(Debug, thiserror::Error)]
pub enum ListWorktreesError {
    /// git didn't start.
    #[error("cannot run git to list the worktrees of {repo}")]
    Run {
        /// The checkout.
        repo: PathBuf,
        /// Why git didn't start.
        #[source]
        source: std::io::Error,
    },
    /// git refused, as in a folder that holds no repository.
    #[error("git cannot list the worktrees of {repo}: {stderr}")]
    Refused {
        /// The checkout.
        repo: PathBuf,
        /// What git printed.
        stderr: String,
    },
    /// git listed no worktree, not even the checkout's own.
    #[error("git lists no worktree of {repo}")]
    Empty {
        /// The checkout.
        repo: PathBuf,
    },
}

/// The folder names `porcelain`, the output of `git worktree list --porcelain -z`, lists. Each
/// field ends in a NUL, so a path's quotes, spaces and newlines stay in its name.
fn worktree_names(porcelain: &str) -> Vec<String> {
    porcelain
        .split('\0')
        .filter_map(|field| field.strip_prefix("worktree "))
        .filter_map(|path| Path::new(path).file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .collect()
}

/// A connection to the dev Postgres's maintenance database, `postgres`.
async fn connect_maintenance() -> PgConnection {
    PgConnection::connect_with(&postgres_config().connect_options().database("postgres"))
        .await
        .expect("connects to the maintenance database")
}

/// A session advisory lock on the dev Postgres's maintenance database, held until the guard, and
/// with it the connection that took the lock, drops.
#[must_use = "the lock is let go when the guard drops"]
struct MaintenanceLock {
    /// The session holding the lock, which the holder may also query on.
    admin: PgConnection,
}

impl MaintenanceLock {
    /// The lock `key`, once no other session holds it.
    async fn wait(key: &str) -> Self {
        let mut admin = connect_maintenance().await;
        sqlx::query("SELECT pg_advisory_lock(hashtextextended($1, 0))")
            .bind(key)
            .execute(&mut admin)
            .await
            .expect("takes the advisory lock");
        Self { admin }
    }

    /// The lock `key`, or `None` while another session holds it.
    async fn try_take(key: &str) -> Option<Self> {
        let mut admin = connect_maintenance().await;
        // The key hashed as `wait` hashes it, so a lock tried and one waited for exclude each
        // other.
        let has_lock: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1, 0))")
                .bind(key)
                .fetch_one(&mut admin)
                .await
                .expect("tries the advisory lock");
        has_lock.then_some(Self { admin })
    }
}

/// The worktrees' ClickHouse databases whose earliest table was made more than `age` ago, sorted.
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse query parameters are spelled {name:Type}"
)]
async fn fetch_clickhouse_databases_older_than(age: Duration) -> Vec<String> {
    // A table's metadata time is when it was made, or last altered: migrations make every table
    // as the test starts.
    clickhouse_config()
        .client()
        .query(
            "SELECT database FROM system.tables WHERE startsWith(database, {prefix:String}) \
             GROUP BY database \
             HAVING min(metadata_modification_time) < now() - toIntervalSecond({age:UInt32}) \
             ORDER BY database",
        )
        .param("prefix", WORKTREE_PREFIX)
        .param(
            "age",
            u32::try_from(age.as_secs()).expect("an age in seconds fits"),
        )
        .fetch_all()
        .await
        .expect("lists the ClickHouse databases by age")
}

/// The worktrees' Postgres databases made more than `age` ago, sorted. One a drop is removing
/// is left out, being gone once that drop commits.
async fn fetch_postgres_databases_older_than(
    admin: &mut PgConnection,
    age: Duration,
) -> Vec<String> {
    // `POSTGRES_MADE_SQL` is a constant with no value in it, so the text is safe.
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT datname::text FROM pg_database WHERE starts_with(datname, $1) \
         AND {POSTGRES_MADE_SQL} < now() - make_interval(secs => $2) \
         ORDER BY datname"
    )))
    .bind(WORKTREE_PREFIX)
    .bind(age.as_secs_f64())
    .fetch_all(admin)
    .await
    .expect("lists the Postgres databases by age")
}

/// The databases a ClickHouse query or a Postgres connection is open on.
async fn fetch_busy_databases(admin: &mut PgConnection) -> BTreeSet<String> {
    let mut busy: BTreeSet<String> = clickhouse_config()
        .client()
        .query("SELECT DISTINCT current_database FROM system.processes ORDER BY current_database")
        .fetch_all::<String>()
        .await
        .expect("lists the ClickHouse databases a query is running on")
        .into_iter()
        .collect();
    busy.extend(
        sqlx::query_scalar::<_, String>(
            "SELECT DISTINCT datname::text FROM pg_stat_activity WHERE datname IS NOT NULL",
        )
        .fetch_all(admin)
        .await
        .expect("lists the Postgres databases with a connection open"),
    );
    busy
}

/// `name` as a test's own database, or `None` for an install's, a worktree's own, shared or
/// end-to-end one, or a listed worktree's own whose name ends as a test's does. `worktrees` names
/// every worktree git lists.
fn dedicated_name(name: &str, worktrees: &Worktrees) -> Option<DatabaseName> {
    let slug = WorktreeSlug::of_test_database(name)?;
    // A test's own slug ends in `-` and the hex digits `dedicated_slug` draws; no shared or
    // end-to-end site does, but a worktree's own name may.
    let is_dedicated = slug.as_str().rsplit_once('-').is_some_and(|(_, tail)| {
        tail.len() == RANDOM_HEX_DIGITS && tail.bytes().all(|b| b.is_ascii_hexdigit())
    });
    (is_dedicated && !worktrees.0.iter().any(|worktree| worktree == slug.as_str()))
        .then(|| DatabaseName::for_target(&Target::WorktreeTest(slug)))
}

/// The head of `table`, which exists.
pub async fn head(clickhouse: &ClickHouse, table: SourceTable) -> TableHead {
    clickhouse
        .read_heads()
        .await
        .expect("reads")
        .get(table)
        .expect("the table exists")
}

/// The revision a reveal of the site tenant's content row `row` of session `session` sends: that
/// of the row the reveal selects. Panics unless such a row is stored.
pub async fn content_revision(
    clickhouse: &ClickHouse,
    session: SessionId,
    row: SecretsRow,
) -> PickedRevision {
    #[derive(Deserialize)]
    struct Revision {
        revision: (u32, u64),
    }
    let sql = format!(
        "SELECT max({pick}) AS revision FROM {table} \
         WHERE session_id = toFixedString(unhex({{session:String}}), 16) \
            AND event_id = toFixedString(unhex({{id:String}}), 16) \
         GROUP BY event_id",
        pick = row.pick(),
        table = row.table(),
    );
    let params = vec![
        Param::new("session", ParamValue::Text(session.to_string())),
        Param::new("id", ParamValue::Text(row.event_id().to_string())),
    ];
    let revisions: Vec<Revision> = clickhouse
        .fetch(&CompiledQuery::new(sql, params))
        .await
        .expect("the feature reader reads the content row's revision");
    let [
        Revision {
            revision: (normalizer_version, content_hash),
        },
    ] = revisions.as_slice()
    else {
        panic!("no content row {row:?} of session {session}");
    };
    PickedRevision {
        normalizer_version: *normalizer_version,
        content_hash: *content_hash,
    }
}

/// The head of a table recorded as `uuid` whose blocks run from 1 to `block_max`.
pub const fn head_up_to(uuid: Uuid, block_max: u64) -> TableHead {
    TableHead {
        uuid,
        block_min: Some(1),
        block_max: Some(block_max),
    }
}

/// The head block of `table`, 0 when it has no active part.
pub async fn block_max(clickhouse: &ClickHouse, table: SourceTable) -> u64 {
    head(clickhouse, table).await.block_max.unwrap_or(0)
}

/// A synthetic row header of `tenant`'s event `event_id` on `stream`, read from block 1201 of
/// the raw logs.
pub fn header(tenant: TenantId, event_id: EventId, stream: &str) -> RowHeader {
    RowHeader {
        tenant_id: tenant,
        event_id,
        ts: Utc
            .with_ymd_and_hms(2026, 1, 2, 3, 4, 5)
            .single()
            .expect("a valid time")
            + TimeDelta::nanoseconds(123_456_789),
        host: Some(HostId::from_uuid(Uuid::from_u128(9))),
        stream: stream.parse().expect("valid stream"),
        harness_version: Some("1.2.3".parse().expect("valid version")),
        normalizer_version: 1,
        raw_ref: RawRef {
            table: RawTable::Logs,
            block: 1201,
            offset: 3,
        },
        attributes: BTreeMap::from([("synthetic.flag".to_owned(), "on".to_owned())]),
    }
}

/// The key of a new scan of the raw logs, with a random owner.
pub fn scan_key() -> CursorKey {
    CursorKey::Scan {
        owner: format!("test-s{:08x}", random() >> 96)
            .parse()
            .expect("a valid id"),
        table: RawTable::Logs,
    }
}

/// A new normalizer's id, random.
pub fn normalizer_id() -> NormalizerId {
    format!("test.n{:08x}", random() >> 96)
        .parse()
        .expect("a valid name")
}

/// Locks `key` through the lock of its kind; a linker's table must not have been recreated.
pub async fn lock(postgres: &Postgres, key: CursorKey, uuid: Uuid) -> LockedCursor {
    let live = match key {
        CursorKey::Linker {
            id,
            version,
            table,
            pass,
        } => {
            return match postgres
                .lock_linker_cursor(&id, version, table, pass, uuid)
                .await
                .expect("locks")
            {
                LockedLinkerCursor::Current(cursor) => cursor,
                LockedLinkerCursor::TableRecreated => panic!("the table wasn't recreated"),
            };
        }
        CursorKey::Scan { owner, table } => LiveCursorKey::scan(owner, table),
    };
    postgres.lock_live_cursor(live, uuid).await.expect("locks")
}

/// Adds `tenant` beside the install's first; [`Postgres::install_tenant`] only ever inserts the first.
pub async fn add_tenant(postgres: &Postgres, tenant: TenantId) {
    sqlx::query("INSERT INTO tenants (tenant_id) VALUES ($1)")
        .bind(tenant.as_uuid())
        .execute(&postgres.pool)
        .await
        .expect("inserts the tenant");
}

/// A run of `tenant`'s match monitor `monitor_id` keeping one row of each of `sessions`.
///
/// Its SQL hashes to `sql_sha256`, it was due and ran at `scheduled_at`, and it took
/// `capture_generation` before its query; each row holds its session in a `session_id` column.
pub fn match_run(
    tenant: TenantId,
    monitor_id: Uuid,
    sql_sha256: &'static str,
    scheduled_at: DateTime<Utc>,
    capture_generation: FenceGeneration,
    sessions: &[SessionId],
) -> MatchRun {
    MatchRun {
        tenant_id: tenant,
        monitor_id,
        scheduled_at,
        ran_at: scheduled_at,
        capture_generation,
        sql_sha256,
        columns: vec![MatchColumn {
            name: "session_id".to_owned(),
            r#type: "String".to_owned(),
        }],
        rows_past_bound: 0,
        rows: sessions
            .iter()
            .map(|&session_id| MatchRow {
                session_id,
                alert_id: None,
                cells: vec![serde_json::json!(session_id.to_string())],
            })
            .collect(),
    }
}

/// The fence generation `value`, as a match run that took it before its query holds it.
pub const fn fence_generation(value: i64) -> FenceGeneration {
    FenceGeneration(value)
}

/// The sessions of `tenant`'s kept match rows, in order, as the store's own user reads them.
pub async fn kept_match_sessions(postgres: &Postgres, tenant: TenantId) -> Vec<SessionId> {
    let sessions: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT session_id FROM monitor_match_rows WHERE tenant_id = $1 ORDER BY session_id",
    )
    .bind(tenant.as_uuid())
    .fetch_all(&postgres.pool)
    .await
    .expect("reads the rows");
    sessions
        .into_iter()
        .map(|bytes| SessionId::from_bytes(bytes.try_into().expect("16 bytes")))
        .collect()
}

/// A transaction holding `tenant`'s monitor-matches lock alone, as a purge's end holds it, so a
/// run's write of kept match rows waits until [`HeldMonitorMatches::release`].
#[must_use = "the lock is released when dropped"]
pub struct HeldMonitorMatches(sqlx::Transaction<'static, sqlx::Postgres>);

impl HeldMonitorMatches {
    /// Takes it on `postgres`'s database.
    pub async fn take(postgres: &Postgres, tenant: TenantId) -> Self {
        let mut tx = postgres.pool.begin().await.expect("begins");
        sqlx::query(XACT_LOCK_SQL)
            .bind(LockKey::MonitorMatches(tenant).to_string())
            .execute(&mut *tx)
            .await
            .expect("locks");
        Self(tx)
    }

    /// Ends the transaction, which releases the lock.
    pub async fn release(self) {
        self.0.commit().await.expect("commits");
    }
}

/// A transaction as the store's own user holding a table locked against every read, so a read
/// of it waits until [`HeldTable::commit`], which commits what [`HeldTable::execute`] ran
/// meanwhile.
#[must_use = "the lock is released when dropped"]
pub struct HeldTable(sqlx::Transaction<'static, sqlx::Postgres>);

impl HeldTable {
    /// Takes `table`'s lock on `postgres`'s database.
    pub async fn take(postgres: &Postgres, table: &str) -> Self {
        let mut tx = postgres.pool.begin().await.expect("begins");
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "LOCK TABLE {table} IN ACCESS EXCLUSIVE MODE"
        )))
        .execute(&mut *tx)
        .await
        .expect("locks");
        Self(tx)
    }

    /// Runs `statement` in the transaction.
    pub async fn execute(&mut self, statement: &str) {
        sqlx::query(sqlx::AssertSqlSafe(statement.to_owned()))
            .execute(&mut *self.0)
            .await
            .expect("runs the statement");
    }

    /// Ends the transaction, which releases the lock.
    pub async fn commit(self) {
        self.0.commit().await.expect("commits");
    }
}

/// Stores `normalizers`' versions as the ones `owner`'s scans last mapped with, as an earlier
/// start of them did, unless a version of a normalizer is stored already; no run starts.
pub async fn store_scan_versions(
    postgres: &Postgres,
    owner: &ExtId,
    normalizers: &[RunningNormalizer],
) {
    for RunningNormalizer {
        normalizer,
        version,
        streams,
    } in normalizers
    {
        let (raw_tables, streams) = stream_columns(streams);
        sqlx::query(
            "INSERT INTO normalizer_versions (owner, normalizer, version, raw_tables, streams) \
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
        )
        .bind(owner.as_str())
        .bind(normalizer.as_str())
        .bind(i32::try_from(*version).expect("a test version fits"))
        .bind(raw_tables)
        .bind(streams)
        .execute(&postgres.pool)
        .await
        .expect("stores the version");
    }
}

/// Runs `statement` on `postgres`'s database as the store's own user, which owns the tables,
/// for what no store method does, such as a trigger that makes a test's write fail.
pub async fn execute_as_owner(postgres: &Postgres, statement: &str) {
    sqlx::query(sqlx::AssertSqlSafe(statement.to_owned()))
        .execute(&postgres.pool)
        .await
        .expect("runs the statement");
}

/// How many running queries have the id `query_id`.
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse query parameters are spelled {name:Type}"
)]
pub async fn running_count(clickhouse: &ClickHouse, query_id: Uuid) -> u64 {
    clickhouse
        .client
        .query("SELECT count() FROM system.processes WHERE query_id = {query_id:String}")
        .param("query_id", query_id.to_string())
        .fetch_one()
        .await
        .expect("reads the running queries")
}

/// Asserts that query `query_id` ran and was killed, so it runs no more.
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse query parameters are spelled {name:Type}"
)]
pub async fn assert_killed(clickhouse: &ClickHouse, query_id: Uuid) {
    assert_eq!(running_count(clickhouse, query_id).await, 0);
    clickhouse
        .client
        .query("SYSTEM FLUSH LOGS")
        .execute()
        .await
        .expect("flushes the query log");
    let codes: Vec<i32> = clickhouse
        .client
        .query(
            "SELECT exception_code FROM system.query_log WHERE query_id = {query_id:String} \
             AND type = 'ExceptionWhileProcessing'",
        )
        .param("query_id", query_id.to_string())
        .fetch_all()
        .await
        .expect("reads the query log");
    // QUERY_WAS_CANCELLED, which only a KILL gives.
    assert_eq!(codes, [394]);
}

/// Begins the next replay batch of up to `sessions_max` sessions, as its steps; none when no step
/// is left.
pub async fn begin_steps(postgres: &Postgres, sessions_max: NonZeroU32) -> Vec<QueuedStep> {
    postgres
        .begin_next_batch(sessions_max, BatchScope::Any)
        .await
        .expect("begins")
        .map_or_default(|batch| batch.steps().to_vec())
}

/// Begins the next replay batch of up to `sessions_max` sessions, which must be a batch of session
/// steps.
pub async fn begin_sessions(postgres: &Postgres, sessions_max: NonZeroU32) -> SessionBatch {
    match postgres
        .begin_next_batch(sessions_max, BatchScope::Any)
        .await
        .expect("begins")
    {
        Some(QueuedBatch::Sessions(batch)) => batch,
        other => panic!("a batch of session steps, not {other:?}"),
    }
}

/// Begins the next replay step alone, as a batch of one; `None` when no step is left.
pub async fn begin_one(postgres: &Postgres) -> Option<QueuedStep> {
    postgres
        .begin_next_batch(NonZeroU32::MIN, BatchScope::Any)
        .await
        .expect("begins")
        .map(|batch| batch.steps()[0].clone())
}

/// Locks `key`, which no plan holds.
pub async fn lock_idle(postgres: &Postgres, key: CursorKey, uuid: Uuid) -> IdleCursor {
    match lock(postgres, key, uuid).await {
        LockedCursor::Idle(cursor) => cursor,
        LockedCursor::Planned(_) => panic!("expected an idle cursor"),
    }
}

/// Locks `key` and plans its next range up to block `hi`, of at most 1,000 blocks.
pub async fn plan_cursor(
    postgres: &Postgres,
    key: CursorKey,
    uuid: Uuid,
    hi: u64,
) -> PlannedCursor {
    let cap = NonZeroU64::new(1000).expect("non-zero");
    match lock_idle(postgres, key, uuid)
        .await
        .plan(hi, cap)
        .await
        .expect("plans")
    {
        Plan::Planned(plan) => plan,
        Plan::UpToDate(_) => panic!("expected a plan"),
    }
}

/// Which of a test's own queries [`query_log`] reads.
#[derive(Clone, Copy, Debug)]
pub enum OwnQueries<'a> {
    /// Every query in the database, for a test with a database of its own.
    InDatabase(&'a DatabaseName),
    /// Inserts whose deduplication token starts with `<prefix>@` or `<prefix>:`: a linker's,
    /// whose token names its version, or a scan's, whose token names none, for a test on the
    /// shared test database, where other tests' queries run too.
    InsertedUnder(&'a str),
}

impl OwnQueries<'_> {
    /// A condition true of these queries in both `system.processes` and `system.query_log`.
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "ClickHouse query parameters are spelled {name:Type}"
    )]
    const fn condition(self) -> &'static str {
        match self {
            Self::InDatabase(_) => "current_database = {own_database:String}",
            Self::InsertedUnder(_) => {
                "(startsWith(Settings['insert_deduplication_token'], {own_prefix:String} || '@') \
                 OR startsWith(Settings['insert_deduplication_token'], {own_prefix:String} || ':'))"
            }
        }
    }

    /// `query` with the condition's parameter bound.
    fn bind(self, query: clickhouse::query::Query) -> clickhouse::query::Query {
        match self {
            Self::InDatabase(database) => query.param("own_database", database.as_str()),
            Self::InsertedUnder(prefix) => query.param("own_prefix", prefix),
        }
    }
}

/// `SELECT <columns> FROM system.query_log WHERE <own> AND (<filter>)`, for the caller to bind
/// any parameters `filter` names and fetch.
///
/// It waits until every one of `own` that ran has finished, then flushes ClickHouse's logs, so
/// the log holds them all. Panics after 30 seconds of waiting.
pub async fn query_log(
    client: &clickhouse::Client,
    own: OwnQueries<'_>,
    columns: &str,
    filter: &str,
) -> clickhouse::query::Query {
    // Over HTTP, ClickHouse answers a query before it queues the query's log entry, and drops the
    // query from `system.processes` only after (`executeQuery`, `BlockIO`), so a flush right
    // after an answer can miss the entry.
    let running = format!(
        "SELECT count() FROM system.processes WHERE query_id != queryID() AND {}",
        own.condition()
    );
    let finished = async {
        while own
            .bind(client.query(&running))
            .fetch_one::<u64>()
            .await
            .expect("reads the running queries")
            > 0
        {
            // test-wait: poll for outstanding queries before flushing the query log.
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(30), finished)
        .await
        .expect("the queries finish");
    client
        .query("SYSTEM FLUSH LOGS")
        .execute()
        .await
        .expect("flushes the logs");
    own.bind(client.query(&format!(
        "SELECT {columns} FROM system.query_log WHERE {} AND ({filter})",
        own.condition()
    )))
}

/// Waits until a lock request of `postgres` waits for an advisory lock another holder has,
/// such as a cursor's lock, or a session of its database waits for a transaction's one.
///
/// Panics after 30 seconds.
pub async fn wait_for_blocked_advisory_lock(postgres: &Postgres) {
    let blocked = async {
        while postgres.lock_session.waiting() == 0
            && !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT FROM pg_locks l JOIN pg_database d ON d.oid = l.database \
               WHERE l.locktype = 'advisory' AND NOT l.granted AND d.datname = current_database())",
            )
            .fetch_one(&postgres.pool)
            .await
            .expect("reads the locks")
        {
            // test-wait: poll advisory lock contention until the deadline.
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(30), blocked)
        .await
        .expect("a session waits for an advisory lock");
}

/// Waits until a session of `postgres`'s database waits for a table's lock another holds, as a
/// read of a [`HeldTable`] does; panics after 30 seconds.
pub async fn wait_for_blocked_table_lock(postgres: &Postgres) {
    let blocked = async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT FROM pg_locks l JOIN pg_database d ON d.oid = l.database \
             WHERE l.locktype = 'relation' AND NOT l.granted AND d.datname = current_database())",
        )
        .fetch_one(&postgres.pool)
        .await
        .expect("reads the locks")
        {
            // test-wait: poll table lock contention until the deadline.
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(30), blocked)
        .await
        .expect("a session waits for a table's lock");
}

/// Waits until no lock request of `postgres` waits for another holder, as once each waiting
/// request's caller has stopped waiting; panics after 5 seconds.
pub async fn wait_for_no_waiting_lock_request(postgres: &Postgres) {
    let idle = async {
        while postgres.lock_session.waiting() > 0 {
            // test-wait: poll lock requests until the deadline.
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), idle)
        .await
        .expect("no lock request waits");
}

/// Each table read of the `EXPLAIN indexes = 1` plan `plan` with its primary-key condition.
pub fn key_conditions(plan: &str) -> Vec<(&str, &str)> {
    plan.split("ReadFromMergeTree (")
        .skip(1)
        .map(|read| {
            let table = read.split(')').next().expect("a table name");
            let condition = read
                .split("PrimaryKey")
                .nth(1)
                .and_then(|key| key.split("Condition:").nth(1))
                .and_then(|condition| condition.lines().next())
                .expect("a primary-key condition");
            (table, condition)
        })
        .collect()
}

/// Asserts that the plan `plan` ([`HttpClickHouse::explain`]'s) reads `table`, and that every read
/// of it applies its skip index `index`.
///
/// `index` is named `<column>_idx`. A read applies it when it is a bloom filter the plan lists
/// while the read's prewhere looks the column up in a set, or any index that drops granules.
pub fn assert_reads_apply_skip_index(plan: &str, table: &str, index: &str) {
    let reads: Vec<_> = table_reads(plan)
        .into_iter()
        .filter(|(read, _)| *read == table)
        .collect();
    assert!(!reads.is_empty(), "the plan reads {table}:\n{plan}");
    for (_, lines) in reads {
        assert!(
            is_applying_skip_index(&lines, index),
            "a read of {table} doesn't apply {index}:\n{plan}"
        );
    }
}

/// Asserts that the plan of `query`, read as `tenant`'s, keeps each table's reads to its key.
///
/// The plan reads exactly the tables of `reads`, each `(table, key, unkeyed)`: every read keeps
/// to the tenant, and all but `unkeyed` reads of `table` keep to its sort-key column `key` in
/// their primary-key condition.
///
/// # Panics
///
/// When a read breaks this, and when `tenant` has no rows in a table of `reads`, since ClickHouse
/// plans a read of a table with no parts as `ReadNothing`.
#[track_caller]
pub fn assert_reads_are_keyed<R>(
    ch: &HttpClickHouse,
    tenant: TenantId,
    query: &CompiledQuery<R>,
    reads: &[(&str, &str, usize)],
) {
    assert_has_rows_in(
        ch,
        tenant,
        "the query",
        reads.iter().map(|&(table, ..)| table),
    );
    let plan = ch.reading(tenant).explain(query);
    assert!(!plan.contains("ReadNothing"), "an empty read:\n{plan}");
    let plan_reads = table_reads(&plan);
    let tables: BTreeSet<&str> = plan_reads.iter().map(|(table, _)| *table).collect();
    let declared: BTreeSet<&str> = reads.iter().map(|&(table, ..)| table).collect();
    assert_eq!(tables, declared, "the tables read:\n{plan}");
    let tenant_key = format!("tenant_id in ['{tenant}'");
    for &(table, key, unkeyed) in reads {
        let conditions: Vec<&str> = plan_reads
            .iter()
            .filter(|(read, _)| *read == table)
            .map(|(_, lines)| primary_key_condition(lines))
            .collect();
        assert!(
            conditions
                .iter()
                .all(|condition| condition.contains(&tenant_key)),
            "{table} without the tenant: {conditions:?}"
        );
        let key = format!("({key} in ");
        assert_eq!(
            conditions
                .iter()
                .filter(|condition| !condition.contains(&key))
                .count(),
            unkeyed,
            "{table} reads without {key}…: {conditions:?}"
        );
    }
}

/// Every statement of the core migrations as the runner runs them on `database`, its
/// dictionaries' source filled in.
pub fn core_statements(database: &DatabaseName) -> Vec<String> {
    let (clickhouse, postgres) = (clickhouse_config(), postgres_config());
    let source = DictionarySource {
        host: &clickhouse.postgres_host,
        port: clickhouse.postgres_port,
        user: database.feature_user(),
        password: &postgres.feature_password,
        database,
    };
    core_migrations()
        .migrations()
        .iter()
        .flat_map(|migration| statements(migration.sql))
        .map(|sql| source.fill(sql))
        .collect()
}

/// Both stores on one database, with the ClickHouse migration sets a test names applied and
/// [`site_tenant`] as the readers' tenant.
#[derive(Debug)]
pub struct TestStores {
    /// The ClickHouse database, with the raw and core tables.
    pub clickhouse: ClickHouse,
    /// The Postgres database, with the cursor and queue tables.
    pub postgres: Postgres,
}

impl TestStores {
    /// Connects to `database` in both stores, creating it where it is missing, and migrates
    /// Postgres and, in ClickHouse, `sets`.
    pub async fn migrated(database: DatabaseName, sets: &[MigrationSet]) -> Self {
        Self::migrated_reading(database, sets, site_tenant()).await
    }

    /// [`TestStores::migrated`] on this worktree's test databases of `sets`
    /// ([`test_database_for`]), which every test migrating `sets` shares.
    pub async fn migrated_for(sets: &[MigrationSet]) -> Self {
        Self::migrated(test_database_for(sets), sets).await
    }

    /// [`TestStores::migrated`], with `tenant` as the readers' tenant.
    pub async fn migrated_reading(
        database: DatabaseName,
        sets: &[MigrationSet],
        tenant: TenantId,
    ) -> Self {
        let clickhouse = ClickHouse::new(&clickhouse_config(), database.clone());
        let postgres = Postgres::connect(&postgres_config(), database)
            .await
            .expect("connects");
        postgres.migrate().await.expect("Postgres migrates");
        migrate_clickhouse(&clickhouse, &postgres, sets, tenant)
            .await
            .expect("ClickHouse migrates");
        Self {
            clickhouse,
            postgres,
        }
    }
}

/// A test database over ClickHouse's HTTP interface, as the test user or as the database's
/// feature reader.
///
/// It talks over a bare `TcpStream`, binding parameters as `param_<name>` and sending a compiled
/// query's range as the settings its views and records read, so a query runs exactly as
/// compiled. Every call panics on an error, as a test should.
pub struct HttpClickHouse {
    config: ClickHouseConfig,
    database: DatabaseName,
    login: Login,
}

/// What ClickHouse sends back for one request.
enum Reply {
    /// A 200, with the rows.
    Answer(String),
    /// Any other status, with the error's text.
    Refusal(String),
}

/// A generation of the consumer the `linker` parameter names, of the tenant the `tenant_id`
/// parameter binds, above every one it holds. It is the clock in nanoseconds when that is higher,
/// so two tests storing one tenant's rows at once draw different generations, as the link queue's
/// sequence gives them, and never write one batch twice.
const NEXT_BATCH_GENERATION: &str = "SELECT greatest(max(generation) + 1, \
    toUInt64(toUnixTimestamp64Nano(now64(9)))) FROM core_link \
    WHERE tenant_id = {tenant_id:UUID} AND linker = {linker:String}";

/// A header per session of `table`'s rows of the batch of the tenant the `tenant_id` parameter
/// binds, which the `linker`, `linker_version` and `generation` parameters name, for each session
/// that has any. The readers key a header only on its `unit`, `linker`, `linker_version`,
/// `generation` and `kind = 'batch'`, so its `unit_version` and `unit_digest` are placeholders,
/// unlike the ones `LinkBatch` writes.
fn batch_headers_sql(table: &str) -> String {
    format!(
        "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, \
            unit_version, unit_digest, kind, child_event_id, parent_event_id) \
         SELECT DISTINCT tenant_id, {{linker:String}}, {{linker_version:UInt32}}, session_id, \
            {{generation:UInt64}}, 0, toFixedString(unhex(repeat('00', 16)), 16), 'batch', \
            session_id, NULL \
         FROM {table} \
         WHERE tenant_id = {{tenant_id:UUID}} AND generation = {{generation:UInt64}}"
    )
}

/// A header per day of the batch of the slow thresholds consumer that the `tenant_id`, `linker`,
/// `linker_version`, `generation` and `days` parameters name, keyed by the day's 16-byte unit,
/// with placeholders as in [`batch_headers_sql`].
fn day_batch_headers_sql() -> String {
    format!(
        "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, \
            unit_version, unit_digest, kind, child_event_id, parent_event_id) \
         SELECT {{tenant_id:UUID}}, {{linker:String}}, {{linker_version:UInt32}}, \
            toFixedString(toString(day), 16), {{generation:UInt64}}, 0, \
            toFixedString(unhex(repeat('00', 16)), 16), 'batch', \
            toFixedString(toString(day), 16), NULL \
         FROM (SELECT arrayJoin({}) AS day)",
        scry_query::DAYS_PARAM_SQL
    )
}

/// Stores the slow thresholds of `days` of `tenant` in `client`'s database as one batch, with a
/// header per day, for a test that seeds through a client.
pub async fn store_slow_thresholds_on(
    client: &clickhouse::Client,
    tenant: TenantId,
    days: &[NaiveDate],
) {
    let days: Vec<String> = days.iter().map(ToString::to_string).collect();
    let generation: u64 = client
        .query(NEXT_BATCH_GENERATION)
        .param("tenant_id", tenant.to_string())
        .param("linker", scry_query::SLOW_THRESHOLDS_CONSUMER)
        .fetch_one()
        .await
        .expect("reads the next generation");
    for sql in [
        scry_query::slow_thresholds_insert_sql(),
        day_batch_headers_sql(),
    ] {
        client
            .query(&sql)
            .param("tenant_id", tenant.to_string())
            .param("days", &days)
            .param("linker", scry_query::SLOW_THRESHOLDS_CONSUMER)
            .param("linker_version", scry_query::SLOW_THRESHOLDS_VERSION)
            .param("generation", generation)
            .execute()
            .await
            .unwrap_or_else(|err| panic!("{sql}: {err}"));
    }
}

/// The header of the batch of one session that the `tenant_id`, `linker`, `linker_version`,
/// `session` and `generation` parameters name, which makes its rows the session's newest. Its
/// `unit_version` and `unit_digest` are placeholders, as in [`batch_headers_sql`].
const SESSION_BATCH_HEADER: &str = "INSERT INTO core_link (tenant_id, linker, linker_version, \
        unit, generation, unit_version, unit_digest, kind, child_event_id, parent_event_id) \
    SELECT {tenant_id:UUID}, {linker:String}, {linker_version:UInt32}, \
        toFixedString(unhex({session:String}), 16), {generation:UInt64}, 0, \
        toFixedString(unhex(repeat('00', 16)), 16), 'batch', \
        toFixedString(unhex({session:String}), 16), NULL";

/// Stores `session`'s rows of `tenant` in `client`'s database as one batch of the link queue's
/// consumer `linker` at `version`, as [`HttpClickHouse::store_session_batch`] does, for a test
/// that seeds through a client.
pub async fn store_session_batch_on(
    client: &clickhouse::Client,
    tenant: TenantId,
    session: SessionId,
    (linker, version): (&str, u32),
    sql: &str,
) {
    let generation: u64 = client
        .query(NEXT_BATCH_GENERATION)
        .param("tenant_id", tenant.to_string())
        .param("linker", linker)
        .fetch_one()
        .await
        .expect("reads the next generation");
    for sql in [sql, SESSION_BATCH_HEADER] {
        client
            .query(sql)
            .param("tenant_id", tenant.to_string())
            .param("linker", linker)
            .param("linker_version", version)
            .param("session", session.to_string())
            .with_setting("param_sessions", scry_query::sessions_param(&[session]))
            .param("generation", generation)
            .execute()
            .await
            .unwrap_or_else(|err| panic!("{sql}: {err}"));
    }
}

/// Stores the call lines of `sessions` of `tenant` in `client`'s database as one batch, for a
/// test that seeds through a client.
///
/// [`HttpClickHouse::store_call_lines`] stores a whole tenant's; this stores only the test's own
/// sessions, since a tenant other tests share holds sessions they read.
pub async fn store_call_lines_on(
    client: &clickhouse::Client,
    tenant: TenantId,
    sessions: &[SessionId],
) {
    let sessions: Vec<String> = sessions.iter().map(ToString::to_string).collect();
    let generation: u64 = client
        .query(NEXT_BATCH_GENERATION)
        .param("tenant_id", tenant.to_string())
        .param("linker", scry_query::CALL_LINES_CONSUMER)
        .fetch_one()
        .await
        .expect("reads the next generation");
    for sql in [
        scry_query::call_lines_insert_sql(crate::clickhouse::SESSIONS),
        batch_headers_sql(scry_schema::CALL_LINE_TABLE),
    ] {
        client
            .query(&sql)
            .param("tenant_id", tenant.to_string())
            .param("sessions", &sessions)
            .param("linker", scry_query::CALL_LINES_CONSUMER)
            .param("linker_version", scry_query::CALL_LINES_VERSION)
            .param("generation", generation)
            .execute()
            .await
            .unwrap_or_else(|err| panic!("{sql}: {err}"));
    }
}

/// Who an [`HttpClickHouse`] logs in as.
#[derive(Clone, Copy)]
enum Login {
    /// The test user, which may do anything, reading the tenant it sends as `SQL_scry_tenant`,
    /// when it sends one.
    Test(Option<TenantId>),
    /// The feature reader, which [`ClickHouse::fetch`] logs in as: read-only, under the readers'
    /// settings profile and each table's row policy, so it reads only the readers' tenant.
    FeatureReader,
}

impl HttpClickHouse {
    /// This worktree's test database of core's migrations, migrated by the store's runner, with
    /// [`site_tenant`] as its readers' tenant.
    pub fn connect() -> Self {
        Self::migrated_for(&[core_migrations()])
    }

    /// This worktree's test database of `sets` ([`test_database_for`]), migrated by the store's
    /// runner, with [`site_tenant`] as its readers' tenant.
    pub fn migrated_for(sets: &[MigrationSet]) -> Self {
        Self::migrated(test_database_for(sets), sets, site_tenant())
    }

    /// `database`, migrated by the store's runner with `sets` and `tenant` as its readers'
    /// tenant, as the test user.
    pub fn migrated(database: DatabaseName, sets: &[MigrationSet], tenant: TenantId) -> Self {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime")
            .block_on(TestStores::migrated_reading(database.clone(), sets, tenant));
        Self {
            config: clickhouse_config(),
            database,
            login: Login::Test(None),
        }
    }

    /// The same database as the test user reading `tenant`: each query sends it as
    /// `SQL_scry_tenant`, the setting the feature reader's profile pins, so a records view or a
    /// metric's records read `tenant`'s rows.
    #[must_use]
    pub fn reading(&self, tenant: TenantId) -> Self {
        Self {
            config: self.config.clone(),
            database: self.database.clone(),
            login: Login::Test(Some(tenant)),
        }
    }

    /// The database this client and its feature reader query, whose Postgres a test seeds
    /// through its own connection.
    pub fn database(&self) -> &DatabaseName {
        &self.database
    }

    /// The same database as its feature reader, which reads only the readers' tenant's rows, as a
    /// feature's queries do.
    #[must_use]
    pub fn as_feature_reader(&self) -> Self {
        Self {
            config: self.config.clone(),
            database: self.database.clone(),
            login: Login::FeatureReader,
        }
    }

    /// Runs `sql` with `params` bound, and returns the body; panics on any error.
    pub fn run(&self, sql: &str, params: &[(&str, String)]) -> String {
        self.run_over(sql, params, None)
    }

    /// Stores the call lines of every session of `tenant` as the link loop's `core.call_lines`
    /// consumer does, each session's as a batch newer than any before, so a test reads the rows it
    /// seeded through the records views and the priced lines.
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "ClickHouse placeholders, not format arguments"
    )]
    pub fn store_call_lines(&self, tenant: TenantId) {
        let sessions = "(SELECT session_id FROM core_llm_call WHERE tenant_id = {tenant_id:UUID} \
            UNION DISTINCT SELECT session_id FROM core_llm_call_otel WHERE tenant_id = {tenant_id:UUID})";
        self.store_batch(
            tenant,
            (
                scry_query::CALL_LINES_CONSUMER,
                scry_query::CALL_LINES_VERSION,
            ),
            &scry_query::call_lines_insert_sql(sessions),
            scry_schema::CALL_LINE_TABLE,
        );
    }

    /// Stores the timeline steps of every session of `tenant` as the link loop's
    /// `core.session_steps` consumer does, all as one batch newer than any before, so a test reads
    /// the tool calls it seeded through the stored steps.
    pub fn store_session_steps(&self, tenant: TenantId) {
        let sessions = scry_query::SESSION_STEPS_READS
            .map(|table| {
                format!(
                    "SELECT session_id FROM {} WHERE tenant_id = {{tenant_id:UUID}}",
                    table.as_str()
                )
            })
            .join(" UNION DISTINCT ");
        self.store_batch(
            tenant,
            (
                scry_query::SESSION_STEPS_CONSUMER,
                scry_query::SESSION_STEPS_VERSION,
            ),
            &scry_query::session_steps_insert_sql(&format!("({sessions})")),
            scry_schema::SESSION_STEP_TABLE,
        );
    }

    /// Stores the slow thresholds of every day `tenant`'s stored call lines and tool-call steps
    /// count toward as the link loop's `core.slow_thresholds` consumer does, all as one batch newer
    /// than any before with a header per day, so a test reads the thresholds of the calls it
    /// stored. Call it after storing the call lines and steps.
    pub fn store_slow_thresholds(&self, tenant: TenantId) {
        let days_sql = format!(
            "SELECT arrayMap(n -> first + n, range(1, toUInt64(last - first) + 1 + {window})) \
             FROM (SELECT min(day) AS first, max(day) AS last FROM ( \
                SELECT toDate(ts, 'UTC') AS day FROM {lines} WHERE tenant_id = {{tenant_id:UUID}} \
                UNION ALL SELECT toDate(ts, 'UTC') FROM {steps} \
                WHERE tenant_id = {{tenant_id:UUID}} AND kind = 'tool_call')) \
             WHERE first IS NOT NULL FORMAT TSV",
            window = scry_query::SLOW_THRESHOLD_WINDOW_DAYS,
            lines = scry_schema::CALL_LINE_TABLE,
            steps = scry_schema::SESSION_STEP_TABLE,
        );
        let tenant_param = ("tenant_id", tenant.to_string());
        let days = self
            .run(&days_sql, std::slice::from_ref(&tenant_param))
            .trim()
            .to_owned();
        if days.is_empty() {
            return;
        }
        let consumer = ("linker", scry_query::SLOW_THRESHOLDS_CONSUMER.to_owned());
        let generation = self
            .run(
                NEXT_BATCH_GENERATION,
                &[tenant_param.clone(), consumer.clone()],
            )
            .trim()
            .to_owned();
        let batch = [
            tenant_param,
            consumer,
            (
                "linker_version",
                scry_query::SLOW_THRESHOLDS_VERSION.to_string(),
            ),
            ("generation", generation),
            ("days", days),
        ];
        for sql in [
            &scry_query::slow_thresholds_insert_sql(),
            &day_batch_headers_sql(),
        ] {
            self.run(sql, &batch);
        }
    }

    /// Stores rows of `tenant` as one batch of the link queue's consumer `linker` at `version`,
    /// under a generation above every one before: `insert_sql`, the consumer's `INSERT … SELECT`
    /// into `table` binding the `tenant_id`, `linker_version` and `generation` parameters, then a
    /// header per session it stored rows of.
    fn store_batch(
        &self,
        tenant: TenantId,
        (linker, version): (&str, u32),
        insert_sql: &str,
        table: &str,
    ) {
        let consumer = ("linker", linker.to_owned());
        let tenant = ("tenant_id", tenant.to_string());
        let generation = self
            .run(NEXT_BATCH_GENERATION, &[tenant.clone(), consumer.clone()])
            .trim()
            .to_owned();
        let batch = [
            tenant,
            consumer,
            ("linker_version", version.to_string()),
            ("generation", generation),
        ];
        for sql in [insert_sql, &batch_headers_sql(table)] {
            self.run(sql, &batch);
        }
    }

    /// Stores `session`'s rows of `tenant` as one batch of the link queue's consumer `linker` at
    /// `version`, as the link loop does: `sql`, the consumer's `INSERT … SELECT` over scry-query's
    /// `SESSIONS_PARAM_SQL`, binding the `tenant_id`, `linker_version` and `generation`
    /// parameters alongside `params`, whose fixture names are distinct from those protocol keys,
    /// then the batch's header, under a generation above every one before.
    pub fn store_session_batch(
        &self,
        tenant: TenantId,
        session: SessionId,
        (linker, version): (&str, u32),
        sql: &str,
        params: &[(&str, String)],
    ) {
        let consumer = ("linker", linker.to_owned());
        let tenant = ("tenant_id", tenant.to_string());
        let generation = self
            .run(NEXT_BATCH_GENERATION, &[tenant.clone(), consumer.clone()])
            .trim()
            .to_owned();
        let batch: Vec<_> = [
            tenant,
            consumer,
            ("linker_version", version.to_string()),
            ("session", session.to_string()),
            ("sessions", scry_query::sessions_param(&[session])),
            ("generation", generation),
        ]
        .into_iter()
        .chain(params.iter().cloned())
        .collect();
        for sql in [sql, SESSION_BATCH_HEADER] {
            self.run(sql, &batch);
        }
    }

    /// Runs `sql` with `params` bound over `range`, sent as the range settings, and returns the
    /// body; panics on any error.
    fn run_over(&self, sql: &str, params: &[(&str, String)], range: Option<TimeRange>) -> String {
        match self.send(sql, params, range) {
            Reply::Answer(body) => body,
            Reply::Refusal(text) => panic!("{sql}\n{text}"),
        }
    }

    /// Runs a compiled query ClickHouse must refuse, and returns the error's text; panics when
    /// it answers.
    pub fn refusal<R>(&self, query: &CompiledQuery<R>) -> String {
        match self.send(query.sql(), &text_params(query), query.range()) {
            Reply::Answer(body) => panic!("answered: {body}"),
            Reply::Refusal(text) => text,
        }
    }

    /// Sends `sql` with `params` bound, and `range`, when given, as the range settings.
    fn send(&self, sql: &str, params: &[(&str, String)], range: Option<TimeRange>) -> Reply {
        let settings = range.into_iter().flat_map(|range| {
            [
                ("SQL_scry_from", range.start_ns().to_string()),
                ("SQL_scry_to", range.end_ns().to_string()),
            ]
        });
        // The feature reader's profile sets its join and threads and pins its tenant; the test
        // user sets the same, so a query costs here what it costs a feature.
        let (user, password, login_settings) = match self.login {
            Login::Test(tenant) => (
                self.config.user.clone(),
                &self.config.password,
                [
                    ("join_algorithm", READERS_JOIN_ALGORITHM.to_owned()),
                    ("max_threads", READERS_THREADS_MAX.to_string()),
                ]
                .into_iter()
                .chain(tenant.map(|tenant| ("SQL_scry_tenant", tenant.to_string())))
                .collect(),
            ),
            Login::FeatureReader => (
                self.database.feature_user(),
                &self.config.feature_password,
                Vec::new(),
            ),
        };
        let query: Vec<_> = login_settings
            .into_iter()
            .chain(settings)
            .map(|(name, value)| format!("&{name}={}", encode(&value)))
            .chain(
                params
                    .iter()
                    .map(|(name, value)| format!("&param_{name}={}", encode(value))),
            )
            .collect();
        let path = format!("/?database={}{}", self.database, query.concat());
        let address = self
            .config
            .url
            .strip_prefix("http://")
            .expect("an HTTP endpoint");
        let mut stream =
            TcpStream::connect(address).expect("ClickHouse listens: run `just services-up`");
        write!(
            stream,
            "POST {path} HTTP/1.0\r\nX-ClickHouse-User: {}\r\nX-ClickHouse-Key: {}\r\n\
             Content-Length: {}\r\n\r\n{sql}",
            user,
            password.expose(),
            sql.len()
        )
        .expect("the request is sent");
        // A row's ids are raw bytes, which needn't be UTF-8, so a reply is read lossily.
        let mut bytes = Vec::new();
        stream
            .read_to_end(&mut bytes)
            .expect("the response is read");
        let response = String::from_utf8_lossy(&bytes);
        let (head, body) = response.split_once("\r\n\r\n").expect("an HTTP response");
        if head.starts_with("HTTP/1.0 200") {
            Reply::Answer(body.to_owned())
        } else {
            Reply::Refusal(body.to_owned())
        }
    }

    /// Runs a compiled query and returns its rows as tab-separated text.
    pub fn fetch<R>(&self, query: &CompiledQuery<R>) -> Vec<String> {
        self.run_over(
            &format!("{} FORMAT TSV", query.sql()),
            &text_params(query),
            query.range(),
        )
        .lines()
        .map(str::to_owned)
        .collect()
    }

    /// Runs a compiled query and decodes each row into `R`, as the store's feature reads do:
    /// `JSONEachRow`, unquoted 64-bit integers and ISO 8601 instants. As the test user the query
    /// runs under a 100 MB memory cap, so one that grows without bound fails instead of starving
    /// the shared server; the feature reader's profile sets the output settings and may not
    /// change any.
    pub fn fetch_rows<R: DeserializeOwned>(&self, query: &CompiledQuery<R>) -> Vec<R> {
        let settings = match self.login {
            Login::Test(_) => {
                format!(" SETTINGS {READ_OUTPUT_SETTINGS}, max_memory_usage = 100000000")
            }
            Login::FeatureReader => String::new(),
        };
        let sql = format!("{}{settings} FORMAT JSONEachRow", query.sql());
        self.run_over(&sql, &text_params(query), query.range())
            .lines()
            .map(|line| serde_json::from_str(line).expect("a row of R"))
            .collect()
    }

    /// The (name, type) of each column a compiled query outputs, from `DESCRIBE`.
    pub fn describe<R>(&self, query: &CompiledQuery<R>) -> Vec<(String, String)> {
        self.run_over(
            &format!("DESCRIBE ({}) FORMAT TSVRaw", query.sql()),
            &text_params(query),
            query.range(),
        )
        .lines()
        .map(|line| {
            let mut fields = line.split('\t');
            let mut field = || fields.next().expect("a name and a type").to_owned();
            (field(), field())
        })
        .collect()
    }

    /// The plan of a compiled query, from `EXPLAIN actions = 1, indexes = 1`, which shows each
    /// table read's key conditions and `PREWHERE` filter.
    pub fn explain<R>(&self, query: &CompiledQuery<R>) -> String {
        self.run_over(
            &format!(
                "EXPLAIN actions = 1, indexes = 1 {} FORMAT TSVRaw",
                query.sql()
            ),
            &text_params(query),
            query.range(),
        )
    }

    /// Runs `sql` with `params` bound, and returns each row of its answer decoded from
    /// `JSONEachRow`; panics on any error.
    pub fn json_rows(&self, sql: &str, params: &[(&str, String)]) -> Vec<serde_json::Value> {
        self.run(&format!("{sql} FORMAT JSONEachRow"), params)
            .lines()
            .map(|line| serde_json::from_str(line).expect("a row"))
            .collect()
    }

    /// The users granted `access`, such as `SELECT`, on `table` of this database, in name order.
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "ClickHouse placeholders, not format arguments"
    )]
    pub fn granted(&self, table: &str, access: &str) -> Vec<String> {
        self.json_rows(
            "SELECT user_name FROM system.grants WHERE database = currentDatabase() \
             AND table = {table:String} AND access_type = {access:String} ORDER BY user_name",
            &[("table", table.to_owned()), ("access", access.to_owned())],
        )
        .into_iter()
        .map(|row| row["user_name"].as_str().expect("a name").to_owned())
        .collect()
    }

    /// A tenant no other test uses.
    pub fn new_tenant(&self) -> TenantId {
        self.run("SELECT generateUUIDv4()", &[])
            .trim()
            .parse()
            .expect("a UUID")
    }
}

/// Asserts that each of `def`'s [`snapshot_queries`] outputs the row shape its definition types.
///
/// `samples` is a `UInt64`, each kept dimension a `Nullable(String)`, and each value a `Float64`
/// when its empty bucket is [`EmptyBucket::Zero`], else a `Nullable(Float64)`, whether or not it
/// adds up.
///
/// # Panics
///
/// When a type differs, naming the query.
pub fn assert_column_types(ch: &HttpClickHouse, def: &MetricDef) {
    let ch = ch.reading(ch.new_tenant());
    for (name, query) in snapshot_queries(def) {
        let compiled = def.compile(&query).expect("compiles").query;
        let start = match &query.shape {
            QueryShape::Series { time_zone, .. } => format!("DateTime('{}')", time_zone.as_str()),
            QueryShape::Totals | QueryShape::Table(_) => "DateTime64(9, 'UTC')".to_owned(),
        };
        let kept = def.kept_dimensions(&query).map(|_| "Nullable(String)");
        let values = def.values.iter().map(|v| match v.empty_bucket {
            EmptyBucket::Zero => "Float64",
            EmptyBucket::Gap => "Nullable(Float64)",
        });
        let tuple = |types: Vec<&str>| format!("Tuple({})", types.join(", "));
        let expected = [
            ("start".to_owned(), start),
            ("dimensions".to_owned(), tuple(kept.collect())),
            ("samples".to_owned(), "UInt64".to_owned()),
            ("values".to_owned(), tuple(values.collect())),
        ];
        assert_eq!(ch.describe(&compiled), expected, "{}: {name}", def.id);
    }
}

/// Asserts that each additive value of `def` adds up over `tenant`'s rows in `range`, read as the
/// test user reading `tenant`.
///
/// The groups of every dimension sum to the groups of only the required ones, and so do a
/// group's hourly points. A fixture with no rows fails.
///
/// # Panics
///
/// When a sum differs, naming the value.
pub fn assert_additive(ch: &HttpClickHouse, def: &MetricDef, tenant: TenantId, range: TimeRange) {
    let ch = ch.reading(tenant);
    let rows = |query: MetricQuery| ch.fetch_rows(&def.compile(&query).expect("compiles").query);
    let required = required_dimensions(def);
    let narrow = |bucket| MetricQuery {
        group_by: Some(required.clone()),
        ..metric_query(range, bucket, &[])
    };
    let totals = rows(narrow(None));
    assert!(!totals.is_empty(), "{}: the fixture has rows", def.id);
    // The required dimensions' positions among every dimension, the full query's order.
    let positions: Vec<usize> = def
        .dimensions
        .iter()
        .enumerate()
        .filter(|(_, d)| d.is_required)
        .map(|(i, _)| i)
        .collect();
    // Each row's group among the required dimensions: a narrowed row's dimensions are those,
    // and a full row's are at `positions`.
    let narrowed = |row: &MetricRow| row.dimensions.to_vec();
    let projected = |row: &MetricRow| -> Vec<Option<String>> {
        positions
            .iter()
            .map(|&p| row.dimensions[p].clone())
            .collect()
    };
    let sums =
        |rows: Vec<MetricRow>, group: &dyn Fn(&MetricRow) -> Vec<Option<String>>, i: usize| {
            let mut sums: BTreeMap<Vec<Option<String>>, f64> = BTreeMap::new();
            for row in rows {
                *sums.entry(group(&row)).or_default() += row.values[i].expect("an additive value");
            }
            sums
        };
    for (i, value) in def.values.iter().enumerate().filter(|(_, v)| v.is_additive) {
        let expected = sums(totals.clone(), &narrowed, i);
        let close = |got: &BTreeMap<Vec<Option<String>>, f64>| {
            got.len() == expected.len()
                && got
                    .iter()
                    .zip(&expected)
                    .all(|((group, sum), (want_group, want))| {
                        group == want_group && (sum - want).abs() <= 1e-9 * want.abs().max(1.0)
                    })
        };
        let every_dimension = sums(rows(metric_query(range, None, &[])), &projected, i);
        assert!(
            close(&every_dimension),
            "{} {}: groups {every_dimension:?} against {expected:?}",
            def.id,
            value.name
        );
        let hourly = sums(rows(narrow(Some("1h"))), &narrowed, i);
        assert!(
            close(&hourly),
            "{} {}: hourly {hourly:?} against {expected:?}",
            def.id,
            value.name
        );
    }
}

/// What limits one read of a table beyond the tenant, in the plan's conditions.
#[derive(Clone, Copy, Debug)]
pub enum Bound {
    /// `ts` bounded by the range's start and end, in the primary key or, for a table keyed by
    /// another column, in the parts' `MinMax`.
    Range,
    /// The sort-key column named, such as `event_id`, limited by a range or a set the records
    /// name, alone or as a set's tuple's first column.
    Key(&'static str),
    /// The skip index named, such as `event_id_idx`, applied to the read: a bloom filter while the
    /// read looks its column up in a set, any other index by dropping granules.
    SkipIndex(&'static str),
    /// `ts` bounded as [`Bound::Range`] is, by the range widened by `before` below and `after`
    /// above, for a read of the neighbours of the range: a quota sample that can bracket a call.
    Within {
        /// How far before the range's start the read starts.
        before: TimeDelta,
        /// How far past the range's end the read ends.
        after: TimeDelta,
    },
    /// `ts` bounded below by the range's start less `before`, with no end, in the primary key or
    /// the parts' `MinMax`, for a read of what precedes the range and everything after it: a
    /// session's model calls from the earliest that can open a gap of a tool call in the range.
    Since {
        /// How far before the range's start the read starts.
        before: TimeDelta,
    },
}

impl Bound {
    /// The column or index the bound reads, as a failure names it.
    const fn name(self) -> &'static str {
        match self {
            Self::Range | Self::Within { .. } | Self::Since { .. } => "ts",
            Self::Key(column) => column,
            Self::SkipIndex(index) => index,
        }
    }

    /// Whether it limits a read over `range` whose plan `lines` show `key` as the primary-key
    /// condition.
    fn is_limiting(self, lines: &[&str], key: &str, range: TimeRange) -> bool {
        match self {
            Self::Range => {
                is_in_key_or_minmax(lines, key, |condition| bounds_ts_by(condition, range))
            }
            Self::Within { before, after } => {
                let widened = TimeRange::new(range.start() - before, range.end() + after)
                    .expect("a widened range is a valid range");
                is_in_key_or_minmax(lines, key, |condition| bounds_ts_by(condition, widened))
            }
            Self::Since { before } => is_in_key_or_minmax(lines, key, |condition| {
                bounds_ts_from(condition, range.start() - before)
            }),
            Self::Key(column) => {
                key.contains(&format!("({column} in ")) || key.contains(&format!("(({column}, "))
            }
            Self::SkipIndex(index) => is_applying_skip_index(lines, index),
        }
    }
}

/// Whether a read whose plan `lines` show `key` as the primary-key condition meets `bounds`, in
/// the key or, for a table keyed by another column, in the parts' `MinMax`.
fn is_in_key_or_minmax(lines: &[&str], key: &str, bounds: impl Fn(&str) -> bool) -> bool {
    bounds(key) || index_condition(lines, "MinMax").is_some_and(bounds)
}

/// What a metric's plan must show for [`assert_filters_reach_the_reads`].
#[derive(Debug)]
pub struct Pushdown {
    /// The tables the records read, each with a bound that limits one of its reads; the first
    /// is the samples' table.
    pub reads: &'static [(&'static str, Bound)],
    /// The tables read with only the tenant bound, each an exception its caller gives a reason
    /// for.
    pub tenant_only: &'static [&'static str],
    /// A filter that reaches the samples' read, when given.
    pub filter: Option<Filter>,
}

/// A filter of one dimension to one value, whose `IN` compile writes shows over `column` of the
/// samples' table.
#[derive(Clone, Copy, Debug)]
pub struct Filter {
    /// The dimension filtered.
    pub dimension: &'static str,
    /// The value it keeps.
    pub value: &'static str,
    /// The samples' table's column the dimension reads.
    pub column: &'static str,
}

/// A metric, the fixture its plan reads and what the plan must show, for
/// [`assert_filters_reach_the_reads`].
#[derive(Debug)]
pub struct MetricPushdown<'a> {
    /// The metric.
    pub def: &'a MetricDef,
    /// Writes the fixture, which holds rows in every table of `pushdown`'s reads.
    pub write: WriteFixture,
    /// What the metric's plan must show.
    pub pushdown: &'a Pushdown,
    /// How many times the plan may read each table of `pushdown`'s reads.
    pub read_count: ReadCount,
}

/// How many times a plan may read each table its [`Pushdown`] declares.
#[derive(Clone, Copy, Debug)]
pub enum ReadCount {
    /// Any number of times, so a join's sides may swap and a set's own read may show.
    Any,
    /// Once per entry of the pushdown's `reads`, each entry by a read of its own that meets its
    /// bound, so a table the records join twice shows as a read too many. A set that feeds a read's
    /// index, and a `WITH` scalar, run while ClickHouse plans the query, so neither shows as a read
    /// and neither is counted.
    PerEntry,
}

/// Asserts that each metric of `metrics` limits every table its series reads, as the feature
/// reader plans it.
///
/// Each case is a metric, the fixture function it is planned over and what its plan must show.
/// Each read shows the readers' tenant and its own range or bound. The reader's row policy takes
/// its own path through ClickHouse's optimizer, so the plan is the one a feature's query runs. It
/// is planned in a database of the test's own, migrated with `sets`, that holds only its fixture
/// of the readers' tenant, which must hold rows in every table its `reads` names: ClickHouse plans
/// a read of a table with no parts as `ReadNothing`. Each database is dropped when the check
/// returns or panics.
///
/// A plan's `MergeTree` reads are of the tables `reads` names, each read showing `tenant_id` in its
/// primary-key condition and one [`Bound`] its table declares (a table may declare one per read). A
/// read of a table `tenant_only` names needs only the tenant: an exception its caller records with
/// its reason, and each such table is read. Reads match by table, in any order, and each table is
/// read as many times as the case's [`ReadCount`] allows: under [`ReadCount::PerEntry`] each entry
/// of `reads` takes a read of its own that meets its bound. The first table's rows become
/// the samples, and `filter`, when given, shows in one of its reads as the `IN` compile writes: an
/// expression over its column in a set, in its key condition or its `PREWHERE`. The plan names a
/// set by an id and never prints its values, so the filter integration tests pin those.
///
/// # Panics
///
/// When a fixture leaves a table of its metric's `reads` empty, a plan reads other tables than its
/// `reads` or reads one more or fewer times than its [`ReadCount`] allows, leaves an entry of
/// `reads` without a read of its own under [`ReadCount::PerEntry`], a table of its
/// `tenant_only` isn't read, or a read lacks a condition, naming its metric, its table and its
/// condition text.
pub fn assert_filters_reach_the_reads(sets: &[MigrationSet], metrics: &[MetricPushdown<'_>]) {
    // A plan writes nothing, so every case of one fixture plans over exactly its rows in one
    // database, migrated once.
    for (write, metrics) in grouped_by_fixture(metrics, |metric| metric.write) {
        let database = FixtureDatabase::new(sets, write);
        for &&MetricPushdown {
            def,
            pushdown,
            read_count,
            ..
        } in &metrics
        {
            let subject = def.id.to_string();
            database.assert_has_rows_in(&subject, pushdown.reads);
            let filters: Vec<_> = pushdown
                .filter
                .map(|filter| (filter.dimension, filter.value))
                .into_iter()
                .collect();
            let query = metric_query(pushdown_range(), Some("1h"), &filters);
            let plan = database
                .ch
                .as_feature_reader()
                .explain(&def.compile(&query).expect("compiles").query);
            assert_reads_are_bounded(&subject, &plan, database.tenant, pushdown, read_count);
        }
    }
}

/// A view, the fixture its plan reads and what the plan must show, for
/// [`assert_view_reads_are_bounded`].
#[derive(Debug)]
pub struct ViewPushdown {
    /// The view.
    pub view: &'static str,
    /// Writes the fixture, which holds rows in every table of `reads`.
    pub write: WriteFixture,
    /// The tables the view reads, each with a bound that limits one of its reads.
    pub reads: &'static [(&'static str, Bound)],
    /// The tables read with only the tenant bound, each an exception its caller gives a reason
    /// for.
    pub tenant_only: &'static [&'static str],
}

/// Asserts that every read of each view of `views` shows the readers' tenant and one bound its
/// table declares in the view's `reads`, as [`assert_filters_reach_the_reads`] checks a metric's.
///
/// The feature reader plans `SELECT * FROM view` over a day in a database of the test's own,
/// migrated with `sets`, that holds only the view's fixture of the readers' tenant. Each database
/// is dropped when the check returns or panics.
///
/// # Panics
///
/// When a fixture leaves a table of its view's `reads` empty, a plan reads other tables than its
/// `reads`, or a read lacks a condition, naming the view.
pub fn assert_view_reads_are_bounded(sets: &[MigrationSet], views: &[ViewPushdown]) {
    for (write, views) in grouped_by_fixture(views, |view| view.write) {
        let database = FixtureDatabase::new(sets, write);
        for &&ViewPushdown {
            view,
            reads,
            tenant_only,
            ..
        } in &views
        {
            database.assert_has_rows_in(view, reads);
            let query: CompiledQuery<()> = CompiledQuery::over(
                pushdown_range(),
                format!("SELECT * FROM {view}"),
                Vec::new(),
            );
            let plan = database.ch.as_feature_reader().explain(&query);
            let pushdown = Pushdown {
                reads,
                tenant_only,
                filter: None,
            };
            assert_reads_are_bounded(view, &plan, database.tenant, &pushdown, ReadCount::Any);
        }
    }
}

/// The day the pushdown checks plan their reads over.
fn pushdown_range() -> TimeRange {
    let day = |d| {
        Utc.with_ymd_and_hms(2026, 1, d, 0, 0, 0)
            .single()
            .expect("a valid time")
    };
    TimeRange::new(day(1), day(2)).expect("a valid range")
}

/// Writes a fixture of a tenant to a test database.
pub type WriteFixture = fn(&HttpClickHouse, TenantId);

/// `cases` grouped by the fixture function `write` gives each, in the order they first appear.
fn grouped_by_fixture<T>(
    cases: &[T],
    write: impl Fn(&T) -> WriteFixture,
) -> Vec<(WriteFixture, Vec<&T>)> {
    let mut groups: Vec<(WriteFixture, Vec<&T>)> = Vec::new();
    for case in cases {
        let fixture = write(case);
        // Rust may give one function two addresses, which costs a second database, or two
        // identical functions one, which write the same rows; either way each case reads its own
        // fixture.
        match groups
            .iter_mut()
            .find(|(written, _)| *written as usize == fixture as usize)
        {
            Some((_, group)) => group.push(case),
            None => groups.push((fixture, vec![case])),
        }
    }
    groups
}

/// A database of the test's own whose readers read a new tenant, holding a fixture of that
/// tenant; the database is dropped with this value.
struct FixtureDatabase {
    /// The database, held so it is dropped with this value.
    _database: DedicatedDatabase,
    /// A client of the database.
    ch: HttpClickHouse,
    /// The readers' tenant.
    tenant: TenantId,
}

impl FixtureDatabase {
    /// Creates a database migrated with `sets` and writes `write`'s fixture of its readers'
    /// tenant.
    fn new(sets: &[MigrationSet], write: WriteFixture) -> Self {
        let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
        let database = DedicatedDatabase::new("fixture");
        let ch = HttpClickHouse::migrated((*database).clone(), sets, tenant);
        write(&ch, tenant);
        Self {
            _database: database,
            ch,
            tenant,
        }
    }

    /// Asserts that the fixture holds rows of the readers' tenant in every table `reads` names;
    /// `subject` names what is checked.
    fn assert_has_rows_in(&self, subject: &str, reads: &[(&str, Bound)]) {
        assert_has_rows_in(
            &self.ch,
            self.tenant,
            subject,
            reads.iter().map(|&(table, _)| table),
        );
    }
}

/// Asserts that `ch` holds rows of `tenant` in every one of `tables`; `subject` names what is
/// checked.
#[track_caller]
fn assert_has_rows_in<'a>(
    ch: &HttpClickHouse,
    tenant: TenantId,
    subject: &str,
    tables: impl IntoIterator<Item = &'a str>,
) {
    for table in tables {
        let count = ch.run(
            &format!("SELECT count() FROM {table} WHERE tenant_id = {{tenant:UUID}}"),
            &[("tenant", tenant.to_string())],
        );
        assert_ne!(
            count.trim(),
            "0",
            "{subject}: the fixture writes no rows of the tenant to {table}"
        );
    }
}

/// Asserts that `plan` reads the tables `pushdown` names, as many times as `count` says, each read
/// showing `tenant` and one of its table's bounds over [`pushdown_range`] (under
/// [`ReadCount::PerEntry`], each entry's bound in a read of its own), and the filter in one read
/// of the samples' table.
fn assert_reads_are_bounded(
    subject: &str,
    plan: &str,
    tenant: TenantId,
    pushdown: &Pushdown,
    count: ReadCount,
) {
    let Pushdown {
        reads,
        tenant_only,
        filter,
    } = *pushdown;
    let range = pushdown_range();
    let plan_reads = table_reads(plan);
    let tables: BTreeSet<&str> = plan_reads.iter().map(|(table, _)| *table).collect();
    let declared: BTreeSet<&str> = reads.iter().map(|(table, _)| *table).collect();
    assert_eq!(tables, declared, "{subject}: the reads\n{plan}");
    let unread: Vec<&&str> = tenant_only
        .iter()
        .filter(|table| !tables.contains(**table))
        .collect();
    assert!(
        unread.is_empty(),
        "{subject}: excepted but not read: {unread:?}"
    );

    // Every read keeps its table's conditions; one read of the samples' table keeps the filter.
    let samples = reads.first().map(|(table, _)| *table);
    let mut failures = Vec::new();
    let is_per_entry = match count {
        ReadCount::Any => false,
        ReadCount::PerEntry => true,
    };
    if is_per_entry {
        failures.extend(per_entry_failures(&plan_reads, pushdown, range));
    }
    let mut sample_conditions = Vec::new();
    for (table, lines) in &plan_reads {
        let key = primary_key_condition(lines);
        if !key.contains(&format!("tenant_id in ['{tenant}'")) {
            failures.push(format!("{table}: no tenant in {key}"));
        }
        // Under `Any`, a read is bounded by any bound declared for its table, since a table may
        // be read once by the range and once by a set.
        let bounds = declared_bounds(reads, table);
        let is_bounded = tenant_only.contains(table)
            || bounds
                .iter()
                .any(|bound| bound.is_limiting(lines, key, range));
        if !is_per_entry && !is_bounded {
            let names: Vec<&str> = bounds.iter().map(|bound| bound.name()).collect();
            failures.push(format!(
                "{table}: no bound on {} in {key}",
                names.join(" or ")
            ));
        }
        if samples == Some(*table) {
            let prewhere = lines
                .iter()
                .find(|line| line.starts_with("Prewhere filter column:"))
                .copied()
                .unwrap_or_default();
            sample_conditions.extend([key, prewhere]);
        }
    }
    if let (
        Some(samples),
        Some(Filter {
            dimension,
            value,
            column,
        }),
    ) = (samples, filter)
        && !sample_conditions
            .iter()
            .any(|text| filters_column_by_set(text, column))
    {
        failures.push(format!(
            "{samples}: no filter of {dimension} IN ('{value}') over {column} in \
             {sample_conditions:?}"
        ));
    }
    assert!(failures.is_empty(), "{subject}: {failures:#?}\n{plan}");
}

/// The bounds `reads` declares for `table`, one per entry.
fn declared_bounds(reads: &[(&str, Bound)], table: &str) -> Vec<Bound> {
    reads
        .iter()
        .filter(|(declared, _)| *declared == table)
        .map(|&(_, bound)| bound)
        .collect()
}

/// The failures of `plan_reads` under [`ReadCount::PerEntry`]: a table of `pushdown`'s reads read
/// more or fewer times than it has entries, or an entry left without a read of its own that meets
/// its bound over `range`.
fn per_entry_failures(
    plan_reads: &[(&str, Vec<&str>)],
    pushdown: &Pushdown,
    range: TimeRange,
) -> Vec<String> {
    let declared: BTreeSet<&str> = pushdown.reads.iter().map(|(table, _)| *table).collect();
    let mut failures = Vec::new();
    for table in declared {
        let table_reads: Vec<&[&str]> = plan_reads
            .iter()
            .filter(|(read, _)| *read == table)
            .map(|(_, lines)| lines.as_slice())
            .collect();
        let bounds = declared_bounds(pushdown.reads, table);
        if table_reads.len() != bounds.len() {
            failures.push(format!(
                "{table}: {} reads, {} declared",
                table_reads.len(),
                bounds.len()
            ));
            continue;
        }
        let is_tenant_only = pushdown.tenant_only.contains(&table);
        let met: Vec<Vec<bool>> = bounds
            .iter()
            .map(|bound| {
                table_reads
                    .iter()
                    .map(|lines| {
                        is_tenant_only
                            || bound.is_limiting(lines, primary_key_condition(lines), range)
                    })
                    .collect()
            })
            .collect();
        if !is_met_one_to_one(&met) {
            let names: Vec<&str> = bounds.iter().map(|bound| bound.name()).collect();
            let keys: Vec<&str> = table_reads
                .iter()
                .map(|lines| primary_key_condition(lines))
                .collect();
            failures.push(format!(
                "{table}: no read of its own for each bound on {} in {keys:?}",
                names.join(" and ")
            ));
        }
    }
    failures
}

/// Whether each entry can take a read of its own that meets it, where `met[entry][read]` says
/// whether `read` meets `entry`. A plan reads a table a few times at most, so a search that tries
/// each free read per entry in turn is enough.
fn is_met_one_to_one(met: &[Vec<bool>]) -> bool {
    fn assign(met: &[Vec<bool>], entry: usize, taken: &mut [bool]) -> bool {
        let Some(reads) = met.get(entry) else {
            return true;
        };
        for (read, &is_met) in reads.iter().enumerate() {
            if is_met && !taken[read] {
                taken[read] = true;
                if assign(met, entry + 1, taken) {
                    return true;
                }
                taken[read] = false;
            }
        }
        false
    }
    let read_count = met.first().map_or(0, Vec::len);
    assign(met, 0, &mut vec![false; read_count])
}

/// Each table read in `plan`, by the table's name, with the plan's lines from its step to the
/// next read; reads of no table, such as the grid's `numbers`, are left out.
fn table_reads(plan: &str) -> Vec<(&str, Vec<&str>)> {
    let mut reads: Vec<(&str, Vec<&str>)> = Vec::new();
    for line in plan.lines() {
        let step = line.trim_start();
        if step.starts_with("ReadFrom") {
            let table = step
                .strip_prefix("ReadFromMergeTree (")
                .and_then(|rest| rest.strip_suffix(')'))
                .map(|name| name.rsplit('.').next().unwrap_or(name));
            reads.push((table.unwrap_or_default(), Vec::new()));
        } else if let Some((_, lines)) = reads.last_mut() {
            lines.push(step);
        }
    }
    reads.retain(|(table, _)| !table.is_empty());
    reads
}

/// The primary-key condition of a read's lines in [`table_reads`], or a text that names no column
/// when the read shows none.
fn primary_key_condition<'a>(lines: &[&'a str]) -> &'a str {
    lines
        .iter()
        .skip_while(|line| !line.starts_with("PrimaryKey"))
        .find(|line| line.starts_with("Condition:"))
        .copied()
        .unwrap_or("no primary-key condition")
}

/// The condition the read's index `name` shows (`MinMax`, the parts' range of the partition
/// key's columns), or `None` when the read shows no such index.
fn index_condition<'a>(lines: &[&'a str], name: &str) -> Option<&'a str> {
    lines
        .iter()
        .skip_while(|line| **line != name)
        .find_map(|line| line.strip_prefix("Condition: "))
}

/// Whether the read applies its skip index `name`, named `<column>_idx`: a bloom filter when the
/// plan lists it and the read's prewhere looks the column up in a set, any other index when it
/// drops granules.
fn is_applying_skip_index(lines: &[&str], name: &str) -> bool {
    let name_line = format!("Name: {name}");
    // A false positive can keep a granule that holds none of the values looked up, so whether a
    // bloom filter drops one is chance.
    let is_bloom_filter = lines
        .iter()
        .skip_while(|line| **line != name_line)
        .nth(1)
        .and_then(|line| line.strip_prefix("Description: "))
        .is_some_and(|description| description.starts_with("bloom_filter"));
    // ClickHouse also lists a bloom filter for a `notIn`, which never drops a granule, so the
    // lookup is checked.
    let is_looking_up = || {
        let column = name.strip_suffix("_idx").unwrap_or(name);
        lines
            .iter()
            .filter_map(|line| line.strip_prefix("Prewhere filter column: "))
            .any(|prewhere| filters_column_by_set(prewhere, column))
    };
    (is_bloom_filter && is_looking_up()) || is_dropping_granules(lines, name)
}

/// Whether the read's skip index `name` drops granules: its `Granules: k/n` shows k below n.
fn is_dropping_granules(lines: &[&str], name: &str) -> bool {
    let name_line = format!("Name: {name}");
    lines
        .iter()
        .skip_while(|line| **line != name_line)
        .find_map(|line| line.strip_prefix("Granules: "))
        .and_then(|granules| granules.split_once('/'))
        .and_then(|(kept, all)| Some(kept.parse::<u64>().ok()? < all.parse::<u64>().ok()?))
        .unwrap_or(false)
}

/// Whether `key`, a read's primary-key condition, bounds `ts` by `range`'s start below and its
/// end above, as two conditions on `ts`.
fn bounds_ts_by(key: &str, range: TimeRange) -> bool {
    bounds_ts_from(key, range.start())
        && key.contains(&format!("ts in (-Inf, '{}')", range.end().timestamp()))
}

/// Whether `key`, a read's primary-key condition, bounds `ts` below by `start`.
fn bounds_ts_from(key: &str, start: DateTime<Utc>) -> bool {
    key.contains(&format!("ts in ['{}'", start.timestamp()))
}

/// Whether `text`, a plan's condition, holds an `in` call of two arguments, an expression over a
/// column named `column` (`__table1.model`, not `__table1.model_family`, or a cast of a function
/// of `__table1.stream`) and a set (`__set_Nullable(String)_…`, named by an id), where the call
/// isn't the argument of a `not`, which would invert it.
fn filters_column_by_set(text: &str, column: &str) -> bool {
    let is_identifier = |c: char| c.is_alphanumeric() || c == '_';
    let is_column = |arg: &str| {
        arg.match_indices(column).any(|(at, _)| {
            !arg[..at].chars().next_back().is_some_and(is_identifier)
                && !arg[at + column.len()..]
                    .chars()
                    .next()
                    .is_some_and(is_identifier)
        })
    };
    text.match_indices("in(").any(|(at, call)| {
        let is_call = !text[..at]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_');
        let is_negated = text[..at].ends_with("not(");
        let args = call_arguments(&text[at + call.len()..]);
        is_call
            && !is_negated
            && matches!(args.as_slice(), [a, b] if is_column(a) && b.starts_with("__set_"))
    })
}

/// The top-level, comma-separated arguments of a call whose argument list starts `text`, up to
/// its closing parenthesis, each trimmed; quoted strings are read whole. Empty when the list
/// doesn't close.
fn call_arguments(text: &str) -> Vec<&str> {
    let (mut depth, mut is_quoted, mut is_escaped, mut start) = (0_u32, false, false, 0);
    let mut args = Vec::new();
    for (i, c) in text.char_indices() {
        match c {
            _ if is_escaped => is_escaped = false,
            '\\' if is_quoted => is_escaped = true,
            '\'' => is_quoted = !is_quoted,
            _ if is_quoted => {}
            '(' | '[' => depth += 1,
            ')' if depth == 0 => {
                args.push(text[start..i].trim());
                return args;
            }
            ')' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                args.push(text[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    Vec::new()
}

/// A metric and the fixture its query reads, for [`assert_metrics_read_only_their_tenant`].
#[derive(Debug)]
pub struct MetricFixture<'a> {
    /// The metric.
    pub def: &'a MetricDef,
    /// Writes the fixture, which holds samples of the metric.
    pub write: WriteFixture,
}

/// Asserts that a query of each metric of `metrics` over `range` reads only its tenant's rows, as
/// that tenant's feature reader and as the test user reading the tenant.
///
/// Each case is a metric and the fixture function its query reads. In a database of the test's
/// own, migrated with `sets`, whose readers read tenant b, the fixture function writes b's
/// fixture, then tenant a's: b's reader reads b's rows unchanged, and so does the test user reading
/// b, which no row policy limits, so the records' own tenant conditions must keep a's rows out. The
/// fixture writes ids of its tenant's own ([`id_literal_for`]), so a row of a's that leaks in
/// changes a distinct count. A fixture with no samples of its metric fails. No query can ask for
/// another tenant than the readers' since their profile pins it, so none is read as a. Each
/// database is dropped when the check returns or panics.
///
/// # Panics
///
/// When a metric's rows of b change after a's are written, or differ when read as the test user,
/// naming the metric.
pub fn assert_metrics_read_only_their_tenant(
    sets: &[MigrationSet],
    range: TimeRange,
    metrics: &[MetricFixture<'_>],
) {
    let reads: Vec<_> = metrics
        .iter()
        .map(|&MetricFixture { def, write }| {
            let query = def
                .compile(&metric_query(range, None, &[]))
                .expect("compiles")
                .query;
            (def.id.to_string(), write, query)
        })
        .collect();
    assert_answer_only_the_readers_tenant(sets, &reads, |rows: &[MetricRow]| {
        rows.iter().any(|row| row.samples > 0)
    });
}

/// Asserts that each view of `views` reads only its tenant's rows, as
/// [`assert_metrics_read_only_their_tenant`] checks a metric's.
///
/// Each case is a view and the fixture function it reads. Every row of the view over a day, read
/// as a tenant's feature reader and as the test user reading it, is that tenant's: in a database
/// of the test's own, migrated with `sets`, tenant b's rows stay as they were after the fixture
/// function writes another tenant's fixture. A fixture with no rows of its view fails. Each
/// database is dropped when the check returns or panics.
///
/// # Panics
///
/// When a view's rows of b change after a's are written, or differ when read as the test user,
/// naming the view.
pub fn assert_views_read_only_their_tenant(sets: &[MigrationSet], views: &[(&str, WriteFixture)]) {
    let reads: Vec<_> = views
        .iter()
        .map(|&(view, write)| {
            // Decoded from JSON, so both logins print instants alike.
            let query: CompiledQuery<serde_json::Value> = CompiledQuery::over(
                pushdown_range(),
                format!("SELECT * FROM {view} ORDER BY ALL"),
                Vec::new(),
            );
            (view.to_owned(), write, query)
        })
        .collect();
    assert_answer_only_the_readers_tenant(sets, &reads, |rows: &[serde_json::Value]| {
        !rows.is_empty()
    });
}

/// Asserts that each query of `reads`, run as the feature reader of tenant b in a database of the
/// test's own migrated with `sets`, answers the same rows after its fixture function writes tenant
/// a's fixture as with b's alone, which `has_rows` must find samples in, and that the test user
/// reading b answers them too. Each read is what it checks, its fixture function and its query.
fn assert_answer_only_the_readers_tenant<R: DeserializeOwned + PartialEq + std::fmt::Debug>(
    sets: &[MigrationSet],
    reads: &[(String, WriteFixture, CompiledQuery<R>)],
    has_rows: impl Fn(&[R]) -> bool,
) {
    // One database per fixture, written once with b's fixture and once with a's, so every read of
    // that fixture compares b's rows alone with b's beside one other tenant's.
    for (write, reads) in grouped_by_fixture(reads, |(_, write, _)| *write) {
        let database = FixtureDatabase::new(sets, write);
        let FixtureDatabase { ch, tenant: b, .. } = &database;
        let reader = ch.as_feature_reader();
        let alone: Vec<_> = reads
            .iter()
            .map(|(_, _, query)| reader.fetch_rows(query))
            .collect();
        for ((subject, ..), rows) in reads.iter().zip(&alone) {
            assert!(has_rows(rows), "{subject}: the fixture has rows");
        }

        // Tenant a's fixture beside b's.
        let a = TenantId::from_uuid(Uuid::from_u128(random()));
        write(ch, a);
        for ((subject, _, query), rows) in reads.iter().zip(&alone) {
            assert_eq!(
                &reader.fetch_rows(query),
                rows,
                "{subject}: b's rows after a's were written"
            );
            assert_eq!(
                &ch.reading(*b).fetch_rows(query),
                rows,
                "{subject}: b's rows read past the row policy"
            );
        }
    }
}

/// Asserts that every view of `ch`'s database keeps the records views' contract.
///
/// Each view has a comment on itself and on each column, `SQL SECURITY INVOKER`, a `tenant_id`
/// column, declared columns of the types its body outputs, `SELECT` granted to both readers under
/// no row policy of its own, since each table it reads applies its own, and a read that fails
/// without the range as the feature reader or without a tenant as the test user. A view's
/// declared column types aren't checked against its body when it is created, so this compares
/// them.
///
/// # Panics
///
/// When the database has no view, or a view breaks a rule, naming the view.
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
pub fn assert_views_keep_their_contract(ch: &HttpClickHouse) {
    /// One view, as `system.tables` describes it.
    #[derive(serde::Deserialize)]
    struct View {
        name: String,
        comment: String,
        is_invoker: bool,
        as_select: String,
    }

    /// One declared column of a view.
    #[derive(serde::Deserialize)]
    struct Column {
        name: String,
        #[serde(rename = "type")]
        sql_type: String,
        comment: String,
    }

    let views: Vec<View> = ch.json_rows(
        "SELECT name, comment, toBool(position(create_table_query, 'SQL SECURITY INVOKER') > 0) \
         AS is_invoker, as_select FROM system.tables \
         WHERE database = currentDatabase() AND engine = 'View' ORDER BY name",
        &[],
    )
    .into_iter()
    .map(|row| serde_json::from_value(row).expect("a row of its type"))
    .collect();
    assert!(!views.is_empty(), "the migrations create views");

    let reading = ch.reading(site_tenant());
    let over_range = |sql: &str| CompiledQuery::<()>::over(pushdown_range(), sql, Vec::new());
    let mut readers = [ch.database.reader_user(), ch.database.feature_user()];
    readers.sort_unstable();
    for view in views {
        let name = &view.name;
        assert!(!view.comment.is_empty(), "{name}: no comment");
        assert!(view.is_invoker, "{name}: not SQL SECURITY INVOKER");
        reading.fetch(&over_range(&format!("SELECT * FROM {name} LIMIT 0")));

        let columns: Vec<Column> = ch
            .json_rows(
                "SELECT name, type, comment FROM system.columns \
             WHERE database = currentDatabase() AND table = {view:String} ORDER BY position",
                &[("view", name.clone())],
            )
            .into_iter()
            .map(|row| serde_json::from_value(row).expect("a row of its type"))
            .collect();
        let declared: Vec<(String, String)> = columns
            .iter()
            .map(|column| (column.name.clone(), column.sql_type.clone()))
            .collect();
        assert_eq!(
            reading.describe(&over_range(&view.as_select)),
            declared,
            "{name}: its body's columns"
        );
        assert!(
            columns.iter().any(|column| column.name == "tenant_id"),
            "{name}: no tenant_id"
        );
        let uncommented: Vec<&str> = columns
            .iter()
            .filter(|column| column.comment.is_empty())
            .map(|column| column.name.as_str())
            .collect();
        assert!(
            uncommented.is_empty(),
            "{name}: uncommented {uncommented:?}"
        );

        // Each table a view reads applies its own row policy to the reader.
        assert_eq!(ch.granted(name, "SELECT"), readers, "{name}: its readers");
        let policies = ch.run(
            "SELECT count() FROM system.row_policies \
             WHERE database = currentDatabase() AND table = {view:String}",
            &[("view", name.clone())],
        );
        assert_eq!(policies.trim(), "0", "{name}: a row policy");

        // A read that forgets the range, or a user other than a reader that names no tenant,
        // fails instead of reading everything.
        let count = format!("SELECT count() FROM {name}");
        ch.as_feature_reader()
            .refusal(&CompiledQuery::<()>::new(count.as_str(), Vec::new()));
        let text = ch.refusal(&over_range(&count));
        assert!(text.contains("SQL_scry_tenant"), "{name}: {text}");
    }
}

/// Each parameter of `query` as the HTTP interface takes it: text, an instant as `Int64`
/// nanoseconds.
fn text_params<R>(query: &CompiledQuery<R>) -> Vec<(&str, String)> {
    query
        .params()
        .iter()
        .map(|p| {
            let value = match &p.value {
                ParamValue::Tenant(tenant) => tenant.to_string(),
                ParamValue::Instant(at) => at
                    .timestamp_nanos_opt()
                    .expect("a range bound fits")
                    .to_string(),
                ParamValue::UInt32(n) => n.to_string(),
                ParamValue::UInt64(n) => n.to_string(),
                ParamValue::Int64(n) => n.to_string(),
                ParamValue::Bool(b) => b.to_string(),
                ParamValue::Text(text) => text.clone(),
                ParamValue::TextList(texts) => {
                    let quoted: Vec<String> = texts
                        .iter()
                        .map(|text| crate::clickhouse::literal(text))
                        .collect();
                    format!("[{}]", quoted.join(","))
                }
            };
            (&*p.name, value)
        })
        .collect()
}

/// Percent-encodes every byte but the unreserved ones (RFC 3986).
fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// A `FixedString(16)` id literal of `n`, for SQL a test writes by hand.
pub fn id_literal(n: u32) -> String {
    format!("unhex('{n:032x}')")
}

/// A `FixedString(16)` id literal of `n` that differs per `tenant`, so two tenants' fixtures
/// share no id.
pub fn id_literal_for(tenant: TenantId, n: u32) -> String {
    format!("unhex('{}')", hex_id_for(tenant, n))
}

/// The id [`id_literal_for`] names, in hex.
pub fn hex_id_for(tenant: TenantId, n: u32) -> String {
    let prefix = tenant.as_uuid().as_u128() >> 32;
    format!("{prefix:024x}{n:08x}")
}

/// One link a test writes, for [`links_insert_sql`]; `unit`, `child` and `parent` are id
/// literals.
#[derive(Clone, Copy, Debug)]
pub struct Link<'a> {
    /// The linker that wrote it, such as `codex.span`.
    pub linker: &'a str,
    /// The unit the linker's batch covers, such as a session.
    pub unit: &'a str,
    /// The link's kind, such as `span_of`.
    pub kind: &'a str,
    /// The record linked.
    pub child: &'a str,
    /// The record it links to.
    pub parent: &'a str,
}

/// One insert of `tenant`'s links, each with its linker's batch header for its unit.
///
/// The batches are at linker version 1 and generation 1, so they are current until a later
/// insert writes a batch of the same linker and unit, which then supersedes them.
pub fn links_insert_sql(tenant: TenantId, links: &[Link<'_>]) -> String {
    let rows: Vec<String> = links
        .iter()
        .flat_map(|link| {
            let Link {
                linker,
                unit,
                kind,
                child,
                parent,
            } = *link;
            let row = |kind: &str, child: &str, parent: &str| {
                format!(
                    "('{tenant}', '{linker}', 1, {unit}, 1, 1, {unit}, '{kind}', {child}, {parent})"
                )
            };
            [row("batch", unit, "NULL"), row(kind, child, parent)]
        })
        .collect();
    format!(
        "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, unit_version, \
         unit_digest, kind, child_event_id, parent_event_id) VALUES {}",
        rows.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    // A filter reaches a read only as an `in` of that very column with a set.
    #[test]
    fn a_filter_is_found_only_as_an_in_of_its_column_with_a_set() {
        let set = "__set_Nullable(String)_18420026578734731221_9715476046462151868";
        let cases = [
            (format!("and(in(__table4.model, {set}), true)"), true),
            (format!("in(model, {set})"), true),
            // Another column, or one the name is a prefix of.
            (format!("in(__table4.harness, {set})"), false),
            (format!("in(__table4.model_family, {set})"), false),
            // An `in` that closed before the set: the column and the set in two predicates.
            (
                format!("and(in(__table4.model, __table4.other), has({set}, __table4.x))"),
                false,
            ),
            (format!("notIn(__table4.model, {set})"), false),
            (format!("and(not(in(__table4.model, {set})), true)"), false),
            (format!("in(__table4.model, {set}, 'x')"), false),
            // An expression over the column, as a dimension computed from it reaches its read.
            (
                format!(
                    "in(CAST(nullIf(toString(__table1.model), ''), 'Nullable(String)'), {set})"
                ),
                true,
            ),
            (format!("in(__table4.model, {set}"), false),
            ("in(__table4.model, 'm')".to_owned(), false),
            ("equals(__table4.model, 'm')".to_owned(), false),
        ];
        for (text, expected) in cases {
            assert_eq!(filters_column_by_set(&text, "model"), expected, "{text}");
        }
    }

    // A bloom filter bounds a read that looks its column up in a set, whether or not a false
    // positive kept every granule; any other index only by dropping granules.
    #[test]
    fn a_skip_index_bounds_a_read_by_its_lookup_or_its_dropped_granules() {
        let set = "__set_1211333713288113408_11591818762467215256";
        let read = |prewhere: &str, description: &str, granules: &str| {
            format!(
                "Prewhere filter column: {prewhere}\nName: event_id_idx\n\
                 Description: {description}\nParts: 2/2\nGranules: {granules}"
            )
        };
        let lookup = format!("and(in(__table7.event_id, {set}), equals(tenant_id, 't'))");
        let cases = [
            (read(&lookup, "bloom_filter GRANULARITY 1", "2/2"), true),
            (read(&lookup, "bloom_filter GRANULARITY 1", "1/2"), true),
            (
                read(
                    &format!("notIn(__table7.event_id, {set})"),
                    "bloom_filter GRANULARITY 1",
                    "2/2",
                ),
                false,
            ),
            (
                read(
                    "equals(tenant_id, 't')",
                    "bloom_filter GRANULARITY 1",
                    "2/2",
                ),
                false,
            ),
            (read(&lookup, "minmax GRANULARITY 1", "2/2"), false),
            (read(&lookup, "minmax GRANULARITY 1", "1/2"), true),
            (format!("Prewhere filter column: {lookup}"), false),
        ];
        for (plan, expected) in cases {
            let lines: Vec<&str> = plan.lines().collect();
            assert_eq!(
                is_applying_skip_index(&lines, "event_id_idx"),
                expected,
                "{plan}"
            );
        }
    }

    // A read bounds `ts` on both sides, by the range's start and its end.
    #[test]
    fn a_read_bounds_its_range_only_on_both_sides() {
        let day = |d| {
            Utc.with_ymd_and_hms(2026, 1, d, 0, 0, 0)
                .single()
                .expect("a valid time")
        };
        let range = TimeRange::new(day(1), day(2)).expect("a valid range");
        let (start, end) = (day(1).timestamp(), day(2).timestamp());
        let cases = [
            (
                format!(
                    "and((tenant_id in ['t', 't']), and((ts in ['{start}', +Inf)), (ts in (-Inf, '{end}'))))"
                ),
                true,
            ),
            (
                format!("and((tenant_id in ['t', 't']), (ts in ['{start}', +Inf)))"),
                false,
            ),
            (format!("(ts in (-Inf, '{end}'))"), false),
            (
                format!("and((ts in ['{end}', +Inf)), (ts in (-Inf, '{start}')))"),
                false,
            ),
        ];
        for (key, expected) in cases {
            assert_eq!(bounds_ts_by(&key, range), expected, "{key}");
        }
    }

    /// The stored steps read once by the range and once by their sessions' set.
    const STEP_READS: &[(&str, Bound)] = &[
        ("core_session_step", Bound::Range),
        ("core_session_step", Bound::Key("session_id")),
    ];

    /// [`STEP_READS`] declared in the other order.
    const KEY_FIRST: &[(&str, Bound)] = &[
        ("core_session_step", Bound::Key("session_id")),
        ("core_session_step", Bound::Range),
    ];

    /// The stored steps read once, by the range.
    const ONE_READ: &[(&str, Bound)] = &[("core_session_step", Bound::Range)];

    /// A plan of one `core_session_step` read of `tenant` per primary-key condition of `keys`,
    /// each after the tenant's.
    fn step_plan(tenant: TenantId, keys: &[&str]) -> String {
        let mut plan = String::new();
        for key in keys {
            writeln!(
                plan,
                "ReadFromMergeTree (scry.core_session_step)\nPrimaryKey\n\
                 Condition: and((tenant_id in ['{tenant}', '{tenant}']), {key})"
            )
            .expect("writing to a String");
        }
        plan
    }

    /// The primary-key conditions of a read by the sessions' set and the pushdown range, and of a
    /// read by the set alone.
    fn ranged_and_keyed() -> (String, &'static str) {
        let range = pushdown_range();
        let (start, end) = (range.start().timestamp(), range.end().timestamp());
        let keyed = "(session_id in 1-element set)";
        let ranged =
            format!("and({keyed}, and((ts in ['{start}', +Inf)), (ts in (-Inf, '{end}'))))");
        (ranged, keyed)
    }

    /// Checks `plan` of `tenant` against `reads` under `count`.
    fn check(
        plan: &str,
        tenant: TenantId,
        reads: &'static [(&'static str, Bound)],
        count: ReadCount,
    ) {
        let pushdown = Pushdown {
            reads,
            tenant_only: &[],
            filter: None,
        };
        assert_reads_are_bounded("m", plan, tenant, &pushdown, count);
    }

    // Each declared entry takes a read of its own, whichever order the plan and the entries come
    // in, even where one read meets both bounds.
    #[test]
    fn per_entry_counts_pass_when_each_entry_has_a_read_of_its_own() {
        let tenant = TenantId::from_uuid(Uuid::from_u128(1));
        let (ranged, keyed) = ranged_and_keyed();
        for reads in [STEP_READS, KEY_FIRST] {
            for keys in [[ranged.as_str(), keyed], [keyed, ranged.as_str()]] {
                check(
                    &step_plan(tenant, &keys),
                    tenant,
                    reads,
                    ReadCount::PerEntry,
                );
            }
        }
    }

    // Two reads by the set alone meet the key's entry twice and the range's never.
    #[test]
    #[should_panic(expected = "no read of its own for each bound on ts and session_id")]
    fn per_entry_counts_fail_when_two_reads_meet_one_entry_and_none_the_other() {
        let tenant = TenantId::from_uuid(Uuid::from_u128(1));
        let (_, keyed) = ranged_and_keyed();
        let plan = step_plan(tenant, &[keyed, keyed]);
        // Any bound of a table bounds each of its reads under `Any`.
        check(&plan, tenant, STEP_READS, ReadCount::Any);
        check(&plan, tenant, STEP_READS, ReadCount::PerEntry);
    }

    // A table the records join twice shows as a read too many.
    #[test]
    #[should_panic(expected = "core_session_step: 2 reads, 1 declared")]
    fn per_entry_counts_fail_when_a_table_is_read_more_times_than_declared() {
        let tenant = TenantId::from_uuid(Uuid::from_u128(1));
        let (ranged, _) = ranged_and_keyed();
        let plan = step_plan(tenant, &[ranged.as_str(), ranged.as_str()]);
        check(&plan, tenant, ONE_READ, ReadCount::Any);
        check(&plan, tenant, ONE_READ, ReadCount::PerEntry);
    }

    // A read bounds `ts` below by its own start, with or without an end.
    #[test]
    fn a_read_bounds_its_start_only_by_that_start() {
        let hour = |h| {
            Utc.with_ymd_and_hms(2026, 1, 1, h, 0, 0)
                .single()
                .expect("a valid time")
        };
        let (start, later) = (hour(1).timestamp(), hour(2).timestamp());
        let cases = [
            (
                format!("and((tenant_id in ['t', 't']), (ts in ['{start}', +Inf)))"),
                true,
            ),
            (
                format!("and((ts in ['{start}', +Inf)), (ts in (-Inf, '{later}')))"),
                true,
            ),
            (format!("(ts in ['{later}', +Inf))"), false),
            (format!("(ts in (-Inf, '{start}'))"), false),
            ("(tenant_id in ['t', 't'])".to_owned(), false),
        ];
        for (key, expected) in cases {
            assert_eq!(bounds_ts_from(&key, hour(1)), expected, "{key}");
        }
    }

    #[test]
    fn a_dedicated_slug_fits_whatever_the_worktree_length() {
        let random = 0xabcd_ef01_u128 << 96;
        let longest = "a".repeat(WorktreeSlug::MAX_LEN);
        let kept = "a".repeat(WorktreeSlug::MAX_LEN - "-abcdef01".len());
        let cases = [
            (
                "feat-cli",
                "startup",
                "feat-cli-startup-abcdef01".to_owned(),
            ),
            // The label loses its end, and the hyphen it would end in.
            (
                "fix-dev-stores-connections",
                "rerun-unmarked",
                "fix-dev-stores-connections-rerun-abcdef01".to_owned(),
            ),
            (longest.as_str(), "pg-together", format!("{kept}-abcdef01")),
            // A worktree cut at a hyphen loses the hyphen too.
            (
                &format!("{}-bbbb", &kept[1..]),
                "raise-lock",
                format!("{}-abcdef01", &kept[1..]),
            ),
        ];
        for (worktree, label, expected) in cases {
            let worktree = worktree.parse().expect("a valid worktree slug");
            let slug = dedicated_slug(&worktree, label, random);
            assert_eq!(slug.as_str(), expected, "{label}");
            assert!(slug.as_str().len() <= WorktreeSlug::MAX_LEN);
        }
    }

    // Two worktrees that share a long prefix get databases of their own, each its own worktree's
    // site and no test's leftover database.
    #[test]
    fn a_shared_test_database_belongs_to_its_worktree_alone() {
        let slug = |s: &str| s.parse::<WorktreeSlug>().expect("a valid slug");
        let long = "a".repeat(WorktreeSlug::MAX_LEN);
        let worktrees = [
            "feat-pipeline-health-telemetry-monitors",
            "feat-pipeline-health-telemetry",
            "feat-records-views-usage-cost-half",
            long.as_str(),
        ];
        let shared: Vec<WorktreeSlug> = worktrees
            .iter()
            .map(|worktree| shared_slug(&slug(worktree), &["usage-cost"]))
            .collect();
        for (site, worktree) in shared.iter().zip(worktrees) {
            assert!(site.is_site_of(worktree), "{site:?} of {worktree}");
            let (_, tag) = site.as_str().rsplit_once('-').expect("a tag");
            assert!(!tag.bytes().all(|b| b.is_ascii_hexdigit()), "{site:?}");
        }
        assert_ne!(shared[0], shared[1]);
        assert_ne!(
            shared_slug(&slug("feat-x"), &["usage-cost"]),
            shared_slug(&slug("feat-x"), &["usage-cost", "tools"])
        );
    }

    // The sweep takes a test's own databases, a removed worktree's included, and never an
    // install's or a worktree's own, shared or end-to-end ones, even a worktree's whose name ends
    // as a test's own does.
    #[test]
    fn the_sweep_takes_only_the_databases_a_test_made_for_itself() {
        let slug = |s: &str| s.parse::<WorktreeSlug>().expect("a valid slug");
        let database = |slug: WorktreeSlug| DatabaseName::for_target(&Target::WorktreeTest(slug));
        let random = 0xabcd_ef01_u128 << 96;
        let (replay, hex_named) = (slug("feat-session-replay"), slug("review-0123abcd"));
        let worktrees = Worktrees(vec![
            replay.as_str().to_owned(),
            hex_named.as_str().to_owned(),
        ]);
        for own in [
            database(dedicated_slug(&replay, "rerun-unmarked", random)),
            database(dedicated_slug(&slug("removed-worktree"), "pool", random)),
            database(dedicated_slug(&hex_named, "pool", random)),
        ] {
            assert_eq!(dedicated_name(own.as_str(), &worktrees), Some(own));
        }
        for kept in [
            DatabaseName::for_target(&Target::Install),
            DatabaseName::for_target(&Target::Worktree(replay.clone())),
            DatabaseName::for_target(&Target::Worktree(dedicated_slug(&replay, "x", random))),
            database(replay.clone()),
            database(shared_slug(&replay, &["usage-cost"])),
            database(slug("feat-session-replay-e2e")),
            database(hex_named),
        ] {
            assert_eq!(dedicated_name(kept.as_str(), &worktrees), None, "{kept}");
        }
    }

    // Of the old databases, the sweep takes each idle test's own once, whichever stores list it,
    // and leaves one a connection or query is open on, and a listed worktree's own.
    #[test]
    fn the_sweep_takes_a_tests_own_database_only_while_none_is_open_on_it() {
        let slug = |s: &str| s.parse::<WorktreeSlug>().expect("a valid slug");
        let database = |slug: WorktreeSlug| DatabaseName::for_target(&Target::WorktreeTest(slug));
        let replay = slug("feat-session-replay");
        let idle = database(dedicated_slug(&replay, "idle", 0xabcd_ef01_u128 << 96));
        let open = database(dedicated_slug(&replay, "open", 0x1234_5678_u128 << 96));
        let hex_named = slug("review-0123abcd");
        let old_databases =
            [&idle, &open, &idle, &database(hex_named.clone())].map(ToString::to_string);
        let busy = BTreeSet::from([open.as_str().to_owned()]);
        let worktrees = Worktrees(vec![
            replay.as_str().to_owned(),
            hex_named.as_str().to_owned(),
        ]);
        assert_eq!(
            sweepable_databases(&old_databases, &busy, &worktrees),
            [idle]
        );
    }

    // Of the old idle databases, the sweep takes both of each site of a removed worktree and a
    // test's own of a listed one, and leaves a listed worktree's sites, one a connection or query is
    // open on, and names no site's database has.
    #[test]
    fn the_sweep_takes_the_sites_of_only_a_removed_worktree() {
        let slug = |s: &str| s.parse::<WorktreeSlug>().expect("a valid slug");
        let site_databases = |site: WorktreeSlug| {
            [Target::Worktree(site.clone()), Target::WorktreeTest(site)]
                .map(|target| DatabaseName::for_target(&target).to_string())
        };
        let (live, removed) = (slug("feat-session-replay"), slug("removed-worktree"));
        let removed_sites = [
            removed.clone(),
            slug("removed-worktree-e2e"),
            shared_slug(&removed, &["usage-cost"]),
        ];
        let kept_sites = [
            live.clone(),
            slug("feat-session-replay-e2e"),
            shared_slug(&live, &["usage-cost"]),
        ];
        let busy_site = slug("busy-worktree");
        let [busy_database, busy_test_database] = site_databases(busy_site);
        let live_test_own = DatabaseName::for_target(&Target::WorktreeTest(dedicated_slug(
            &live,
            "pool",
            0xabcd_ef01_u128 << 96,
        )))
        .to_string();
        let mut dropped: Vec<String> = removed_sites.into_iter().flat_map(site_databases).collect();
        dropped.extend([busy_test_database, live_test_own]);
        let not_sites = [
            "scry",
            "scry_wt_removed-worktree",
            "scry_wt_Removed_test",
            "other",
        ];
        let old_databases: Vec<String> = dropped
            .iter()
            .cloned()
            .chain(kept_sites.into_iter().flat_map(site_databases))
            .chain([busy_database.clone()])
            .chain(not_sites.map(str::to_owned))
            .collect();
        let worktrees = Worktrees(vec!["scry".to_owned(), live.as_str().to_owned()]);
        dropped.sort();
        assert_eq!(
            sweepable_databases(&old_databases, &BTreeSet::from([busy_database]), &worktrees)
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            dropped
        );
    }

    // With no worktree listed every site would read as dead, so an empty listing is no list, and
    // neither a sweep nor a prune gets one.
    #[test]
    fn an_empty_worktree_listing_is_no_list() {
        assert!(Worktrees::new(worktree_names("")).is_none());
        assert!(Worktrees::new(vec!["main".to_owned()]).is_some());
    }

    // `git worktree list --porcelain -z` (git 2.x) for worktrees whose folders hold a quote, a
    // double quote, a backslash, a newline and a space, one detached and one whose folder is gone.
    #[test]
    fn the_worktree_listing_keeps_every_name_whatever_its_path_holds() {
        let head = "HEAD 6c6140b3d789a098fc94d7cb7da86ea0f2ae6340";
        let porcelain = [
            format!("worktree /srv/wt/main\0{head}\0branch refs/heads/main\0"),
            format!("worktree /srv/wt/a\"b/q-1\0{head}\0branch refs/heads/q-1\0"),
            format!("worktree /srv/wt/a\\b/bs-2\0{head}\0branch refs/heads/bs-2\0"),
            format!("worktree /srv/wt/det-5\0{head}\0detached\0"),
            format!(
                "worktree /srv/wt/gone-6\0{head}\0branch refs/heads/gone-6\0\
                 prunable gitdir file points to non-existent location\0"
            ),
            format!("worktree /srv/wt/new\nline/nl-4\0{head}\0branch refs/heads/nl-4\0"),
            format!(
                "worktree /srv/wt/runner's/review-0123abcd\0{head}\0\
                 branch refs/heads/review-0123abcd\0"
            ),
            format!("worktree /srv/wt/sp ace/sp-3\0{head}\0branch refs/heads/sp-3\0"),
        ]
        .join("\0")
            + "\0";
        assert_eq!(
            worktree_names(&porcelain),
            [
                "main",
                "q-1",
                "bs-2",
                "det-5",
                "gone-6",
                "nl-4",
                "review-0123abcd",
                "sp-3"
            ]
        );
    }

    proptest::proptest! {
        // git's output is outside input: the listing reads any text without panicking.
        #[test]
        fn the_worktree_listing_never_panics(porcelain in proptest::prelude::any::<String>()) {
            let _ = worktree_names(&porcelain);
        }

        // A store's catalog holds any name anyone gave a database: the sweep reads each without
        // panicking, one shaped as a worktree's test database included.
        #[test]
        fn a_catalog_name_never_panics_the_sweep(
            name in proptest::prelude::any::<String>(),
            slug in "[a-z0-9_-]{0,64}",
        ) {
            let main = Worktrees(vec!["main".to_owned()]);
            let _ = dedicated_name(&name, &main);
            let _ = dead_site_database(&name, &main);
            let _ = dead_site_database(&format!("{WORKTREE_PREFIX}{slug}"), &main);
            let _ = dedicated_name(
                &format!("{WORKTREE_PREFIX}{slug}{TEST_SUFFIX}"),
                &Worktrees(vec![slug]),
            );
        }
    }

    // git refuses a folder that holds no repository, and a missing one: the caller gets the
    // refusal, never an empty list.
    #[test]
    fn a_failed_worktree_listing_is_an_error() {
        for repo in ["/", "/nonexistent/checkout"] {
            assert!(
                matches!(
                    list_worktrees(Path::new(repo)),
                    Err(ListWorktreesError::Refused { .. })
                ),
                "{repo}"
            );
        }
    }

    // In a checkout git can't read, the sweep fails before it reaches the stores, so it drops
    // nothing and the run that called it goes on. Outside `just test-int` reaching them panics.
    #[tokio::test]
    async fn a_sweep_where_git_cant_list_the_worktrees_drops_nothing() {
        assert!(matches!(
            plan_sweep(Path::new("/")).await,
            Err(ListWorktreesError::Refused { .. })
        ));
    }

    // A young database is never listed for the sweep, and an old one is in each store. Listed
    // before the busy filter, which would keep it out while this test's connections are open.
    #[tokio::test]
    #[ignore = "needs the services"]
    async fn the_sweep_lists_a_database_only_once_older_than_its_age() {
        let database = DedicatedDatabase::new("sweep-age");
        let _stores = TestStores::migrated((*database).clone(), &[core_migrations()]).await;
        let name = database.as_str().to_owned();
        let mut admin = connect_maintenance().await;
        let mut listed = async |age| {
            (
                fetch_clickhouse_databases_older_than(age)
                    .await
                    .contains(&name),
                fetch_postgres_databases_older_than(&mut admin, age)
                    .await
                    .contains(&name),
            )
        };
        assert_eq!(listed(SWEEP_AGE).await, (false, false), "made just now");
        // Both catalogs keep whole seconds.
        // test-wait: both stores measure database age in whole real seconds.
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(
            listed(Duration::ZERO).await,
            (true, true),
            "made before now"
        );
    }

    // A database a drop is removing has lost its files before the drop commits, so a sweep then
    // reads no made time for it rather than failing.
    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_postgres_database_without_its_files_has_no_made_time() {
        let mut admin = connect_maintenance().await;
        // `POSTGRES_MADE_SQL` is a constant with no value in it, so the text is safe.
        let has_no_time: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT {POSTGRES_MADE_SQL} IS NULL FROM (SELECT 0::oid AS oid) AS dropped"
        )))
        .fetch_one(&mut admin)
        .await
        .expect("reads the made time");
        assert!(has_no_time);
    }

    // A second session finds the sweep lock taken while the first holds it.
    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_sweep_lock_is_held_by_one_session_at_a_time() {
        let key = format!("sweep-lock-test-{:x}", random());
        let _first = MaintenanceLock::try_take(&key).await.expect("free");
        assert!(
            MaintenanceLock::try_take(&key).await.is_none(),
            "held by the first"
        );
    }

    // A prune's drops wait for a sweep that holds the lock, and run once it lets go.
    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_prune_drops_only_while_no_sweep_holds_the_lock() {
        let key = format!("sweep-lock-test-{:x}", random());
        let sweep = MaintenanceLock::try_take(&key).await.expect("free");
        let drops = || drop_site_databases_holding(&key, &[]);
        assert!(
            tokio::time::timeout(Duration::from_secs(1), drops())
                .await
                .is_err(),
            "waits for the sweep"
        );
        sweep.admin.close().await.expect("closes");
        tokio::time::timeout(Duration::from_secs(30), drops())
            .await
            .expect("drops once the sweep lets go");
    }

    #[test]
    fn a_site_belongs_only_to_the_worktree_it_was_named_after() {
        let slug = |s: &str| s.parse::<WorktreeSlug>().expect("a valid slug");
        let random = 0xabcd_ef01_u128 << 96;
        let replay = slug("feat-session-replay");
        let alerts = slug("feat-alerts");
        let long = "a".repeat(WorktreeSlug::MAX_LEN);
        let long_e2e = format!("{}-e2e", WorktreeSlug::site_prefix(&long));
        let cases = [
            (slug("feat-session-replay"), "feat-session-replay", true),
            (slug("feat-session-replay-e2e"), "feat-session-replay", true),
            (
                dedicated_slug(&replay, "rerun-unmarked", random),
                "feat-session-replay",
                true,
            ),
            (
                dedicated_slug(&replay, "rerun-unmarked", random),
                "feat-alerts",
                false,
            ),
            (
                dedicated_slug(&alerts, "session-replay-rerun", random),
                "feat-session-replay",
                false,
            ),
            (dedicated_slug(&slug(&long), "pool", random), &long, true),
            (slug(&long_e2e), &long, true),
            // A folder name that can't be a slug still names its end-to-end sites.
            (slug("fix-flaky-test-e2e"), "fix-flaky-test", true),
            (slug("feat-session"), "feat-session-replay", false),
            (slug("feat-session-replayed"), "feat-session-replay", false),
        ];
        for (site, worktree, expected) in cases {
            assert_eq!(
                site.is_site_of(worktree),
                expected,
                "{site:?} of {worktree}"
            );
        }
    }
}

/// Log lines a test's subscriber writes, kept for the test to read.
#[derive(Clone, Default)]
pub struct LogLines(pub Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogLines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .expect("not poisoned")
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
