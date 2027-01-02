//! Tests against the dev ClickHouse and Postgres, run with `just test-int scry-server`. Each test
//! uses this worktree's `_test` databases under its own random tenant, stream, harness and
//! consumer names, and reads only the blocks it wrote. A test of the server's startup, which
//! retires every consumer the server doesn't run, gets databases of its own and drops them at the
//! end.
#![expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse query parameters are spelled {name:Type}"
)]

mod compaction;
mod copies;
mod counter;
mod deletions;
mod expiry;
mod forks;
mod metric_pages;
mod purge;
mod rankings;
mod request;
mod routes;
mod sessions;
mod slow_thresholds;
mod sql;
mod status_line;
mod uncounted;

use std::collections::{BTreeMap, BTreeSet};
use std::num::{NonZeroU32, NonZeroU64};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use chrono::{DateTime, SecondsFormat, TimeDelta, TimeZone as _, Utc};
use scry_count::price_catalog;
use scry_pipeline::envelope::Build;
use scry_pipeline::{
    Connector, Harness, HostContext, LinkInput, Linker, MapOutcome, Normalizer, RawLines,
    RawRecord, Related, Roots, RowContext, UnreadPaths,
};
use scry_platform::SingleTenant;
use scry_query::test_util::time_zones;
use scry_query::{CompiledQuery, InvalidTimeZonesError, Registry};
use scry_schema::{
    CLAUDE_CODE_WORKFLOW_RUN_ID_ATTRIBUTE, CoreRow, CoreTable, EventId, ExtId, HarnessKind, HostId,
    Link, LinkerId, MetricId, NativeId, NormalizerId, Owner, Person, RawRef, RawTable, SessionId,
    StreamName, TableRows, TenantId, TraceId, TurnId, Unit, UnitKind,
};
use scry_store::server::purge::PurgeReach;
use scry_store::server::replay::{ReplayId, ReplayStep, ReplayTrigger, STEP_BLOCKS};
use scry_store::test_util::{
    DedicatedDatabase, HeldTable, OwnQueries, TestStores, begin_one, block_max, clickhouse_config,
    execute_as_owner, head, head_up_to, hex_id_for, id_literal_for, plan_cursor, postgres_config,
    query_log, random, scan_key, site_tenant, store_call_lines_on, store_scan_versions,
    test_database_for, wait_for_blocked_advisory_lock, wait_for_blocked_table_lock,
};
use scry_store::{
    BackfillStart, BlockRange, ClickHouse, ClickHouseConfig, CursorKey, CursorPass, CursorRow,
    DatabaseName, Enqueue, LiveCursorKey, LockedCursor, Plan, Postgres, QueueEntry, SettleRule,
    SourceTable, StoreSessionsError,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, broadcast, oneshot, watch};
use tokio_stream::StreamExt as _;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tower::ServiceExt as _;
use uuid::Uuid;

use crate::api::usage_cost::seed_prices;
use crate::failures::{Failures, LoopKey, SettleLoop};
use crate::features::migration_sets;
use crate::fixtures::{
    EmptyBatchLinker, EventsConnector, EventsHarness, Installed, RowOrigin, SessionEnds,
    SessionLinker, session_changes,
};
use crate::heads::CachedHeads;
use crate::link::{
    self, CALL_LINES_ID, LinkConsumer, LinkCursor, ReadBounds, SESSION_FACTS_ID,
    SESSION_FACTS_STORAGE, SESSION_STEPS_ID, SESSIONS_PER_PASS, StoreBulkError,
};
use crate::live::{self, LiveEvent, NormalizerProgress, SessionPart};
use crate::normalize::{MappedRange, range_count_rows, writers_of};
use crate::pipeline::{Freshness, FreshnessRead};
use crate::repeat::{LinkUnitError, PassError, Progress};
use crate::replay::{self, ListedReads, Permit, RangeReads, Runner};
use crate::reprice::{PendingReprice, RepriceError};
use crate::scan::{Scan, owner_starts, running_normalizers};
use crate::session_index::{SESSION_INDEX_VERSION, retire_stale_index_versions, session_blocks};
use crate::{
    App, HostPerson, ServerConfig, ServerError, SignInKey, Stores, record_host_person, router,
};

/// Eight random hex digits, for names no other test uses.
fn hex() -> String {
    format!("{:08x}", random() >> 96)
}

/// Both stores on `database`, both migrated.
pub(crate) async fn stores_on(database: DatabaseName) -> Stores {
    let TestStores {
        clickhouse,
        postgres,
    } = TestStores::migrated(database, &migration_sets()).await;
    Stores {
        clickhouse,
        postgres,
    }
}

/// This worktree's test databases of the server's migration sets, which its tests share.
pub(crate) fn server_test_database() -> DatabaseName {
    test_database_for(&migration_sets())
}

/// This worktree's test databases, both migrated.
async fn stores() -> Stores {
    stores_on(server_test_database()).await
}

/// A plain client on the test server, in no database.
fn server_client() -> clickhouse::Client {
    let config = clickhouse_config();
    clickhouse::Client::default()
        .with_url(config.url)
        .with_user(config.user)
        .with_password(config.password.expose())
}

/// A plain client, for statements the store has no method for.
pub(crate) fn raw_client() -> clickhouse::Client {
    client_on(&server_test_database())
}

/// Stores the facts of `tenant`'s `sessions`, as 32 hex digits each, as the startup's bulk does,
/// under a generation the link queue's sequence draws, for a test that seeds through a client.
pub(crate) async fn store_session_facts_on(stores: &Stores, tenant: TenantId, sessions: &[&str]) {
    let sessions: Vec<SessionId> = sessions
        .iter()
        .map(|session| session.parse().expect("32 hex digits"))
        .collect();
    let batch = stores
        .postgres
        .draw_consumer_batch(
            tenant,
            SESSION_FACTS_ID.clone(),
            scry_schema::SESSION_FACTS_VERSION,
            sessions.into(),
        )
        .await
        .expect("draws");
    stores
        .clickhouse
        .store_sessions(&batch, &SESSION_FACTS_STORAGE.rule(), async |_| Ok(()))
        .await
        .expect("stores the sessions' facts");
}

/// A plain client on `database`.
pub(crate) fn client_on(database: &DatabaseName) -> clickhouse::Client {
    server_client().with_database(database.as_str())
}

/// Heads read on every pass, so a pass sees the rows its test just wrote; they track no stream.
pub(crate) fn fresh() -> CachedHeads {
    CachedHeads::new(Duration::ZERO, [])
}

const LOGS: SourceTable = SourceTable::Raw(RawTable::Logs);

/// `n` as the most blocks a scan passes over at once; panics when `n` is 0.
pub(crate) fn blocks(n: u64) -> NonZeroU64 {
    NonZeroU64::new(n).expect("non-zero")
}

/// Far enough ahead that every queued entry is due.
fn later() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2100, 1, 1, 0, 0, 0)
        .single()
        .expect("a valid time")
}

/// The call lines' queue entries, settled or not.
async fn call_lines_queue(postgres: &Postgres) -> Vec<QueueEntry> {
    queue(postgres, &CALL_LINES_ID, scry_query::CALL_LINES_VERSION).await
}

/// The session facts' queue entries, settled or not.
async fn session_facts_queue(postgres: &Postgres) -> Vec<QueueEntry> {
    queue(
        postgres,
        &SESSION_FACTS_ID,
        scry_schema::SESSION_FACTS_VERSION,
    )
    .await
}

/// `consumer`'s queue entries at `version`, settled or not.
async fn queue(postgres: &Postgres, consumer: &LinkerId, version: u32) -> Vec<QueueEntry> {
    postgres
        .due(
            consumer,
            version,
            later(),
            SettleRule::Idle(Duration::ZERO),
            usize::MAX,
            100,
        )
        .await
        .expect("reads the queue")
}

/// The session steps' queue entries, settled or not.
async fn session_steps_queue(postgres: &Postgres) -> Vec<QueueEntry> {
    postgres
        .due(
            &SESSION_STEPS_ID,
            scry_query::SESSION_STEPS_VERSION,
            later(),
            SettleRule::Idle(Duration::ZERO),
            usize::MAX,
            100,
        )
        .await
        .expect("reads the queue")
}

/// Inserts one log per body, of `tenant` on `stream`, as one block into `database`.
async fn insert_logs(database: &DatabaseName, tenant: Uuid, stream: &StreamName, bodies: &[&str]) {
    client_on(database)
        .query(
            "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes, Body) \
             SELECT toDateTime64('2026-01-02 03:04:05', 9), \
               map('scry.tenant_id', {tenant:String}, 'scry.stream', {stream:String}), \
               arrayJoin({bodies:Array(String)})",
        )
        .param("tenant", tenant.to_string())
        .param("stream", stream.as_str())
        .param("bodies", bodies)
        .execute()
        .await
        .expect("inserts logs");
}

/// The owner a test normalizer's scans run under: its own id, so each test's normalizer has
/// cursors of its own.
fn owner_of(normalizer: &NormalizerId) -> ExtId {
    normalizer
        .as_str()
        .parse()
        .expect("a test normalizer's id is an owner id")
}

/// `normalizer`'s scans, under an owner of its own ([`owner_of`]), as a connector's are.
fn normalizer_scans(
    normalizer: &Arc<dyn Normalizer>,
    live: &broadcast::Sender<LiveEvent>,
    blocks_max: NonZeroU64,
) -> Vec<Scan> {
    Scan::for_connector_normalizers(
        &owner_of(normalizer.id()),
        std::slice::from_ref(normalizer),
        live,
        blocks_max,
    )
}

/// One normalizer over a stream of its own, with its cursor past every block written before.
struct Normalizing {
    stores: Stores,
    normalizer: Arc<SessionEnds>,
    live: broadcast::Sender<LiveEvent>,
    /// Heads read on every pass, tracking the normalizer's streams.
    heads: CachedHeads,
    /// The highest `core_session_end` block before the test wrote.
    core_before: u64,
    /// Where the cursor started.
    start: u64,
}

impl Normalizing {
    /// A normalizer over a stream of its own on `stores`, its cursor not yet created.
    async fn with_stores(stores: Stores) -> Self {
        let normalizer = Arc::new(SessionEnds::new(
            format!("test.n{}", hex()).parse().expect("valid id"),
            format!("test.s{}", hex()).parse().expect("valid stream"),
        ));
        let core_before =
            block_max(&stores.clickhouse, SourceTable::Core(CoreTable::SessionEnd)).await;
        Self {
            stores,
            normalizer,
            live: broadcast::channel(64).0,
            heads: fresh(),
            core_before,
            start: 0,
        }
    }

    /// A normalizer on this worktree's test databases, its cursor past every block written
    /// before.
    async fn new() -> Self {
        let normalizing = Self::with_stores(stores().await).await;
        // Skip the history other tests left, so a pass reads only this test's blocks.
        let start = block_max(&normalizing.stores.clickhouse, LOGS).await;
        let normalizing = normalizing.starting_at(start).await;
        Self {
            heads: normalizing.tracking(Duration::ZERO),
            ..normalizing
        }
    }

    /// This normalizer with its cursor created at block `start`, so its first pass reads the
    /// blocks after it.
    async fn starting_at(self, start: u64) -> Self {
        if let Some(plan) = self.plan(start).await {
            plan.finish()
                .await
                .expect("finishes")
                .release()
                .await
                .expect("releases");
        }
        Self { start, ..self }
    }

    /// Heads read at most once per `max_age`, tracking the normalizer's streams as the server's do,
    /// so a pass skips a range they prove holds none of them.
    fn tracking(&self, max_age: Duration) -> CachedHeads {
        CachedHeads::new(max_age, self.scan(NonZeroU64::MIN).input_streams())
    }

    fn stream(&self) -> &StreamName {
        self.normalizer.inputs[0].inventory.stream()
    }

    /// The normalizer's scan, passing over at most `blocks_max` blocks at once; every one shares
    /// one cursor.
    fn scan(&self, blocks_max: NonZeroU64) -> Scan {
        let normalizer: Arc<dyn Normalizer> = Arc::<SessionEnds>::clone(&self.normalizer);
        let [scan] = normalizer_scans(&normalizer, &self.live, blocks_max)
            .try_into()
            .unwrap_or_else(|_| panic!("one raw table"));
        scan
    }

    /// Locks the idle cursor and plans up to `hi`; `None` when it is already there.
    async fn plan(&self, hi: u64) -> Option<scry_store::PlannedCursor> {
        let Stores {
            clickhouse,
            postgres,
        } = &self.stores;
        let normalizer = &self.normalizer;
        let uuid = head(clickhouse, LOGS).await.uuid;
        let LockedCursor::Idle(idle) = postgres
            .lock_live_cursor(
                LiveCursorKey::scan(owner_of(normalizer.id()), RawTable::Logs),
                uuid,
            )
            .await
            .expect("locks")
        else {
            panic!("the cursor is idle");
        };
        match idle.plan(hi, NonZeroU64::MIN).await.expect("plans") {
            Plan::Planned(plan) => Some(plan),
            Plan::UpToDate(idle) => {
                idle.release().await.expect("releases");
                None
            }
        }
    }

    /// Inserts one log per body, of `tenant` on the normalizer's stream, as one block.
    async fn insert(&self, tenant: Uuid, bodies: &[&str]) {
        insert_logs(
            self.stores.clickhouse.database(),
            tenant,
            self.stream(),
            bodies,
        )
        .await;
    }

    /// The normalizer's rows and counts of `plan`'s range, as a pass maps them.
    async fn mapped(&self, plan: &scry_store::PlannedCursor) -> MappedRange {
        let records = self
            .stores
            .clickhouse
            .read_raw(
                RawTable::Logs,
                plan.range(),
                std::slice::from_ref(self.stream()),
                &|_| true,
                usize::MAX,
            )
            .await
            .expect("reads")
            .expect("an unbounded read fits")
            .records;
        let normalizer: Arc<dyn Normalizer> = Arc::<SessionEnds>::clone(&self.normalizer);
        MappedRange::from_records(&[normalizer], None, &records, &PurgeReach::default())
    }

    /// Runs passes of `scan` until it is idle; the number that advanced.
    async fn drain(&self, scan: &Scan) -> usize {
        let mut advanced = 0;
        while scan.pass(&self.stores, &self.heads).await.expect("passes") == Progress::Advanced {
            advanced += 1;
        }
        advanced
    }

    /// The session ends of `tenant` written since the test began, by session id.
    async fn ends(&self, tenant: Uuid) -> Vec<CoreRow> {
        let table = CoreTable::SessionEnd;
        let hi = block_max(&self.stores.clickhouse, SourceTable::Core(table)).await;
        let Ok(range) = BlockRange::new(self.core_before + 1, hi) else {
            return Vec::new();
        };
        let mut rows: Vec<CoreRow> = self
            .stores
            .clickhouse
            .read_core(table, range)
            .await
            .expect("reads")
            .into_iter()
            .filter(|row| *row.header().tenant_id.as_uuid() == tenant)
            .collect();
        rows.sort_by_key(|row| row.header().event_id);
        rows
    }

    /// The normalizer's (`mapped_count`, `duplicate_count`) per counted range, in block order.
    async fn mapped_and_duplicate_counts(&self) -> Vec<(u64, u64)> {
        raw_client()
            .query(
                "SELECT mapped_count, duplicate_count FROM core_pipeline_range \
                 WHERE normalizer = {normalizer:String} ORDER BY block_first",
            )
            .param("normalizer", self.normalizer.id().as_str())
            .fetch_all()
            .await
            .expect("reads")
    }
}

/// The session ids of `rows`, as the numbers the bodies carried.
fn ids(rows: &[CoreRow]) -> Vec<u128> {
    rows.iter()
        .map(|row| u128::from_be_bytes(*row.header().event_id.as_bytes()))
        .collect()
}

#[tokio::test]
#[ignore = "needs the services"]
async fn heads_serve_one_read_until_it_is_older_than_their_max_age() {
    let n = Normalizing::new().await;
    let clickhouse = &n.stores.clickhouse;
    n.insert(Uuid::from_u128(random()), &["1"]).await;
    let max_age = Duration::from_secs(5);
    let heads = CachedHeads::new(max_age, []);
    let first = heads.read(clickhouse, LOGS).await.expect("reads");

    n.insert(Uuid::from_u128(random()), &["2"]).await;
    assert_eq!(heads.read(clickhouse, LOGS).await.expect("reads"), first);
    tokio::time::pause();
    tokio::time::advance(max_age).await;
    tokio::time::resume();
    let read_again = heads.read(clickhouse, LOGS).await.expect("reads");
    assert!(read_again.and_then(|head| head.block_max) > first.and_then(|head| head.block_max));
}

#[tokio::test]
#[ignore = "needs the services"]
async fn heads_prove_a_range_empty_only_for_tracked_streams_without_a_row_in_it() {
    let clickhouse = &stores().await.clickhouse;
    let [ours, other, untracked]: [StreamName; 3] =
        [(); 3].map(|()| format!("test.s{}", hex()).parse().expect("valid stream"));
    let heads = CachedHeads::new(
        Duration::ZERO,
        [&ours, &other].map(|stream| (RawTable::Logs, stream.clone())),
    );

    // A row of ours before the range, read by the first read; the second reads only the blocks
    // after it.
    insert_logs(
        &server_test_database(),
        Uuid::from_u128(random()),
        &ours,
        &["0"],
    )
    .await;
    let before = heads.read(clickhouse, LOGS).await.expect("reads");
    insert_logs(
        &server_test_database(),
        Uuid::from_u128(random()),
        &other,
        &["1"],
    )
    .await;
    insert_logs(
        &server_test_database(),
        Uuid::from_u128(random()),
        &untracked,
        &["2"],
    )
    .await;
    let head = heads
        .read(clickhouse, LOGS)
        .await
        .expect("reads")
        .expect("the table exists");

    let ours_newest: u64 = raw_client()
        .query(
            "SELECT toUInt64(max(_block_number)) FROM raw_otel_logs WHERE stream = {stream:String}",
        )
        .param("stream", ours.as_str())
        .fetch_one()
        .await
        .expect("reads");

    let lo = before.and_then(|head| head.block_max).expect("a row") + 1;
    let range = BlockRange::new(lo, head.block_max.expect("a row")).expect("non-empty");
    let since_ours = BlockRange::new(1, range.hi()).expect("non-empty");
    let from_ours = BlockRange::new(ours_newest, range.hi()).expect("non-empty");
    let past = BlockRange::new(lo, range.hi() + 1).expect("non-empty");
    let [ours, other, untracked] = [&ours, &other, &untracked].map(std::slice::from_ref);
    let is_proven_empty =
        |uuid, range, streams| heads.is_proven_empty(RawTable::Logs, uuid, range, streams);

    assert!(is_proven_empty(head.uuid, range, ours).await);
    assert!(!is_proven_empty(head.uuid, range, other).await);
    assert!(
        !is_proven_empty(head.uuid, since_ours, ours).await,
        "ours before the range"
    );
    assert!(
        !is_proven_empty(head.uuid, from_ours, ours).await,
        "ours in the range's first block"
    );
    assert!(
        !is_proven_empty(head.uuid, range, untracked).await,
        "untracked"
    );
    assert!(
        !is_proven_empty(head.uuid, past, ours).await,
        "past the read"
    );
    assert!(
        !is_proven_empty(Uuid::nil(), range, ours).await,
        "another table"
    );
}

/// A plain client for `database`, created empty.
async fn empty_database(database: &DedicatedDatabase) -> clickhouse::Client {
    let server = server_client();
    server
        .query(&format!("CREATE DATABASE {}", database.as_str()))
        .execute()
        .await
        .expect("creates the database");
    server.with_database(database.as_str())
}

/// A `raw_otel_logs` with only the column the stream blocks are read from.
const CREATE_STREAM_LOGS: &str =
    "CREATE TABLE raw_otel_logs (stream String) ENGINE = MergeTree ORDER BY tuple()";

#[tokio::test]
#[ignore = "needs the services"]
async fn heads_still_read_and_keep_the_earlier_stream_blocks_when_a_read_of_them_fails() {
    let database = DedicatedDatabase::new("heads");
    let client = empty_database(&database).await;
    let clickhouse = &ClickHouse::new(&clickhouse_config(), (*database).clone());
    let stream: StreamName = format!("test.s{}", hex()).parse().expect("valid stream");
    let heads = CachedHeads::new(Duration::ZERO, [(RawTable::Logs, stream.clone())]);
    let read = || async {
        heads
            .read(clickhouse, LOGS)
            .await
            .expect("reads")
            .expect("the table exists")
    };
    client
        .query(CREATE_STREAM_LOGS)
        .execute()
        .await
        .expect("creates");
    client
        .query("INSERT INTO raw_otel_logs VALUES ('other')")
        .execute()
        .await
        .expect("inserts");
    let first = read().await;

    // No `stream` column from here on, so the next stream blocks read fails while its head reads.
    client
        .query("ALTER TABLE raw_otel_logs RENAME COLUMN stream TO body")
        .execute()
        .await
        .expect("renames");
    client
        .query("INSERT INTO raw_otel_logs VALUES ('other')")
        .execute()
        .await
        .expect("inserts");
    let head = read().await;

    let streams = std::slice::from_ref(&stream);
    let first = BlockRange::new(1, first.block_max.expect("a row")).expect("non-empty");
    let since = BlockRange::new(1, head.block_max.expect("a row")).expect("non-empty");
    assert!(
        heads
            .is_proven_empty(RawTable::Logs, head.uuid, first, streams)
            .await,
        "the first read's blocks"
    );
    assert!(
        !heads
            .is_proven_empty(RawTable::Logs, head.uuid, since, streams)
            .await,
        "the failed read's blocks"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn heads_forget_a_recreated_tables_stream_blocks() {
    let database = DedicatedDatabase::new("heads");
    let client = empty_database(&database).await;
    let clickhouse = &ClickHouse::new(&clickhouse_config(), (*database).clone());
    let [ours, other]: [StreamName; 2] =
        [(); 2].map(|()| format!("test.s{}", hex()).parse().expect("valid stream"));
    let heads = CachedHeads::new(
        Duration::ZERO,
        [&ours, &other].map(|stream| (RawTable::Logs, stream.clone())),
    );
    let insert = |stream: &StreamName| {
        client
            .query("INSERT INTO raw_otel_logs SELECT {stream:String}")
            .param("stream", stream.as_str())
            .execute()
    };

    // Ours in the old table's blocks 1 and 2, other in the new table's.
    let create = || client.query(CREATE_STREAM_LOGS).execute();
    create().await.expect("creates");
    for stream in [&ours, &ours] {
        insert(stream).await.expect("inserts");
    }
    heads.read(clickhouse, LOGS).await.expect("reads");
    client
        .query("DROP TABLE raw_otel_logs SYNC")
        .execute()
        .await
        .expect("drops");
    create().await.expect("recreates");
    for stream in [&other, &other] {
        insert(stream).await.expect("inserts");
    }
    let head = heads
        .read(clickhouse, LOGS)
        .await
        .expect("reads")
        .expect("the table exists");

    let range = BlockRange::new(1, head.block_max.expect("a row")).expect("non-empty");
    assert!(
        heads
            .is_proven_empty(
                RawTable::Logs,
                head.uuid,
                range,
                std::slice::from_ref(&ours)
            )
            .await
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn heads_forget_the_stream_blocks_of_a_table_left_with_no_active_part() {
    let database = DedicatedDatabase::new("heads");
    let client = empty_database(&database).await;
    let clickhouse = &ClickHouse::new(&clickhouse_config(), (*database).clone());
    let [ours, other]: [StreamName; 2] =
        [(); 2].map(|()| format!("test.s{}", hex()).parse().expect("valid stream"));
    let heads = CachedHeads::new(
        Duration::ZERO,
        [&ours, &other].map(|stream| (RawTable::Logs, stream.clone())),
    );
    let insert = |stream: &StreamName| {
        client
            .query("INSERT INTO raw_otel_logs SELECT {stream:String}")
            .param("stream", stream.as_str())
            .execute()
    };
    let read = || async {
        heads
            .read(clickhouse, LOGS)
            .await
            .expect("reads")
            .expect("the table exists")
    };

    // Ours in blocks 1 and 2, then a read with no active part under the same uuid, then other.
    client
        .query(CREATE_STREAM_LOGS)
        .execute()
        .await
        .expect("creates");
    for stream in [&ours, &ours] {
        insert(stream).await.expect("inserts");
    }
    let first = read().await;
    client
        .query("TRUNCATE TABLE raw_otel_logs SYNC")
        .execute()
        .await
        .expect("truncates");
    let emptied = read().await;
    assert_eq!(
        (emptied.uuid, emptied.block_max),
        (first.uuid, None),
        "the same table with no active part"
    );
    insert(&other).await.expect("inserts");
    let head = read().await;

    let range = BlockRange::new(1, head.block_max.expect("a row")).expect("non-empty");
    assert!(
        heads
            .is_proven_empty(
                RawTable::Logs,
                head.uuid,
                range,
                std::slice::from_ref(&ours)
            )
            .await
    );
}

// Each core table is partitioned by the month of `ts`, and ClickHouse's default
// `max_partitions_per_insert_block` refuses an insert that touches more than 100 partitions.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_pass_whose_rows_span_more_months_than_the_partition_limit_moves_its_cursor() {
    const MONTHS: u32 = 120;
    let n = Normalizing::new().await;
    let tenant = Uuid::from_u128(random());
    // One log a month; the raw table is partitioned by day, so this insert lifts the limit too.
    raw_client()
        .query(
            "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes, Body) \
             SELECT addMonths(toDateTime64('2000-01-15 00:00:00', 9), number), \
               map('scry.tenant_id', {tenant:String}, 'scry.stream', {stream:String}), \
               toString(number + 1) \
             FROM numbers({months:UInt32}) \
             SETTINGS max_partitions_per_insert_block = 0",
        )
        .param("tenant", tenant.to_string())
        .param("stream", n.stream().as_str())
        .param("months", MONTHS)
        .execute()
        .await
        .expect("inserts logs");

    let hi = block_max(&n.stores.clickhouse, LOGS).await;
    let scan = n.scan(blocks(1000));
    assert!(n.drain(&scan).await > 0, "a pass advances");
    assert_eq!(
        n.ends(tenant).await.len(),
        usize::try_from(MONTHS).expect("fits")
    );
    assert!(
        n.plan(hi).await.is_none(),
        "the cursor is idle past the range"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_pass_killed_between_insert_and_finish_reruns_without_doubling_rows() {
    let n = Normalizing::new().await;
    let tenant = Uuid::from_u128(random());
    n.insert(tenant, &["1", "2"]).await;

    // The killed pass: it plans, inserts every row under the plan's tokens, and never finishes.
    let hi = block_max(&n.stores.clickhouse, LOGS).await;
    let plan = n.plan(hi).await.expect("new blocks");
    for table in n.mapped(&plan).await.tables {
        n.stores
            .clickhouse
            .insert_new_core(table, &plan, &BTreeSet::new())
            .await
            .expect("inserts");
    }
    drop(plan);

    // The next pass reruns the saved plan, reading both records again and writing nothing twice.
    let scan = n.scan(blocks(1000));
    assert_eq!(
        scan.pass(&n.stores, &n.heads).await.expect("passes"),
        Progress::Advanced
    );
    assert_eq!(
        n.normalizer.seen.load(Ordering::Relaxed),
        4,
        "the killed pass and the rerun each read both records"
    );
    n.drain(&scan).await;
    assert_eq!(ids(&n.ends(tenant).await), [1, 2]);
    assert!(
        n.plan(hi).await.is_none(),
        "the cursor is idle past the plan"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_pass_killed_after_its_counts_landed_reruns_without_counting_twice() {
    let n = Normalizing::new().await;
    let tenant = Uuid::from_u128(random());
    n.insert(tenant, &["1", "skip", "garbage"]).await;

    // The killed pass: it inserts its rows and its counts under the plan's tokens, and never
    // finishes.
    let hi = block_max(&n.stores.clickhouse, LOGS).await;
    let plan = n.plan(hi).await.expect("new blocks");
    let MappedRange {
        tables, mut counts, ..
    } = n.mapped(&plan).await;
    let counts = counts
        .remove(n.normalizer.id())
        .expect("the normalizer counted");
    let mut first_writers = BTreeSet::new();
    for rows in tables {
        let table = rows.table();
        let written = n
            .stores
            .clickhouse
            .insert_new_core(rows, &plan, &BTreeSet::new())
            .await
            .expect("inserts");
        first_writers.extend(writers_of(table, written));
    }
    let counts = counts.rows(
        &*n.normalizer,
        None,
        RawTable::Logs,
        &first_writers,
        |key| plan.range_count_id(n.normalizer.id(), key),
    );
    n.stores
        .clickhouse
        .insert_range_counts(counts, &plan, &BTreeSet::new())
        .await
        .expect("inserts");
    drop(plan);

    // The rerun counts the same range under the same token, so its counts are dropped.
    let scan = n.scan(blocks(1000));
    n.drain(&scan).await;
    let stored: Vec<(u64, u64, u64, u64)> = raw_client()
        .query(
            "SELECT mapped_count, duplicate_count, skipped_count_by_rule['skip'], unmapped_count \
             FROM core_pipeline_range WHERE normalizer = {normalizer:String}",
        )
        .param("normalizer", n.normalizer.id().as_str())
        .fetch_all()
        .await
        .expect("reads");
    assert_eq!(stored, [(1, 0, 1, 1)]);
}

// The record's kind declares no fields, so its one field is extra; the agent's re-send of it, in a
// later block, finds that row stored.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_pass_keeps_an_unread_field_once_however_often_its_record_is_sent() {
    let n = Normalizing::new().await;
    let tenant = Uuid::from_u128(random());
    let scan = n.scan(blocks(1000));
    for _ in 0..2 {
        n.insert(tenant, &[r#"{"brand_new":"x"}"#]).await;
        n.drain(&scan).await;
    }
    let stored: Vec<(String, String, String, u64)> = raw_client()
        .query(
            "SELECT record_kind, path, value, value_length FROM core_content_extra_fields \
             WHERE stream = {stream:String}",
        )
        .param("stream", n.stream().as_str())
        .fetch_all()
        .await
        .expect("reads");
    assert_eq!(
        stored,
        [(
            "line".to_owned(),
            "brand_new".to_owned(),
            r#""x""#.to_owned(),
            3
        )]
    );
    let counted: Vec<(u64, u64)> = raw_client()
        .query(
            "SELECT sum(unmapped_count), sum(extra_path_overflow_count) FROM core_pipeline_range \
             WHERE normalizer = {normalizer:String}",
        )
        .param("normalizer", n.normalizer.id().as_str())
        .fetch_all()
        .await
        .expect("reads");
    assert_eq!(counted, [(2, 0)]);
}

// Without a histogram record type, a pass over the table fails before mapping.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_pass_over_a_histogram_table_reads_and_counts_its_streams_points() {
    let stores = stores().await;
    let tenant = Uuid::from_u128(random());
    let id: NormalizerId = format!("test.n{}", hex()).parse().expect("valid id");
    let stream: StreamName = format!("test.s{}", hex()).parse().expect("valid stream");
    let normalizer: Arc<dyn Normalizer> = Arc::new(SessionEnds {
        version: 1,
        inputs: vec![SessionEnds::input(
            id.clone(),
            RawTable::MetricsHistogram,
            stream.clone(),
        )],
        id: id.clone(),
        seen: AtomicUsize::new(0),
    });
    client_on(stores.clickhouse.database())
        .query(
            "INSERT INTO raw_otel_metrics_histogram (ResourceAttributes, MetricName, \
               StartTimeUnix, TimeUnix, Count, Sum, AggregationTemporality) \
             VALUES (map('scry.tenant_id', {tenant:String}, 'scry.stream', {stream:String}), \
               'latency', toDateTime64('2026-01-02 03:04:00', 9), \
               toDateTime64('2026-01-02 03:05:00', 9), 4, 250, 1)",
        )
        .param("tenant", tenant.to_string())
        .param("stream", stream.as_str())
        .execute()
        .await
        .expect("inserts a histogram point");
    let [scan] = normalizer_scans(&normalizer, &broadcast::channel(64).0, blocks(1000))
        .try_into()
        .unwrap_or_else(|_| panic!("one raw table"));
    while scan.pass(&stores, &fresh()).await.expect("passes") == Progress::Advanced {}

    // The fixture maps only a log, so it counts the point it read as unmapped.
    let counted: Vec<(String, u64)> = raw_client()
        .query(
            "SELECT raw_table, unmapped_count FROM core_pipeline_range \
             WHERE normalizer = {normalizer:String}",
        )
        .param("normalizer", id.as_str())
        .fetch_all()
        .await
        .expect("reads");
    assert_eq!(counted, [("raw_otel_metrics_histogram".to_owned(), 1)]);
}

// Without its own range's first writers, the rerun would find its records' rows stored and count
// them as duplicates.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_pass_killed_after_its_rows_landed_counts_them_as_mapped() {
    let n = Normalizing::new().await;
    n.insert(Uuid::from_u128(random()), &["1", "2"]).await;

    // The killed pass: its rows land, and its counts and finish don't.
    let hi = block_max(&n.stores.clickhouse, LOGS).await;
    let plan = n.plan(hi).await.expect("new blocks");
    for table in n.mapped(&plan).await.tables {
        n.stores
            .clickhouse
            .insert_new_core(table, &plan, &BTreeSet::new())
            .await
            .expect("inserts");
    }
    drop(plan);

    n.drain(&n.scan(blocks(1000))).await;
    assert_eq!(n.mapped_and_duplicate_counts().await, [(2, 0)]);
}

// An agent that restarts re-sends what the collector hadn't acknowledged, as new raw rows.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_resent_record_in_a_later_range_counts_as_a_duplicate() {
    let n = Normalizing::new().await;
    let tenant = Uuid::from_u128(random());
    let scan = n.scan(blocks(1000));
    n.insert(tenant, &["1"]).await;
    n.drain(&scan).await;
    n.insert(tenant, &["1"]).await;
    n.drain(&scan).await;
    assert_eq!(n.mapped_and_duplicate_counts().await, [(1, 0), (0, 1)]);
    assert_eq!(ids(&n.ends(tenant).await), [1]);
}

// Both records end session 1, each with a field of its own: the second writes a new extra-field
// row, but its end row is stored, so it repeats a stored fact.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_record_that_repeats_a_stored_fact_with_a_new_extra_field_counts_as_a_duplicate() {
    let n = Normalizing::new().await;
    let tenant = Uuid::from_u128(random());
    let scan = n.scan(blocks(1000));
    for field in ["first", "second"] {
        client_on(n.stores.clickhouse.database())
            .query(
                "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes, LogAttributes, Body) \
                 VALUES (toDateTime64('2026-01-02 03:04:05', 9), \
                   map('scry.tenant_id', {tenant:String}, 'scry.stream', {stream:String}), \
                   map({field:String}, 'x'), '1')",
            )
            .param("tenant", tenant.to_string())
            .param("stream", n.stream().as_str())
            .param("field", field)
            .execute()
            .await
            .expect("inserts a log");
        n.drain(&scan).await;
    }
    assert_eq!(n.mapped_and_duplicate_counts().await, [(1, 0), (0, 1)]);
    let stored: Vec<String> = raw_client()
        .query(
            "SELECT path FROM core_content_extra_fields WHERE stream = {stream:String} \
             ORDER BY path",
        )
        .param("stream", n.stream().as_str())
        .fetch_all()
        .await
        .expect("reads");
    assert_eq!(stored, ["first", "second"]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn each_pass_writes_its_ranges_counts() {
    let n = Normalizing::new().await;
    let tenant = Uuid::from_u128(random());
    let scan = n.scan(blocks(1000));
    n.insert(tenant, &["1", "skip", "garbage"]).await;
    n.drain(&scan).await;
    n.insert(tenant, &["2"]).await;
    n.drain(&scan).await;

    // One row per range that held the normalizer's records, each written by the loop alone.
    let stored: Vec<(u64, u64, u64)> = raw_client()
        .query(
            "SELECT mapped_count, skipped_count_by_rule['skip'], unmapped_count \
             FROM core_pipeline_range WHERE normalizer = {normalizer:String} \
             ORDER BY block_first",
        )
        .param("normalizer", n.normalizer.id().as_str())
        .fetch_all()
        .await
        .expect("reads");
    assert_eq!(stored, [(1, 1, 1), (1, 0, 0)]);
}

// The loop reads its harness's version ranges, and the store a record's version from the
// `service.version` its harness sent: a harness tested on no version counts each record untested.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_pass_counts_the_records_of_a_version_its_harness_was_not_tested_on() {
    let r = Replaying::new("untested-version").await;
    // `EventsHarness` was tested on no version.
    let harness: Arc<dyn Harness> = Arc::new(EventsHarness::new(1));
    client_on(&r.database)
        .query(
            "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes, Body) \
             VALUES (toDateTime64('2026-01-02 03:04:05', 9), \
               map('scry.tenant_id', {tenant:String}, 'scry.stream', {stream:String}, \
                   'service.version', '9.9'), 'a:1:first')",
        )
        .param("tenant", r.tenant.to_string())
        .param("stream", EventsHarness::stream().as_str())
        .execute()
        .await
        .expect("inserts a log");
    r.normalize(&harness).await;

    let stored: Vec<(String, u64)> = client_on(&r.database)
        .query("SELECT harness_version, untested_version_count FROM core_pipeline_range")
        .fetch_all()
        .await
        .expect("reads");
    assert_eq!(stored, [("9.9".to_owned(), 1)]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_pass_counts_a_record_whose_time_clickhouse_cant_store_as_malformed_and_moves_past_it() {
    let n = Normalizing::new().await;
    let tenant = Uuid::from_u128(random());
    let scan = n.scan(blocks(1000));
    n.insert(tenant, &["1", "2@far", "3"]).await;
    n.drain(&scan).await;

    let stored: Vec<(u64, u64)> = raw_client()
        .query(
            "SELECT mapped_count, malformed_count FROM core_pipeline_range \
             WHERE normalizer = {normalizer:String} ORDER BY block_first",
        )
        .param("normalizer", n.normalizer.id().as_str())
        .fetch_all()
        .await
        .expect("reads");
    assert_eq!(stored, [(2, 1)]);
    assert_eq!(ids(&n.ends(tenant).await), [1, 3]);
}

// Six rows of about 450 kB each are three inserts' chunks of one table and one monthly partition,
// so a chunk that reused another's token would be dropped as its duplicate.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_pass_rerun_after_some_chunks_landed_writes_every_other_row_once() {
    let n = Normalizing::new().await;
    let tenant = Uuid::from_u128(random());
    let bodies: Vec<String> = (1..=6).map(|id| format!("{id}+450000")).collect();
    n.insert(
        tenant,
        &bodies.iter().map(String::as_str).collect::<Vec<_>>(),
    )
    .await;

    // The failed pass: it plans and lands the first chunk of the table, and never finishes.
    let hi = block_max(&n.stores.clickhouse, LOGS).await;
    let plan = n.plan(hi).await.expect("new blocks");
    let [table] = <[TableRows; 1]>::try_from(n.mapped(&plan).await.tables).expect("one table");
    assert_eq!(
        n.stores
            .clickhouse
            .insert_new_core_partly(table, &plan, &BTreeSet::new(), 1)
            .await
            .expect("inserts")
            .row_count,
        2,
        "two rows fill the first chunk"
    );
    drop(plan);

    // The rerun of the saved plan lands the other chunks, each under its own token.
    let scan = n.scan(blocks(1000));
    n.drain(&scan).await;
    assert_eq!(ids(&n.ends(tenant).await), [1, 2, 3, 4, 5, 6]);
    assert!(
        n.plan(hi).await.is_none(),
        "the cursor is idle past the plan"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_scan_can_read_the_session_fixture_in_its_block_range() {
    // The scan decodes every row before filtering by tenant. Seed the other test's rows
    // inside the range so the read covers them even when tests run one at a time.
    let n = Normalizing::new().await;
    let (_database, linking) = Linking::isolated().await;
    let app = app(site_tenant()).await;
    let fixture = crate::api::sessions::tests::stored::seed(&app).await;
    let child = fixture.child.parse().expect("session id");
    let rows = n.ends(*site_tenant().as_uuid()).await;
    assert!(
        rows.iter()
            .any(|row| matches!(row, CoreRow::SessionEnd(end) if end.session_id == child))
    );
    // The API's partial session rows must stay out of the linker's full-row scan.
    linking.enqueue(&settle_at_once()).await;
    assert_eq!(linking.queued().await, 0);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_pass_over_a_range_without_its_streams_finishes_unread_and_the_next_misses_no_row() {
    let n = Normalizing::new().await;
    let scan = n.scan(blocks(1000));
    let tenant = Uuid::from_u128(random());
    let other: StreamName = format!("test.s{}", hex()).parse().expect("valid stream");
    n.insert(tenant, &["1"]).await;
    n.drain(&scan).await;

    // Heads held from one read, so a pass on an unreachable ClickHouse succeeds only by skipping
    // the raw read.
    let unreachable = Stores {
        clickhouse: ClickHouse::new(
            &ClickHouseConfig {
                url: "http://127.0.0.1:1".to_owned(),
                ..clickhouse_config()
            },
            server_test_database(),
        ),
        postgres: stores().await.postgres,
    };
    let held = async || {
        insert_logs(
            &server_test_database(),
            Uuid::from_u128(random()),
            &other,
            &["x"],
        )
        .await;
        let heads = n.tracking(Duration::MAX);
        let head = heads
            .read(&n.stores.clickhouse, LOGS)
            .await
            .expect("reads")
            .expect("the table exists");
        (heads, head.block_max.expect("a row"))
    };

    // A new plan over another stream's block finishes without a read.
    let (heads, _) = held().await;
    assert_eq!(
        scan.pass(&unreachable, &heads)
            .await
            .expect("skips the read"),
        Progress::Advanced
    );
    assert_eq!(
        scan.pass(&unreachable, &heads).await.expect("passes"),
        Progress::Idle,
        "the cursor is at the held head"
    );

    // So does the rerun of a saved plan, left by a pass killed after planning.
    let (heads, hi) = held().await;
    drop(n.plan(hi).await.expect("new blocks"));
    assert_eq!(
        scan.pass(&unreachable, &heads)
            .await
            .expect("skips the read"),
        Progress::Advanced
    );
    assert!(n.plan(hi).await.is_none(), "the saved plan finished");

    // A range with our row before another stream's block still reads it.
    n.insert(tenant, &["2"]).await;
    insert_logs(
        &server_test_database(),
        Uuid::from_u128(random()),
        &other,
        &["x"],
    )
    .await;
    n.drain(&scan).await;
    assert_eq!(ids(&n.ends(tenant).await), [1, 2]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn two_loops_on_one_cursor_write_each_row_once() {
    let n = Normalizing::new().await;
    let tenant = Uuid::from_u128(random());
    n.insert(tenant, &["1", "2"]).await;
    n.insert(tenant, &["3"]).await;

    let cap = blocks(1000);
    let (a, b) = (n.scan(cap), n.scan(cap));
    let (ran_a, ran_b) = tokio::join!(a.pass(&n.stores, &n.heads), b.pass(&n.stores, &n.heads));
    ran_a.expect("passes");
    ran_b.expect("passes");
    n.drain(&a).await;

    assert_eq!(ids(&n.ends(tenant).await), [1, 2, 3]);
    assert_eq!(
        n.normalizer.seen.load(Ordering::Relaxed),
        3,
        "each record read once"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_same_records_in_another_order_write_the_same_rows() {
    let n = Normalizing::new().await;
    let (first, second) = (Uuid::from_u128(random()), Uuid::from_u128(random()));
    n.insert(first, &["1", "2"]).await;
    n.insert(second, &["3", "3"]).await;
    n.insert(first, &["3", "1"]).await;
    n.insert(second, &["2", "1", "2"]).await;
    n.drain(&n.scan(blocks(1000))).await;

    // Rows differ only in their tenant and where their record sat.
    let content = |rows: Vec<CoreRow>| -> Vec<CoreRow> {
        rows.into_iter()
            .map(|row| {
                let CoreRow::SessionEnd(mut end) = row else {
                    panic!("only session ends");
                };
                end.header.tenant_id = TenantId::from_uuid(Uuid::nil());
                end.header.raw_ref = RawRef {
                    table: RawTable::Logs,
                    block: 0,
                    offset: 0,
                };
                CoreRow::SessionEnd(end)
            })
            .collect()
    };
    let (first, second) = (n.ends(first).await, n.ends(second).await);
    assert_eq!(ids(&first), [1, 2, 3]);
    assert_eq!(content(first), content(second));
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_backlog_longer_than_the_cap_is_read_in_capped_passes_once() {
    let n = Normalizing::new().await;
    let tenant = Uuid::from_u128(random());
    for body in ["1", "2", "3", "4", "5"] {
        n.insert(tenant, &[body]).await;
    }
    let hi = block_max(&n.stores.clickhouse, LOGS).await;
    let mut progress = n.live.subscribe();

    let cap = blocks(2);
    let passes = n.drain(&n.scan(cap)).await;

    // Each pass moved the cursor on by at most the cap, from where it started to the end.
    let mut done = vec![n.start];
    while let Ok(LiveEvent::NormalizerProgress(event)) = progress.try_recv() {
        done.push(event.done_hi);
    }
    assert_eq!(done.len(), passes + 1);
    assert!(
        passes >= 3,
        "five blocks under a cap of two take three passes or more"
    );
    for step in done.windows(2) {
        assert!(
            (1..=cap.get()).contains(&(step[1] - step[0])),
            "steps of one to two blocks: {done:?}"
        );
    }
    assert!(done.last().is_some_and(|&last| last >= hi));
    assert_eq!(ids(&n.ends(tenant).await), [1, 2, 3, 4, 5]);
    assert_eq!(
        n.normalizer.seen.load(Ordering::Relaxed),
        5,
        "each record read once"
    );
}

/// The blocks `database`'s `raw_otel_logs` holds rows in. Not its highest block number, since a
/// mutation takes a number of its own.
async fn logs_blocks(database: &DatabaseName) -> u64 {
    client_on(database)
        .query("SELECT uniqExact(_block_number) FROM raw_otel_logs")
        .fetch_one()
        .await
        .expect("counts the blocks")
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_backlog_of_small_blocks_drains_in_far_fewer_passes_than_blocks() {
    // Databases of their own, so no other test's blocks join the backlog.
    let database = DedicatedDatabase::new("small-blocks");
    let n = Normalizing::with_stores(stores_on((*database).clone()).await).await;
    let tenant = Uuid::from_u128(random());
    let bodies: Vec<String> = (1..=40).map(|body| body.to_string()).collect();
    for body in &bodies {
        insert_logs(&database, tenant, n.stream(), &[body]).await;
    }
    assert_eq!(logs_blocks(&database).await, 40);

    // 40 small blocks hold far less than the read budget, so the default cap reads them at once.
    let passes = n
        .drain(&n.scan(ServerConfig::default().pass_blocks_max))
        .await;
    assert_eq!(passes, 1, "40 small blocks fit one read");
    assert_eq!(
        ids(&n.ends(tenant).await),
        (1..=40_u128).collect::<Vec<_>>()
    );
    assert_eq!(
        n.normalizer.seen.load(Ordering::Relaxed),
        40,
        "each record read once"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_backlog_of_the_largest_blocks_drains_under_the_default_cap_within_the_read_budget() {
    // Databases of its own, so the query log's reads of them are this test's.
    let database = DedicatedDatabase::new("budget");
    let n = Normalizing::with_stores(stores_on((*database).clone()).await).await;
    // 24 blocks as large as an async-insert flush makes them: just under its 10 MiB threshold in
    // 104 rows of 100 KB, then one 8,000,000-byte record, just under the collector's 8 MiB limit,
    // 17.5 MiB each.
    let (blocks, rows_per_block) = (24, 105);
    client_on(&database)
        .query(
            "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes, Body) \
             SELECT toDateTime64('2026-01-02 03:04:05', 9), \
               map('scry.tenant_id', {tenant:String}, 'scry.stream', {stream:String}), \
               concat(toString(number), \
                 repeat('xxxxxxxx', if(number % {rows:UInt64} = {rows:UInt64} - 1, 1000000, 12500))) \
             FROM numbers({total:UInt64})",
        )
        .with_setting("max_insert_block_size", rows_per_block.to_string())
        .with_setting("max_block_size", rows_per_block.to_string())
        .with_setting("min_insert_block_size_rows", "0")
        .with_setting("min_insert_block_size_bytes", "0")
        .param("tenant", Uuid::from_u128(random()).to_string())
        .param("stream", n.stream().as_str())
        .param("rows", rows_per_block)
        .param("total", blocks * rows_per_block)
        .execute()
        .await
        .expect("inserts the backlog");
    assert_eq!(logs_blocks(&database).await, blocks);
    // The cursor starts just before the backlog, so the first pass's range is the 24 blocks alone.
    let first_block: u64 = client_on(&database)
        .query("SELECT min(_block_number) FROM raw_otel_logs")
        .fetch_one()
        .await
        .expect("reads the first block");
    let n = n.starting_at(first_block - 1).await;

    let cap = ServerConfig::default().pass_blocks_max;
    let passes = n.drain(&n.scan(cap)).await;

    // A read within the read budget of the largest blocks stays under 256 MiB, and so does one
    // that gives up past it.
    let client = client_on(&database);
    let (reads, peak): (u64, u64) = query_log(
        &client,
        OwnQueries::InDatabase(&database),
        "count(), max(memory_usage)",
        "type != 'QueryStart' \
         AND query LIKE 'SELECT _block_number AS block, _block_offset AS offset%'",
    )
    .await
    .fetch_one()
    .await
    .expect("reads the query log");
    assert!(peak < 256 << 20, "a read held {} MiB", peak >> 20);
    // The first pass gives up on 24 blocks and then on 12, both past the budget, before 6 fit.
    // A read that gave up ends as failed when ClickHouse writes to the connection the store
    // dropped, or as finished when it had already sent its whole answer, so every end counts.
    assert_eq!(
        usize::try_from(reads).expect("fits"),
        passes + 2,
        "one read per pass and the two that gave up"
    );
    assert!(
        passes >= 4,
        "24 blocks of 17.5 MiB under a budget of 128 MiB take four passes or more"
    );
    assert_eq!(
        u64::try_from(n.normalizer.seen.load(Ordering::Relaxed)).expect("fits"),
        blocks * rows_per_block,
        "each record read once"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_failed_pass_names_the_step_that_failed() {
    let n = Normalizing::new().await;
    let unreachable = ClickHouseConfig {
        url: "http://127.0.0.1:1".to_owned(),
        ..clickhouse_config()
    };
    let Stores { postgres, .. } = stores().await;
    let stores = Stores {
        clickhouse: ClickHouse::new(&unreachable, server_test_database()),
        postgres,
    };
    let failed = n
        .scan(blocks(1000))
        .pass(&stores, &n.heads)
        .await
        .expect_err("ClickHouse is unreachable");
    assert_eq!(failed.to_string(), "cannot read the source tables' heads");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_failed_startup_names_the_step_that_failed() {
    let unreachable = ClickHouseConfig {
        url: "http://127.0.0.1:1".to_owned(),
        ..clickhouse_config()
    };
    let Stores { postgres, .. } = stores().await;
    let stores = Stores {
        clickhouse: ClickHouse::new(&unreachable, server_test_database()),
        postgres,
    };
    let failed = link::prepare(&stores, &[], &[])
        .await
        .expect_err("ClickHouse is unreachable");
    assert!(matches!(failed, ServerError::LinkerVersions(_)));
    assert_eq!(
        failed.to_string(),
        "cannot read the linker versions in core_link"
    );
}

/// One linker of a harness of its own, and one tenant.
struct Linking {
    stores: Arc<Stores>,
    origin: RowOrigin,
    consumer: Arc<LinkConsumer>,
    linker: LinkerId,
    live: Vec<LinkCursor>,
}

impl Linking {
    /// A linker of a harness of its own on `stores`, with no cursors opened yet.
    fn with_stores(stores: Stores) -> Self {
        let harness: HarnessKind = format!("t{}", hex()).parse().expect("valid kind");
        let linker: LinkerId = format!("test.l{}", hex()).parse().expect("valid id");
        let consumer = Arc::new(LinkConsumer::Linker {
            linker: Arc::new(SessionLinker {
                id: linker.clone(),
                related: Related::SessionAncestors,
            }),
            owner: ExtId::from(&harness),
        });
        // The backfill cursors would only reread other tests' history.
        let live = LinkCursor::for_consumer(&consumer)
            .filter(|cursor| cursor.key().pass() == CursorPass::Live)
            .collect();
        Self {
            stores: Arc::new(stores),
            origin: RowOrigin {
                tenant_id: TenantId::from_uuid(Uuid::from_u128(random())),
                harness,
                ts: later(),
            },
            consumer,
            linker,
            live,
        }
    }

    /// The linker decodes every session before checking its harness. Other tests insert
    /// just the columns their queries need, so give this scan its own tables.
    async fn isolated() -> (DedicatedDatabase, Self) {
        let database = DedicatedDatabase::new("session-linker");
        let linking = Self::on(stores_on((*database).clone()).await).await;
        (database, linking)
    }

    /// A linker on `stores`, its cursor pairs opened past every block.
    async fn on(stores: Stores) -> Self {
        let linking = Self::with_stores(stores);
        let Stores {
            clickhouse,
            postgres,
        } = &*linking.stores;
        for table in [CoreTable::Session, CoreTable::SessionEnd] {
            let source = SourceTable::Core(table);
            let uuid = head(clickhouse, source).await.uuid;
            let hi = block_max(&linking.stores.clickhouse, source).await;
            postgres
                .open_linker_cursors(
                    &linking.linker,
                    1,
                    table,
                    head_up_to(uuid, hi),
                    BackfillStart::TableStart,
                )
                .await
                .expect("opens");
        }
        linking
    }

    /// The keys of both cursors over each table the linker reads, as a server running it holds.
    fn running(&self) -> Vec<CursorKey> {
        LinkCursor::for_consumer(&self.consumer)
            .map(|cursor| cursor.key().clone())
            .collect()
    }

    /// The linker's `pass` cursor over `table`.
    fn cursor(&self, table: CoreTable, pass: CursorPass) -> LinkCursor {
        LinkCursor::for_consumer(&self.consumer)
            .find(|cursor| {
                cursor.key().table() == SourceTable::Core(table) && cursor.key().pass() == pass
            })
            .expect("the linker reads the table")
    }

    /// Opens the cursors through the server's startup, the only linker it runs.
    async fn start(&self) {
        link::prepare(&self.stores, &[Arc::clone(&self.consumer)], &self.running())
            .await
            .expect("starts");
    }

    /// Writes `rows` through the normalize path, each table under a cursor of its own.
    async fn write(&self, rows: Vec<CoreRow>) {
        let Stores {
            clickhouse,
            postgres,
        } = &*self.stores;
        let uuid = head(clickhouse, LOGS).await.uuid;
        for table in TableRows::group(rows) {
            let plan = plan_cursor(postgres, scan_key(), uuid, 1).await;
            clickhouse
                .insert_new_core(table, &plan, &BTreeSet::new())
                .await
                .expect("inserts");
            plan.finish()
                .await
                .expect("finishes")
                .release()
                .await
                .expect("releases");
        }
    }

    /// Queues the units of every new row.
    async fn enqueue(&self, config: &ServerConfig) {
        for cursor in &self.live {
            while cursor
                .pass(&self.stores, &fresh(), config)
                .await
                .expect("passes")
                == Progress::Advanced
            {}
        }
    }

    /// Queues the units of every new row, then settles what is due under `config`.
    async fn link(&self, config: &ServerConfig) {
        self.enqueue(config).await;
        self.consumer
            .settle(&self.stores, config)
            .await
            .expect("settles");
    }

    /// The entries queued for the linker, settled or not.
    async fn fetch_queued_entries(&self) -> Vec<QueueEntry> {
        queue(&self.stores.postgres, &self.linker, self.consumer.version()).await
    }

    async fn queued(&self) -> usize {
        self.fetch_queued_entries().await.len()
    }

    /// The `unit_version` of each batch of `unit`, lowest first.
    async fn batches(&self, unit: SessionId) -> Vec<u64> {
        client_on(self.stores.clickhouse.database())
            .query(
                "SELECT unit_version FROM core_link WHERE tenant_id = {tenant:UUID} \
                 AND linker = {linker:String} AND unit = unhex({unit:String}) AND kind = 'batch' \
                 ORDER BY unit_version",
            )
            .param("tenant", self.origin.tenant_id.to_string())
            .param("linker", self.linker.as_str())
            .param("unit", unit.to_string())
            .fetch_all()
            .await
            .expect("reads core_link")
    }
}

/// A writer that appends to a buffer the test reads afterwards.
#[derive(Clone, Default)]
pub(crate) struct Captured(pub(crate) Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .expect("no writer panicked")
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The API's state on this worktree's test databases, running no cursors, as `tenant`.
pub(crate) async fn app(tenant: TenantId) -> Arc<App> {
    app_on(Arc::new(stores().await), tenant)
}

/// The API's state on `database`, migrated with `tenant` as its readers' tenant, running no
/// cursors, as `tenant`: a feature's queries read that tenant's rows.
pub(crate) async fn app_reading(database: DatabaseName, tenant: TenantId) -> Arc<App> {
    let TestStores {
        clickhouse,
        postgres,
    } = TestStores::migrated_reading(database, &migration_sets(), tenant).await;
    app_on(
        Arc::new(Stores {
            clickhouse,
            postgres,
        }),
        tenant,
    )
}

/// The id of the `scry.tokens` metric.
pub(crate) fn tokens_id() -> MetricId {
    "scry.tokens".parse().expect("a valid id")
}

/// The API's state on `stores`, running no cursors, as `tenant`.
fn app_on(stores: Arc<Stores>, tenant: TenantId) -> Arc<App> {
    app_with(
        stores,
        tenant,
        crate::features::registry().expect("valid definitions"),
    )
}

/// Replaces the local agent's snapshot with the sessions a test observes.
pub(crate) fn set_states(app: &mut Arc<App>, sessions: &[(&str, scry_schema::SessionState)]) {
    let table = state_table(sessions);
    Arc::get_mut(app).unwrap().states.tables = watch::Sender::new(Arc::new(table)).subscribe();
}

/// The sessions in one pass of a test agent.
pub(crate) fn state_table(
    sessions: &[(&str, scry_schema::SessionState)],
) -> scry_agent::StateTable {
    scry_agent::StateTable {
        number: 1,
        sessions: sessions
            .iter()
            .map(|(id, state)| {
                let id = id.parse().expect("session id");
                (
                    id,
                    scry_agent::LiveSession {
                        wait_id: None,
                        wait_detail: None,
                        harness: scry_schema::HarnessKind::ClaudeCode,
                        native_id: "session".parse().unwrap(),
                        root: id,
                        state: state.clone(),
                    },
                )
            })
            .collect(),
    }
}

/// The API's state on `stores`, running no cursors, as `tenant`, with `registry`.
pub(crate) fn app_with(stores: Arc<Stores>, tenant: TenantId, registry: Registry) -> Arc<App> {
    Arc::new(App {
        counters: crate::counter::Counters::new(vec![tenant]),
        usage_reads: Arc::new(Semaphore::new(2)),
        shutdown: tokio_util::sync::CancellationToken::new(),
        notify_waits: tokio::sync::Notify::new(),
        serve: crate::notifications::Serve::new(None),
        stores,
        tenants: Arc::new(SingleTenant::new(tenant)),
        registry,
        time_zones: Arc::new(time_zones(&["UTC", "America/Los_Angeles"])),
        running: Arc::from([]),
        settle_loops: Box::new([]),
        normalizer_inputs: Box::new([]),
        failures: Arc::default(),
        freshness: Freshness::default(),
        live: live::record(broadcast::channel(1).1, 1).0,
        states: crate::states::LocalStates {
            tenant,
            tables: watch::Sender::default().subscribe(),
            agent: Arc::default(),
        },
        open_feeds: watch::Sender::default(),
        unread_paths: UnreadPaths::default(),
        harnesses: Vec::new().into(),
        connectors: Vec::new().into(),
        owners: Box::new([]),
        host: host(),
        build: None,
        expiry: None,
        deletions: Arc::default(),
        pending_reprice: PendingReprice::default(),
        backtests: Semaphore::new(1),
        activity: crate::api::sessions::activity::Reads::default(),
        status_line: crate::api::status_line::Shared::default(),
    })
}

/// The count of open live feeds with one open, at whose pace the loops run fastest.
fn open_feed() -> watch::Receiver<usize> {
    watch::Sender::new(1).subscribe()
}

/// A host with no folders, nothing on `PATH` and the default agent ports.
pub(crate) fn host() -> HostContext {
    HostContext {
        roots: Roots::new(PathBuf::new(), |_| None, None),
        search_path: Box::new([]),
        scry_binary: PathBuf::from("/usr/local/bin/scry"),
        otlp_http_port: 4318,
        hook_port: 4319,
    }
}

/// Settles every queued unit at once.
fn settle_at_once() -> ServerConfig {
    ServerConfig {
        idle: Duration::ZERO,
        call_lines_idle: Duration::ZERO,
        session_facts_idle: Duration::ZERO,
        session_steps_idle: Duration::ZERO,
        ..ServerConfig::default()
    }
}

// A quota sample that arrives after a session's calls were stored can change their billing kind,
// so it queues the sessions with a call on its account from the account's sample before its
// previous one, or a day before it when, as here, only the previous one lies in that day, to a
// day after it, and no other: a stored line, or an OTel facet whose session's lines aren't in
// yet, with the session of the facet's call when that is another. Its own database, so the cursor
// it opens past the previous sample is never one an earlier run left behind it.
#[tokio::test]
#[ignore = "needs the services"]
#[expect(
    clippy::too_many_lines,
    reason = "one session per edge of the sample's window"
)]
async fn a_quota_sample_queues_the_sessions_whose_calls_it_can_bill() {
    let database = DedicatedDatabase::new("quota-sample");
    let l = Linking::with_stores(stores_on((*database).clone()).await);
    let client = client_on(&database);
    let Stores {
        clickhouse,
        postgres,
    } = &*l.stores;
    let version = scry_query::CALL_LINES_VERSION;
    let samples = SourceTable::Core(CoreTable::QuotaSample);

    // The account's previous sample, 20 minutes before the new one, written before the cursor
    // opens, so only the new sample queues sessions.
    let tenant = l.origin.tenant_id;
    let fetched = later();
    let previous = fetched - chrono::TimeDelta::minutes(20);
    let nanos = |ts: DateTime<Utc>| ts.timestamp_nanos_opt().expect("in range");
    client
        .query(&format!(
            "INSERT INTO core_quota_sample (tenant_id, ts, stream, harness, account, window, \
             fetched_at) VALUES ('{tenant}', fromUnixTimestamp64Nano({at}, 'UTC'), \
             '{harness}.transcript', '{harness}', 'acct-a', 'five_hour', \
             fromUnixTimestamp64Nano({at}, 'UTC'))",
            harness = l.origin.harness,
            at = nanos(previous),
        ))
        .execute()
        .await
        .expect("writes the previous sample");
    let (uuid, hi) = (
        head(clickhouse, samples).await.uuid,
        block_max(clickhouse, samples).await,
    );
    postgres
        .open_linker_cursors(
            &CALL_LINES_ID,
            version,
            CoreTable::QuotaSample,
            head_up_to(uuid, hi),
            BackfillStart::TableStart,
        )
        .await
        .expect("opens");

    let session = || SessionId::from_bytes(random().to_be_bytes());
    let (recent, previous_edge, before_previous, previous_day) =
        (session(), session(), session(), session());
    let (next_day, unstored, too_early, too_late, other_account) =
        (session(), session(), session(), session(), session());
    let (facet_elsewhere, call_elsewhere) = (session(), session());
    let (between_samples, much_later) = (session(), session());
    let line = |session: SessionId, account: &str, ts: DateTime<Utc>| {
        format!(
            "('{tenant}', unhex('{session}'), unhex('{:032x}'), 1, 1, 1, \
              fromUnixTimestamp64Nano({}, 'UTC'), '{}', '{account}')",
            random(),
            nanos(ts),
            l.origin.harness,
        )
    };
    client
        .query(&format!(
            "INSERT INTO core_llm_call_line (tenant_id, session_id, llm_call_id, line, \
             linker_version, generation, ts, harness, account) VALUES {}",
            [
                line(recent, "acct-a", fetched - chrono::TimeDelta::minutes(5)),
                line(previous_edge, "acct-a", previous),
                line(next_day, "acct-a", fetched + chrono::TimeDelta::days(1)),
                line(
                    before_previous,
                    "acct-a",
                    fetched - chrono::TimeDelta::minutes(30)
                ),
                line(previous_day, "acct-a", fetched - chrono::TimeDelta::days(1)),
                line(
                    too_early,
                    "acct-a",
                    fetched - chrono::TimeDelta::days(1) - chrono::TimeDelta::seconds(1)
                ),
                line(
                    too_late,
                    "acct-a",
                    fetched + chrono::TimeDelta::days(1) + chrono::TimeDelta::seconds(1)
                ),
                line(
                    other_account,
                    "acct-b",
                    fetched - chrono::TimeDelta::minutes(5)
                ),
                line(
                    between_samples,
                    "acct-a",
                    fetched + chrono::TimeDelta::days(5)
                ),
                line(much_later, "acct-a", fetched + chrono::TimeDelta::days(10)),
            ]
            .join(", "),
        ))
        .execute()
        .await
        .expect("stores the lines");
    let facet = |session: SessionId, call: u128| {
        format!(
            "('{tenant}', unhex('{call:032x}'), fromUnixTimestamp64Nano({}, 'UTC'), '{}.otel', \
              unhex('{session}'), 'acct-a')",
            nanos(fetched - chrono::TimeDelta::minutes(5)),
            l.origin.harness,
        )
    };
    let call = random();
    client
        .query(&format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, account) \
             VALUES {}, {}",
            facet(unstored, random()),
            facet(facet_elsewhere, call),
        ))
        .execute()
        .await
        .expect("writes the facets");
    client
        .query(&format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id) \
             VALUES ('{tenant}', unhex('{call:032x}'), fromUnixTimestamp64Nano({}, 'UTC'), '{}', \
             unhex('{call_elsewhere}'))",
            nanos(fetched - chrono::TimeDelta::minutes(5)),
            l.origin.harness,
        ))
        .execute()
        .await
        .expect("writes the facet's call");
    let sample = |fetched_at| {
        CoreRow::QuotaSample(Box::new(scry_schema::QuotaSampleRow {
            header: l.origin.header(EventId::from_bytes(random().to_be_bytes())),
            harness: l.origin.harness.clone(),
            session_id: None,
            account: Some("acct-a".into()),
            window: "five_hour".parse().expect("a valid window"),
            window_minutes: None,
            used_basis_points: Some(100),
            resets_at: None,
            fetched_at,
            source: scry_schema::QuotaSource::UsageRequest,
            claude_code_extra_usage_used_cents: None,
            claude_code_extra_usage_is_enabled: None,
            claude_code_extra_usage_disabled_reason: None,
            claude_code_extra_usage_is_spend_limit_reached: None,
            claude_code_extra_usage_is_user_disabled: None,
            claude_code_extra_usage_monthly_limit_cents: None,
            claude_code_extra_usage_currency: None,
            codex_is_ordinary_usage_allowed: None,
            codex_has_credits: None,
            codex_plan_type: None,
        }))
    };
    // The second is far past the first's reach, so the calls between the two queue nothing.
    l.write(vec![
        sample(fetched),
        sample(fetched + chrono::TimeDelta::days(10)),
    ])
    .await;

    let call_lines = Arc::new(LinkConsumer::call_lines());
    let cursor = LinkCursor::for_consumer(&call_lines)
        .find(|cursor| cursor.key().table() == samples && cursor.key().pass() == CursorPass::Live)
        .expect("the consumer reads the quota samples");
    while cursor
        .pass(&l.stores, &fresh(), &settle_at_once())
        .await
        .expect("passes")
        == Progress::Advanced
    {}
    let queued: BTreeSet<Unit> = call_lines_queue(postgres)
        .await
        .into_iter()
        .filter(|entry| entry.tenant_id() == tenant)
        .map(|entry| entry.unit())
        .collect();
    assert_eq!(
        queued,
        [
            recent,
            previous_edge,
            before_previous,
            previous_day,
            next_day,
            unstored,
            facet_elsewhere,
            call_elsewhere,
            much_later
        ]
        .map(Unit::Session)
        .into(),
    );
}

// A Claude Code call and its OTel facet share an id but can name different sessions, and a facet
// counts as a call only while its call is missing, so a call that lands queues its facet's
// session's call lines too. Its own database, so the cursor over the calls reads no other test's
// rows.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_call_queues_the_call_lines_of_its_facets_session() {
    let database = DedicatedDatabase::new("call-facet-session");
    let l = Linking::with_stores(stores_on((*database).clone()).await);
    let Stores {
        clickhouse,
        postgres,
    } = &*l.stores;
    let version = scry_query::CALL_LINES_VERSION;
    let tenant = l.origin.tenant_id;
    let (facet_session, call_session) = (
        SessionId::from_bytes(random().to_be_bytes()),
        SessionId::from_bytes(random().to_be_bytes()),
    );
    let call = EventId::from_bytes(random().to_be_bytes());

    // The facet is in before the consumer's cursor over the calls opens.
    client_on(&database)
        .query(&format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id) \
             VALUES ('{tenant}', unhex('{call}'), now64(9), '{}.otel', unhex('{facet_session}'))",
            l.origin.harness,
        ))
        .execute()
        .await
        .expect("writes the facet");
    let calls = SourceTable::Core(CoreTable::LlmCall);
    let (uuid, hi) = (
        head(clickhouse, calls).await.uuid,
        block_max(clickhouse, calls).await,
    );
    postgres
        .open_linker_cursors(
            &CALL_LINES_ID,
            version,
            CoreTable::LlmCall,
            head_up_to(uuid, hi),
            BackfillStart::TableStart,
        )
        .await
        .expect("opens");
    l.write(vec![l.origin.llm_call(
        call,
        call_session,
        None,
        scry_schema::TokenBuckets {
            output: Some(1),
            ..scry_schema::TokenBuckets::default()
        },
    )])
    .await;

    let call_lines = Arc::new(LinkConsumer::call_lines());
    let cursor = LinkCursor::for_consumer(&call_lines)
        .find(|cursor| cursor.key().table() == calls && cursor.key().pass() == CursorPass::Live)
        .expect("the consumer reads the calls");
    while cursor
        .pass(&l.stores, &fresh(), &settle_at_once())
        .await
        .expect("passes")
        == Progress::Advanced
    {}
    let queued: BTreeSet<Unit> = call_lines_queue(postgres)
        .await
        .into_iter()
        .filter(|entry| entry.tenant_id() == tenant)
        .map(|entry| entry.unit())
        .collect();
    assert_eq!(
        queued,
        [facet_session, call_session].map(Unit::Session).into()
    );
}

// The mirror of the case above: a facet that lands after its call, in another session, queues the
// call's session's call lines too, since the facet supplies the call's account. Its own database,
// so the cursor over the facets reads no other test's rows.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_facet_queues_the_call_lines_of_its_calls_session() {
    let database = DedicatedDatabase::new("facet-call-session");
    let l = Linking::with_stores(stores_on((*database).clone()).await);
    let Stores {
        clickhouse,
        postgres,
    } = &*l.stores;
    let version = scry_query::CALL_LINES_VERSION;
    let tenant = l.origin.tenant_id;
    let (facet_session, call_session) = (
        SessionId::from_bytes(random().to_be_bytes()),
        SessionId::from_bytes(random().to_be_bytes()),
    );
    let call = random();

    // The call is in before the consumer's cursor over the facets opens.
    client_on(&database)
        .query(&format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id) \
             VALUES ('{tenant}', unhex('{call:032x}'), now64(9), '{}', unhex('{call_session}'))",
            l.origin.harness,
        ))
        .execute()
        .await
        .expect("writes the call");
    let facets = SourceTable::Core(CoreTable::LlmCallOtel);
    let (uuid, hi) = (
        head(clickhouse, facets).await.uuid,
        block_max(clickhouse, facets).await,
    );
    postgres
        .open_linker_cursors(
            &CALL_LINES_ID,
            version,
            CoreTable::LlmCallOtel,
            head_up_to(uuid, hi),
            BackfillStart::TableStart,
        )
        .await
        .expect("opens");
    l.write(vec![CoreRow::LlmCallOtel(Box::new(
        scry_schema::LlmCallOtelRow {
            header: l.origin.header(EventId::from_bytes(call.to_be_bytes())),
            session_id: facet_session,
            turn_id: None,
            duration_ms: None,
            ttft_ms: None,
            http_status: None,
            requested_model: None,
            reasoning_effort: None,
            output_reasoning: None,
            cost_reported_nano_usd: None,
            service_tier: None,
            requested_speed: None,
            account: Some("acct-a".into()),
            user_email: None,
            claude_code_organization_id: None,
            claude_code_user_id: None,
            person: None,
            claude_code_attribution: scry_schema::ClaudeCodeAttribution::default(),
            check: scry_schema::TokenCheck::default(),
        },
    ))])
    .await;

    let call_lines = Arc::new(LinkConsumer::call_lines());
    let cursor = LinkCursor::for_consumer(&call_lines)
        .find(|cursor| cursor.key().table() == facets && cursor.key().pass() == CursorPass::Live)
        .expect("the consumer reads the facets");
    while cursor
        .pass(&l.stores, &fresh(), &settle_at_once())
        .await
        .expect("passes")
        == Progress::Advanced
    {}
    let queued: BTreeSet<Unit> = call_lines_queue(postgres)
        .await
        .into_iter()
        .filter(|entry| entry.tenant_id() == tenant)
        .map(|entry| entry.unit())
        .collect();
    assert_eq!(
        queued,
        [facet_session, call_session].map(Unit::Session).into()
    );
}

// A Claude Code subagent's calls name the turn of the user's prompt, which sits in the root
// session, so a root's turn that lands after them queues the call lines of the sessions under the
// root whose calls name it, and of no other session under the root. Its own database, so the
// cursor over the turns reads no other test's rows.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_root_sessions_turn_queues_the_call_lines_of_the_sessions_whose_calls_name_it() {
    let database = DedicatedDatabase::new("root-turn-sessions");
    let l = Linking::with_stores(stores_on((*database).clone()).await);
    let Stores {
        clickhouse,
        postgres,
    } = &*l.stores;
    let version = scry_query::CALL_LINES_VERSION;
    let tenant = l.origin.tenant_id;
    let [root, subagent, idle] = [(); 3].map(|()| SessionId::from_bytes(random().to_be_bytes()));
    let [turn, other_turn] = [(); 2].map(|()| EventId::from_bytes(random().to_be_bytes()));

    // The sessions under the root and their calls are in before the consumer's cursor over the
    // turns opens: the subagent's call names the root's turn, the idle session's another turn.
    for (session, call_turn) in [(subagent, turn), (idle, other_turn)] {
        client_on(&database)
            .query(&format!(
                "INSERT INTO core_session (tenant_id, event_id, ts, stream, parent_session_id, \
                    root_session_id) \
                 VALUES ('{tenant}', unhex('{session}'), now64(9), '{}', unhex('{root}'), \
                    unhex('{root}'))",
                l.origin.harness,
            ))
            .execute()
            .await
            .expect("writes the session");
        client_on(&database)
            .query(&format!(
                "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, turn_id) \
                 VALUES ('{tenant}', unhex('{:032x}'), now64(9), '{}', unhex('{session}'), \
                    unhex('{call_turn}'))",
                random(),
                l.origin.harness,
            ))
            .execute()
            .await
            .expect("writes the call");
    }
    let turns = SourceTable::Core(CoreTable::Turn);
    let (uuid, hi) = (
        head(clickhouse, turns).await.uuid,
        block_max(clickhouse, turns).await,
    );
    postgres
        .open_linker_cursors(
            &CALL_LINES_ID,
            version,
            CoreTable::Turn,
            head_up_to(uuid, hi),
            BackfillStart::TableStart,
        )
        .await
        .expect("opens");
    l.write(vec![CoreRow::Turn(Box::new(scry_schema::TurnRow {
        header: l.origin.header(turn),
        step: scry_schema::StepHeader {
            session_id: root,
            root_session_id: None,
            turn_id: None,
            parent_event_id: None,
            start_time: l.origin.ts,
            end_time: None,
            status: scry_schema::StepStatus::Ok,
            trace_id: None,
            span_id: None,
        },
        native_id: "t-1".parse().expect("valid id"),
        started_by: Some(scry_schema::TurnStarter::Person),
        codex_model_context_window: None,
    }))])
    .await;

    let call_lines = Arc::new(LinkConsumer::call_lines());
    let cursor = LinkCursor::for_consumer(&call_lines)
        .find(|cursor| cursor.key().table() == turns && cursor.key().pass() == CursorPass::Live)
        .expect("the consumer reads the turns");
    while cursor
        .pass(&l.stores, &fresh(), &settle_at_once())
        .await
        .expect("passes")
        == Progress::Advanced
    {}
    let queued: BTreeSet<Unit> = call_lines_queue(postgres)
        .await
        .into_iter()
        .filter(|entry| entry.tenant_id() == tenant)
        .map(|entry| entry.unit())
        .collect();
    assert_eq!(queued, [root, subagent].map(Unit::Session).into());
}

// A Claude Code subagent's OTel records name its root's session, so a decision under one session
// queues the steps of the session its tool call sits in, beside its own.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_decision_queues_the_steps_of_its_tool_calls_session() {
    let database = DedicatedDatabase::new("decision-call-session");
    let l = Linking::with_stores(stores_on((*database).clone()).await);
    let Stores {
        clickhouse,
        postgres,
    } = &*l.stores;
    let tenant = l.origin.tenant_id;
    let (root, subagent) = (
        SessionId::from_bytes(random().to_be_bytes()),
        SessionId::from_bytes(random().to_be_bytes()),
    );
    let call = random();

    // The tool call is in before the consumer's cursor over the decisions opens.
    client_on(&database)
        .query(&format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id) \
             VALUES ('{tenant}', unhex('{call:032x}'), now64(9), '{}', unhex('{subagent}'))",
            l.origin.harness,
        ))
        .execute()
        .await
        .expect("writes the tool call");
    let decisions = SourceTable::Core(CoreTable::ToolCallDecision);
    let (uuid, hi) = (
        head(clickhouse, decisions).await.uuid,
        block_max(clickhouse, decisions).await,
    );
    postgres
        .open_linker_cursors(
            &SESSION_STEPS_ID,
            scry_query::SESSION_STEPS_VERSION,
            CoreTable::ToolCallDecision,
            head_up_to(uuid, hi),
            BackfillStart::TableStart,
        )
        .await
        .expect("opens");
    l.write(vec![CoreRow::ToolCallDecision(Box::new(
        scry_schema::ToolCallDecisionRow {
            header: l.origin.header(EventId::from_bytes(random().to_be_bytes())),
            session_id: root,
            turn_id: None,
            tool_call_id: EventId::from_bytes(call.to_be_bytes()),
            permission_decision: "accept".parse().expect("a decision"),
            decision_source: "config".parse().expect("a source"),
        },
    ))])
    .await;

    let steps = Arc::new(LinkConsumer::session_steps());
    let cursor = LinkCursor::for_consumer(&steps)
        .find(|cursor| cursor.key().table() == decisions && cursor.key().pass() == CursorPass::Live)
        .expect("the consumer reads the decisions");
    while cursor
        .pass(&l.stores, &fresh(), &settle_at_once())
        .await
        .expect("passes")
        == Progress::Advanced
    {}
    let queued: BTreeSet<Unit> = session_steps_queue(postgres)
        .await
        .into_iter()
        .filter(|entry| entry.tenant_id() == tenant)
        .map(|entry| entry.unit())
        .collect();
    assert_eq!(queued, [root, subagent].map(Unit::Session).into());
}

// A Claude Code Workflow agent's facts name the call that started its run, whose end can arrive, or
// be written again by a replay, after the agent's facts are stored.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_workflow_calls_end_queues_the_facts_of_the_sessions_below_its_own() {
    let database = DedicatedDatabase::new("workflow-call-end");
    let l = Linking::with_stores(stores_on((*database).clone()).await);
    let Stores {
        clickhouse,
        postgres,
    } = &*l.stores;
    let tenant = l.origin.tenant_id;
    let [parent, agent, other_parent, other_agent] =
        [(); 4].map(|()| SessionId::from_bytes(random().to_be_bytes()));

    let ends = SourceTable::Core(CoreTable::ToolCallEnd);
    let (uuid, hi) = (
        head(clickhouse, ends).await.uuid,
        block_max(clickhouse, ends).await,
    );
    postgres
        .open_linker_cursors(
            &SESSION_FACTS_ID,
            scry_schema::SESSION_FACTS_VERSION,
            CoreTable::ToolCallEnd,
            head_up_to(uuid, hi),
            BackfillStart::TableStart,
        )
        .await
        .expect("opens");
    let client = client_on(&database);
    for (agent, parent) in [(agent, parent), (other_agent, other_parent)] {
        client
            .query(&format!(
                "INSERT INTO core_session (tenant_id, event_id, ts, stream, parent_session_id) \
                 VALUES ('{tenant}', unhex('{agent}'), now64(9), 'claude-code.transcript', unhex('{parent}'))"
            ))
            .execute()
            .await
            .expect("writes the agent's session");
    }
    let end = |session_id, attributes: BTreeMap<String, String>| {
        let mut header = l.origin.header(EventId::from_bytes(random().to_be_bytes()));
        header.attributes = attributes;
        CoreRow::ToolCallEnd(Box::new(scry_schema::ToolCallEndRow {
            end_time: header.ts,
            header,
            session_id,
            turn_id: None,
            status: scry_schema::StepStatus::Ok,
            result_size_bytes: None,
            spawned_session_id: None,
            spawned_agent_type: None,
            exit_code: None,
            error_fingerprint: None,
        }))
    };
    let run = (
        CLAUDE_CODE_WORKFLOW_RUN_ID_ATTRIBUTE.to_owned(),
        "wf_1".to_owned(),
    );
    l.write(vec![
        end(parent, BTreeMap::from([run])),
        end(other_parent, BTreeMap::new()),
    ])
    .await;

    let facts = Arc::new(LinkConsumer::session_facts());
    let cursor = LinkCursor::for_consumer(&facts)
        .find(|cursor| cursor.key().table() == ends && cursor.key().pass() == CursorPass::Live)
        .expect("the consumer reads the ends");
    while cursor
        .pass(&l.stores, &fresh(), &settle_at_once())
        .await
        .expect("passes")
        == Progress::Advanced
    {}
    let queued: BTreeSet<Unit> = session_facts_queue(postgres)
        .await
        .into_iter()
        .filter(|entry| entry.tenant_id() == tenant)
        .map(|entry| entry.unit())
        .collect();
    assert_eq!(
        queued,
        [parent, agent, other_parent].map(Unit::Session).into()
    );
}

// A call lines pass holds the settle passes' lock only for its cap of session rewrites, so more
// due sessions than that wait for the next pass. Its own database, so no other test's call lines
// settle with it.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_call_lines_pass_settles_at_most_its_cap_of_sessions() {
    let database = DedicatedDatabase::new("call-lines-cap");
    let stores = Arc::new(stores_on((*database).clone()).await);
    let version = scry_query::CALL_LINES_VERSION;
    let tenant_id = TenantId::from_uuid(Uuid::from_u128(random()));
    let sessions: Vec<Enqueue> = (0..SESSIONS_PER_PASS + 2)
        .map(|_| Enqueue {
            tenant_id,
            unit: Unit::Session(SessionId::from_bytes(random().to_be_bytes())),
            seen_at: crate::link::now(),
            ended: true,
        })
        .collect();
    stores
        .postgres
        .enqueue(&CALL_LINES_ID, version, CursorPass::Live, &sessions)
        .await
        .expect("enqueues");

    Arc::new(LinkConsumer::call_lines())
        .settle(&stores, &settle_at_once())
        .await
        .expect("settles");
    let left = call_lines_queue(&stores.postgres).await;
    assert_eq!(left.len(), 2);
}

/// Queues `sessions` of `tenant` for `consumer`, as ended sessions the live cursor saw now, and
/// settles what is due in one pass.
pub(crate) async fn settle_sessions(
    stores: &Arc<Stores>,
    consumer: &Arc<LinkConsumer>,
    tenant: TenantId,
    sessions: &[SessionId],
) -> Result<Progress, PassError> {
    let queued: Vec<(SessionId, CursorPass)> = sessions
        .iter()
        .map(|&session| (session, CursorPass::Live))
        .collect();
    settle_sessions_queued_by(stores, consumer, tenant, &queued).await
}

/// Like [`settle_sessions`], but queues each session as its pass's cursor would.
pub(crate) async fn settle_sessions_queued_by(
    stores: &Arc<Stores>,
    consumer: &Arc<LinkConsumer>,
    tenant: TenantId,
    queued: &[(SessionId, CursorPass)],
) -> Result<Progress, PassError> {
    for (session, pass) in queued {
        let entry = Enqueue {
            tenant_id: tenant,
            unit: Unit::Session(*session),
            seen_at: crate::link::now(),
            ended: true,
        };
        stores
            .postgres
            .enqueue(consumer.id(), consumer.version(), *pass, &[entry])
            .await
            .expect("enqueues");
    }
    consumer.settle(stores, &settle_at_once()).await
}

/// Each row `tenant` holds in `table`, a table of one consumer's newest batches, every column but
/// those `except` names, as sorted lines of TSV; an id is its raw bytes, which TSV escapes no
/// line break in.
async fn stored_rows(
    client: &clickhouse::Client,
    table: &str,
    except: &str,
    tenant: TenantId,
) -> Vec<Vec<u8>> {
    let mut cursor = client
        .query(&format!(
            "SELECT * EXCEPT ({except}) FROM {table} WHERE tenant_id = ?"
        ))
        .bind(tenant.to_string())
        .fetch_bytes("TSV")
        .expect("reads the rows");
    let text = cursor.collect().await.expect("reads the rows");
    let mut rows: Vec<Vec<u8>> = text
        .split(|&byte| byte == b'\n')
        .filter(|row| !row.is_empty())
        .map(<[u8]>::to_vec)
        .collect();
    rows.sort();
    rows
}

/// Each session of `tenant` that `consumer` stored, in hex, with its newest header's generation,
/// in order of session.
async fn newest_headers(
    client: &clickhouse::Client,
    consumer: &LinkerId,
    tenant: TenantId,
) -> Vec<(String, u64)> {
    client
        .query(
            "SELECT lower(hex(unit)) AS session, max(generation) FROM core_link \
             WHERE tenant_id = ? AND linker = ? AND kind = 'batch' GROUP BY session \
             ORDER BY session",
        )
        .bind(tenant.to_string())
        .bind(consumer.as_str())
        .fetch_all()
        .await
        .expect("reads the headers")
}

/// How many sessions each statement of `consumer` stored for `tenant`, as `(generation, session
/// count)` by its headers, lowest generation first.
async fn statement_sizes(
    client: &clickhouse::Client,
    consumer: &LinkerId,
    tenant: TenantId,
) -> Vec<(u64, u64)> {
    client
        .query(
            "SELECT generation, count() FROM core_link WHERE tenant_id = ? AND linker = ? \
             AND kind = 'batch' GROUP BY generation ORDER BY generation",
        )
        .bind(tenant.to_string())
        .bind(consumer.as_str())
        .fetch_all()
        .await
        .expect("reads the headers")
}

/// Writes one call of `tenant`'s `session`.
async fn write_a_call(client: &clickhouse::Client, tenant: TenantId, session: SessionId) {
    client
        .query(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, stream, \
             session_id, served_model, output) VALUES ({tenant:UUID}, unhex({call:String}), \
             '2026-11-01 08:00:00', '2026-11-01 08:00:00', 'claude-code.transcript', \
             unhex({session:String}), 'm', 1)",
        )
        .param("tenant", tenant.to_string())
        .param("call", format!("{:032x}", random()))
        .param("session", session.to_string())
        .execute()
        .await
        .expect("writes the call");
}

/// Makes `core_link` on `client`'s database refuse the call lines' headers while `refused` holds.
async fn refuse_call_lines_headers(client: &clickhouse::Client, refused: bool) {
    let sql = if refused {
        format!(
            "ALTER TABLE core_link ADD CONSTRAINT refuses_call_lines CHECK linker != '{}'",
            CALL_LINES_ID.as_str()
        )
    } else {
        "ALTER TABLE core_link DROP CONSTRAINT refuses_call_lines".to_owned()
    };
    client
        .query(&sql)
        .execute()
        .await
        .expect("alters the table");
}

// A session's rows stored with others in one statement equal its rows stored in a statement of its
// own, for each consumer, in every column but the batch's generation and the facts' store time:
// with its root, whose turn its call names, and with the session its call's OTel facet sits under,
// whose timing and cost the call's step takes. The headers show each session's alone rows came
// from a statement of its own and the three's from one statement after them. Its own database, so
// no other test's entry settles with them.
#[tokio::test]
#[ignore = "needs the services"]
#[expect(
    clippy::too_many_lines,
    reason = "one row for each path by which a statement could read a session differently"
)]
async fn a_sessions_rows_stored_with_others_equal_its_rows_stored_alone() {
    let database = DedicatedDatabase::new("settle-equal");
    let l = Linking::with_stores(stores_on((*database).clone()).await);
    let client = client_on(&database);
    let tenant = l.origin.tenant_id;
    let [root, subagent, other] = [(); 3].map(|()| SessionId::from_bytes(random().to_be_bytes()));
    let turn = TurnId::from_bytes(random().to_be_bytes());
    let [root_call, subagent_call] = [(); 2].map(|()| EventId::from_bytes(random().to_be_bytes()));
    let tokens = scry_schema::TokenBuckets {
        input_uncached: Some(10),
        output: Some(5),
        ..scry_schema::TokenBuckets::default()
    };
    let call_in = |id: EventId, session: SessionId| {
        let CoreRow::LlmCall(mut call) = l.origin.llm_call(id, session, None, tokens) else {
            unreachable!("a call");
        };
        call.step.turn_id = Some(turn);
        call.step.root_session_id = Some(root);
        CoreRow::LlmCall(call)
    };
    let CoreRow::Session(mut below) = l.origin.session(subagent, Some(root)) else {
        unreachable!("a session");
    };
    below.root_session_id = Some(root);
    l.write(vec![
        l.origin.session(root, None),
        CoreRow::Session(below),
        l.origin.session(other, None),
        CoreRow::Turn(Box::new(scry_schema::TurnRow {
            header: l.origin.header(turn.into()),
            step: scry_schema::StepHeader {
                session_id: root,
                root_session_id: None,
                turn_id: None,
                parent_event_id: None,
                start_time: l.origin.ts,
                end_time: None,
                status: scry_schema::StepStatus::Ok,
                trace_id: None,
                span_id: None,
            },
            native_id: "t-1".parse().expect("valid id"),
            started_by: Some(scry_schema::TurnStarter::Person),
            codex_model_context_window: None,
        })),
        call_in(root_call, root),
        call_in(subagent_call, subagent),
        // The subagent call's facet, under another session.
        CoreRow::LlmCallOtel(Box::new(scry_schema::LlmCallOtelRow {
            header: l.origin.header(subagent_call),
            session_id: other,
            turn_id: None,
            duration_ms: Some(1_200),
            ttft_ms: Some(300),
            http_status: None,
            requested_model: None,
            reasoning_effort: None,
            output_reasoning: None,
            cost_reported_nano_usd: Some(7_000),
            service_tier: None,
            requested_speed: None,
            account: None,
            user_email: None,
            claude_code_organization_id: None,
            claude_code_user_id: None,
            person: None,
            claude_code_attribution: scry_schema::ClaudeCodeAttribution::default(),
            check: scry_schema::TokenCheck::default(),
        })),
    ])
    .await;

    for (consumer, table, except) in [
        (
            LinkConsumer::call_lines(),
            scry_schema::CALL_LINE_TABLE,
            "generation",
        ),
        (
            LinkConsumer::session_facts(),
            "core_session_fact FINAL",
            "generation, settled_at",
        ),
        (
            LinkConsumer::session_steps(),
            scry_schema::SESSION_STEP_TABLE,
            "generation",
        ),
    ] {
        let consumer = Arc::new(consumer);
        let sessions = [root, subagent, other];
        // The call lines queue the sessions' facts; dropped, so the facts too store each session
        // alone first.
        let drawn = l.stores.postgres.draw_generation().await.expect("draws");
        l.stores
            .postgres
            .dequeue_superseded(tenant, consumer.id(), &sessions, drawn)
            .await
            .expect("dequeues");
        for session in sessions {
            settle_sessions(&l.stores, &consumer, tenant, &[session])
                .await
                .expect("settles");
        }
        let alone_statements = statement_sizes(&client, consumer.id(), tenant).await;
        assert_eq!(
            alone_statements
                .iter()
                .map(|&(_, size)| size)
                .collect::<Vec<_>>(),
            [1, 1, 1],
            "{table}: a statement each"
        );
        let alone = stored_rows(&client, table, except, tenant).await;
        assert!(!alone.is_empty(), "{table} holds rows");

        settle_sessions(&l.stores, &consumer, tenant, &sessions)
            .await
            .expect("settles");
        let statements = statement_sizes(&client, consumer.id(), tenant).await;
        assert_eq!(
            statements.get(..3),
            Some(alone_statements.as_slice()),
            "{table}"
        );
        assert!(
            matches!(statements.get(3..), Some([(_, 3)])),
            "{table}: one statement for the three after the alone ones, not {statements:?}"
        );
        let queued: Vec<QueueEntry> = queue(&l.stores.postgres, consumer.id(), consumer.version())
            .await
            .into_iter()
            .filter(|entry| entry.tenant_id() == tenant)
            .collect();
        assert_eq!(queued, [], "{table}: dequeued");
        assert_eq!(
            stored_rows(&client, table, except, tenant).await,
            alone,
            "{table}"
        );
    }
}

// A statement of several sessions that fails stores none of them and isolates them without
// postponing them, so a busy session keeps its longest wait, and the next passes store each with a
// statement of its own: the sessions that store go back to sharing statements, and one that keeps
// failing, refused by a constraint on the lines' table, fails alone, is postponed, and holds no
// other back. Another tenant's session takes a statement of its own. Its own database, so no other
// test's entry settles with them.
#[tokio::test]
#[ignore = "needs the services"]
#[expect(
    clippy::too_many_lines,
    reason = "one pass for each step from a failed statement back to a shared one"
)]
async fn a_failed_statements_sessions_are_retried_alone_and_one_that_keeps_failing_holds_none_back()
{
    let database = DedicatedDatabase::new("settle-isolated");
    let stores = Arc::new(stores_on((*database).clone()).await);
    let client = client_on(&database);
    let [tenant, elsewhere] = [(); 2].map(|()| TenantId::from_uuid(Uuid::from_u128(random())));
    let [good, other_good, bad, late, elsewhere_session] =
        [(); 5].map(|()| SessionId::from_bytes(random().to_be_bytes()));
    for session in [good, other_good, bad, late] {
        write_a_call(&client, tenant, session).await;
    }
    write_a_call(&client, elsewhere, elsewhere_session).await;
    client
        .query(&format!(
            "ALTER TABLE core_llm_call_line ADD CONSTRAINT refuses_bad \
             CHECK session_id != unhex('{bad}')"
        ))
        .execute()
        .await
        .expect("adds a constraint");
    let failed_count = |result: Result<Progress, PassError>| match result {
        Err(PassError::LinkUnits {
            failed_count,
            last_error: LinkUnitError::StoreSessions(_),
            ..
        }) => failed_count,
        other => panic!("a statement fails, not {other:?}"),
    };
    let consumer = Arc::new(LinkConsumer::call_lines());
    let enqueue = async |entries: &[Enqueue]| {
        stores
            .postgres
            .enqueue(
                &CALL_LINES_ID,
                scry_query::CALL_LINES_VERSION,
                CursorPass::Live,
                entries,
            )
            .await
            .expect("enqueues");
    };
    // The tenant's queued sessions first queued at least 30 minutes ago, as a longest wait of 30
    // minutes makes due; a postponed entry counts as queued when it failed.
    let past_longest_wait = async || -> Vec<Unit> {
        let rule = SettleRule::IdleCapped {
            idle: Duration::from_hours(24),
            wait_max: Duration::from_mins(30),
        };
        let due = stores
            .postgres
            .due(
                &CALL_LINES_ID,
                scry_query::CALL_LINES_VERSION,
                crate::link::now(),
                rule,
                usize::MAX,
                100,
            )
            .await
            .expect("reads the queue");
        let mut units: Vec<Unit> = due
            .into_iter()
            .filter(|entry| entry.tenant_id() == tenant)
            .map(|entry| entry.unit())
            .collect();
        units.sort_unstable();
        units
    };

    // One statement for three sessions first queued an hour ago, still receiving rows, fails, and
    // leaves each past its longest wait.
    let queued_at = crate::link::now() - TimeDelta::hours(1);
    let busy = [good, other_good, bad].map(|session| Enqueue {
        tenant_id: tenant,
        unit: Unit::Session(session),
        seen_at: queued_at,
        ended: false,
    });
    enqueue(&busy).await;
    let pass = consumer.settle(&stores, &settle_at_once()).await;
    assert_eq!(failed_count(pass), 3);
    assert_eq!(newest_headers(&client, &CALL_LINES_ID, tenant).await, []);
    let mut busy_units = busy.map(|entry| entry.unit);
    busy_units.sort_unstable();
    assert_eq!(past_longest_wait().await, busy_units, "none postponed");

    // Each is retried alone: the bad one fails and is postponed, the rest store.
    let pass = consumer.settle(&stores, &settle_at_once()).await;
    assert_eq!(failed_count(pass), 1);
    let stored: Vec<String> = newest_headers(&client, &CALL_LINES_ID, tenant)
        .await
        .into_iter()
        .map(|(s, _)| s)
        .collect();
    let mut expected = vec![good.to_string(), other_good.to_string()];
    expected.sort();
    assert_eq!(stored, expected);
    assert_eq!(past_longest_wait().await, [], "the bad one postponed");

    // A late session stores beside the bad one, which fails alone again; the sessions that
    // stored share a statement with it once more, and the other tenant's session has its own.
    enqueue(&[Enqueue {
        tenant_id: elsewhere,
        unit: Unit::Session(elsewhere_session),
        seen_at: crate::link::now(),
        ended: true,
    }])
    .await;
    let pass = settle_sessions(&stores, &consumer, tenant, &[late, good, other_good]).await;
    assert_eq!(failed_count(pass), 1);
    let headers = newest_headers(&client, &CALL_LINES_ID, tenant).await;
    let generations: BTreeSet<u64> = headers.iter().map(|&(_, generation)| generation).collect();
    assert_eq!(headers.len(), 3, "{headers:?}");
    assert_eq!(
        generations.len(),
        1,
        "one statement for the three: {headers:?}"
    );
    let elsewhere_headers = newest_headers(&client, &CALL_LINES_ID, elsewhere).await;
    let [(_, elsewhere_generation)] = elsewhere_headers.as_slice() else {
        panic!("the other tenant's session stores: {elsewhere_headers:?}");
    };
    assert!(
        !generations.contains(elsewhere_generation),
        "a statement per tenant"
    );
    let queued: Vec<Unit> = call_lines_queue(&stores.postgres)
        .await
        .into_iter()
        .map(|entry| entry.unit())
        .collect();
    assert_eq!(queued, [Unit::Session(bad)]);
}

// A statement whose header insert fails after its lines landed keeps its entries queued and lands
// no header; once the headers insert again, the next pass stores each session once at a newer
// generation, and its DELETE removes the failed attempt's lines. Its own database, for the
// constraint that refuses the headers.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_statement_whose_headers_fail_is_stored_once_by_a_later_pass() {
    let database = DedicatedDatabase::new("settle-headers");
    let stores = Arc::new(stores_on((*database).clone()).await);
    let client = client_on(&database);
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let sessions = [(); 2].map(|()| SessionId::from_bytes(random().to_be_bytes()));
    for session in sessions {
        write_a_call(&client, tenant, session).await;
    }
    let line_generations = async || -> Vec<u64> {
        client
            .query(
                "SELECT DISTINCT generation FROM core_llm_call_line WHERE tenant_id = ? \
                 ORDER BY generation",
            )
            .bind(tenant.to_string())
            .fetch_all()
            .await
            .expect("reads the lines")
    };
    let consumer = Arc::new(LinkConsumer::call_lines());

    refuse_call_lines_headers(&client, true).await;
    let pass = settle_sessions(&stores, &consumer, tenant, &sessions).await;
    assert!(
        matches!(
            pass,
            Err(PassError::LinkUnits {
                failed_count: 2,
                last_error: LinkUnitError::StoreSessions(StoreSessionsError::Headers(_)),
                ..
            })
        ),
        "the headers fail: {pass:?}"
    );
    assert_eq!(newest_headers(&client, &CALL_LINES_ID, tenant).await, []);
    assert_eq!(
        call_lines_queue(&stores.postgres).await.len(),
        2,
        "both stay queued"
    );
    let failed = line_generations().await;
    assert_eq!(failed.len(), 1, "the failed attempt's lines landed");

    refuse_call_lines_headers(&client, false).await;
    consumer
        .settle(&stores, &settle_at_once())
        .await
        .expect("settles");
    let headers = newest_headers(&client, &CALL_LINES_ID, tenant).await;
    let mut stored: Vec<u64> = headers.iter().map(|&(_, generation)| generation).collect();
    stored.sort_unstable();
    assert_eq!(stored.len(), 2, "{headers:?}");
    assert!(stored.iter().all(|&generation| generation > failed[0]));
    assert_eq!(
        line_generations().await,
        stored,
        "the failed attempt's lines are deleted"
    );
    let lines_per_session: Vec<u64> = client
        .query(
            "SELECT count() FROM core_llm_call_line WHERE tenant_id = ? GROUP BY session_id \
             ORDER BY session_id",
        )
        .bind(tenant.to_string())
        .fetch_all()
        .await
        .expect("reads the lines");
    assert_eq!(lines_per_session, [1, 1], "each call once");
    assert_eq!(call_lines_queue(&stores.postgres).await, []);
}

// Each statement of a pass checks its entries under a hold of the settle passes' lock of its own,
// so an entry that a replay or a purge removes while an earlier statement of the pass runs isn't
// stored: of two isolated sessions, whose entries a trigger removes together, only the first
// stores. Its own database, for the trigger.
#[tokio::test]
#[ignore = "needs the services"]
async fn an_entry_removed_while_an_earlier_statement_of_its_pass_runs_is_not_stored() {
    let database = DedicatedDatabase::new("settle-statement-hold");
    let stores = Arc::new(stores_on((*database).clone()).await);
    let client = client_on(&database);
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let sessions = [(); 2].map(|()| SessionId::from_bytes(random().to_be_bytes()));
    for session in sessions {
        write_a_call(&client, tenant, session).await;
    }
    let consumer = Arc::new(LinkConsumer::call_lines());

    // A first statement for both fails at its headers, which isolates them.
    refuse_call_lines_headers(&client, true).await;
    let pass = settle_sessions(&stores, &consumer, tenant, &sessions).await;
    assert!(pass.is_err(), "the headers fail: {pass:?}");
    refuse_call_lines_headers(&client, false).await;

    // Dequeuing either session's entry removes the other's, as a purge of its session would.
    let [first, second] = sessions.map(|session| format!("decode('{session}', 'hex')"));
    execute_as_owner(
        &stores.postgres,
        &format!(
            "CREATE FUNCTION remove_partner() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
             DELETE FROM link_queue WHERE session IN ({first}, {second}) \
             AND session <> OLD.session; RETURN OLD; END $$"
        ),
    )
    .await;
    execute_as_owner(
        &stores.postgres,
        "CREATE TRIGGER remove_partner AFTER DELETE ON link_queue FOR EACH ROW \
         EXECUTE FUNCTION remove_partner()",
    )
    .await;
    consumer
        .settle(&stores, &settle_at_once())
        .await
        .expect("settles");
    let headers = newest_headers(&client, &CALL_LINES_ID, tenant).await;
    assert_eq!(headers.len(), 1, "only the first stores: {headers:?}");
    assert_eq!(call_lines_queue(&stores.postgres).await, []);
}

// A settle statement's sessions leave the queue once it stores them, so the pass tells the live
// feed of them even when releasing its hold of the settle passes' lock fails after. A view that
// sleeps on each insert into the facts table parks the statement while the lock's session ends.
// Its own database, for the view.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_settle_whose_hold_fails_to_release_still_tells_the_live_feed() {
    let database = DedicatedDatabase::new("settle-release-fails");
    let l = Linking::on(stores_on((*database).clone()).await).await;
    let (tenant, session) = (
        l.origin.tenant_id,
        SessionId::from_bytes(random().to_be_bytes()),
    );
    l.write(vec![l.origin.session(session, None)]).await;
    let client = client_on(&database);
    client
        .query(
            "CREATE MATERIALIZED VIEW park ENGINE = Null \
             AS SELECT sleep(2) AS slept FROM core_session_fact",
        )
        .execute()
        .await
        .expect("creates the view");

    let (live, mut events) = broadcast::channel(16);
    let stores = Arc::clone(&l.stores);
    let pass = tokio::spawn(async move {
        let facts = Arc::new(LinkConsumer::session_facts().with_live(&live));
        settle_sessions(&stores, &facts, tenant, &[session]).await
    });
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let running: u64 = client
                .query(
                    "SELECT count() FROM system.processes \
                     WHERE current_database = currentDatabase() \
                        AND startsWith(query, 'INSERT INTO core_session_fact')",
                )
                .fetch_one()
                .await
                .expect("reads the processes");
            if running > 0 {
                break;
            }
            // test-wait: poll until ClickHouse reports the parked statement.
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the settle's statement runs");
    execute_as_owner(
        &l.stores.postgres,
        "SELECT pg_terminate_backend(l.pid, 10000) \
         FROM pg_locks l JOIN pg_database d ON d.oid = l.database \
         WHERE l.locktype = 'advisory' AND l.granted AND d.datname = current_database()",
    )
    .await;

    let pass = pass.await.expect("joins");
    assert!(
        matches!(pass, Err(PassError::ReleaseSettleEntries(_))),
        "the release fails: {pass:?}"
    );
    let changed: Vec<(TenantId, SessionId)> = session_changes(&mut events)
        .into_iter()
        .map(|change| (change.tenant_id, change.session_id))
        .collect();
    assert_eq!(changed, [(tenant, session)]);
}

// A call lines pass deletes the batches its own supersede, so a session stored again keeps only
// its newest batch's lines, and none once its calls are gone, when the pass skips the rule but
// still stores its header.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_call_lines_pass_deletes_the_batches_its_own_supersede() {
    let database = DedicatedDatabase::new("call-lines-superseded");
    let stores = Arc::new(stores_on((*database).clone()).await);
    let client = client_on(&database);
    let tenant_id = TenantId::from_uuid(Uuid::from_u128(random()));
    let session = SessionId::from_bytes(random().to_be_bytes());
    client
        .query(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, stream, session_id, \
             served_model, output) VALUES ({tenant:UUID}, unhex({call:String}), \
             '2026-11-01 08:00:00', '2026-11-01 08:00:00', 'claude-code.transcript', \
             unhex({session:String}), 'm', 1)",
        )
        .param("tenant", tenant_id.to_string())
        .param("call", format!("{:032x}", random()))
        .param("session", session.to_string())
        .execute()
        .await
        .expect("writes the call");
    let entry = Enqueue {
        tenant_id,
        unit: Unit::Session(session),
        seen_at: crate::link::now(),
        ended: true,
    };
    let settle = async || {
        stores
            .postgres
            .enqueue(
                &CALL_LINES_ID,
                scry_query::CALL_LINES_VERSION,
                CursorPass::Live,
                std::slice::from_ref(&entry),
            )
            .await
            .expect("enqueues");
        Arc::new(LinkConsumer::call_lines())
            .settle(&stores, &settle_at_once())
            .await
            .expect("settles");
    };
    // The generations of the session's lines, and its newest header's.
    let stored = async || -> (Vec<u64>, Option<u64>) {
        client
            .query(
                "SELECT (SELECT groupUniqArray(generation) FROM core_llm_call_line \
                    WHERE tenant_id = {tenant:UUID} AND session_id = unhex({session:String})), \
                 (SELECT max(generation) FROM core_link WHERE tenant_id = {tenant:UUID} \
                    AND linker = {linker:String} AND kind = 'batch' \
                    AND unit = unhex({session:String}))",
            )
            .param("tenant", tenant_id.to_string())
            .param("session", session.to_string())
            .param("linker", scry_query::CALL_LINES_CONSUMER)
            .fetch_one()
            .await
            .expect("reads the lines and the newest header")
    };
    settle().await;
    settle().await;
    // The lines left are the newest header's batch's alone.
    let (generations, newest) = stored().await;
    assert_eq!(generations, [newest.expect("a header")]);

    client
        .query("DELETE FROM core_llm_call WHERE session_id = unhex({session:String})")
        .param("session", session.to_string())
        .execute()
        .await
        .expect("deletes the call");
    settle().await;
    let (generations, emptied) = stored().await;
    assert_eq!(generations, Vec::<u64>::new());
    assert!(emptied > newest, "the empty batch has a header");
    let inserts: u64 = query_log(
        &client,
        OwnQueries::InDatabase(&database),
        "count()",
        "type = 'QueryFinish' AND query LIKE 'INSERT INTO core_llm_call_line%'",
    )
    .await
    .fetch_one()
    .await
    .expect("reads the query log");
    assert_eq!(inserts, 2, "one per batch with a call");
}

// A call lines pass takes the due sessions first queued longest ago, and a failed entry counts as
// queued again when it failed: so a busy session past its longest wait is stored within two passes
// behind a pass's worth of entries that keep failing, whether they were first queued before it or
// after it. Each case in its own database, so no other entry settles with them.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_busy_session_is_stored_behind_a_pass_of_failing_entries() {
    let version = scry_query::CALL_LINES_VERSION;
    let config = ServerConfig {
        call_lines_idle: Duration::from_mins(10),
        call_lines_wait_max: Duration::from_mins(5),
        ..ServerConfig::default()
    };
    let random_session = || SessionId::from_bytes(random().to_be_bytes());
    // The failing entries' first enqueue, in minutes ago; the busy session's is 20 minutes ago.
    for failing_since in [30, 10] {
        let database = DedicatedDatabase::new("call-lines-order");
        let stores = Arc::new(stores_on((*database).clone()).await);
        let tenant_id = TenantId::from_uuid(Uuid::from_u128(random()));
        let busy = Unit::Session(random_session());
        let enqueue = |units: Vec<Unit>, minutes_ago: i64, ended: bool| {
            let stores = Arc::clone(&stores);
            let entries: Vec<Enqueue> = units
                .into_iter()
                .map(|unit| Enqueue {
                    tenant_id,
                    unit,
                    seen_at: crate::link::now() - chrono::TimeDelta::minutes(minutes_ago),
                    ended,
                })
                .collect();
            async move {
                stores
                    .postgres
                    .enqueue(&CALL_LINES_ID, version, CursorPass::Live, &entries)
                    .await
                    .expect("enqueues");
            }
        };
        // Turns, whose call lines no pass can store; then the busy session's newest row, which
        // makes its generation the newest.
        let failing = (0..SESSIONS_PER_PASS)
            .map(|_| Unit::Turn {
                session: random_session(),
                turn: scry_schema::TurnId::from_bytes(random().to_be_bytes()),
            })
            .collect();
        enqueue(vec![busy], 20, false).await;
        enqueue(failing, failing_since, true).await;
        enqueue(vec![busy], 0, false).await;

        let consumer_loop = Arc::new(LinkConsumer::call_lines());
        for _ in 0..2 {
            // A pass that takes the failing entries reports them once it has settled the rest.
            match consumer_loop.settle(&stores, &config).await {
                Ok(_)
                | Err(PassError::LinkUnits {
                    last_error: LinkUnitError::NotSession,
                    ..
                }) => {}
                Err(other) => panic!("settles: {other}"),
            }
        }
        let queued: Vec<Unit> = call_lines_queue(&stores.postgres)
            .await
            .into_iter()
            .map(|entry| entry.unit())
            .collect();
        assert!(
            !queued.contains(&busy),
            "failing entries first queued {failing_since} minutes ago held the busy session back"
        );
        assert_eq!(queued.len(), SESSIONS_PER_PASS, "the failing entries stay");
    }
}

// The call lines settle on their own idle timeout, not the linkers': a session whose newest row is
// fresh is stored while its session linker still waits. Its own database, so no other test's call
// lines settle with it.
#[tokio::test]
#[ignore = "needs the services"]
async fn the_call_lines_settle_on_their_own_idle_timeout() {
    let database = DedicatedDatabase::new("call-lines-idle");
    let l = Linking::on(stores_on((*database).clone()).await).await;
    let session = SessionId::from_bytes(random().to_be_bytes());
    l.write(vec![l.origin.session(session, None)]).await;
    let config = ServerConfig {
        idle: Duration::from_mins(10),
        call_lines_idle: Duration::ZERO,
        ..ServerConfig::default()
    };
    l.link(&config).await;
    assert_eq!(l.queued().await, 1, "the linker waits out its idle timeout");

    let version = scry_query::CALL_LINES_VERSION;
    let fresh_row = Enqueue {
        tenant_id: l.origin.tenant_id,
        unit: Unit::Session(session),
        seen_at: crate::link::now(),
        ended: false,
    };
    let postgres = &l.stores.postgres;
    postgres
        .enqueue(&CALL_LINES_ID, version, CursorPass::Live, &[fresh_row])
        .await
        .expect("enqueues");
    Arc::new(LinkConsumer::call_lines())
        .settle(&l.stores, &config)
        .await
        .expect("settles");
    let queued = call_lines_queue(postgres).await;
    assert_eq!(queued, [], "the call lines stored the session");
}

// The call lines settle on their own longest wait too, not the linkers' idle timeout: a session
// whose rows keep arriving is stored once it has waited that long, however fresh its newest row.
// Its own database, so no other test's call lines settle with it.
#[tokio::test]
#[ignore = "needs the services"]
async fn the_call_lines_settle_on_their_own_longest_wait() {
    let database = DedicatedDatabase::new("call-lines-wait-max");
    let stores = Arc::new(stores_on((*database).clone()).await);
    let version = scry_query::CALL_LINES_VERSION;
    let fresh_row = Enqueue {
        tenant_id: TenantId::from_uuid(Uuid::from_u128(random())),
        unit: Unit::Session(SessionId::from_bytes(random().to_be_bytes())),
        seen_at: crate::link::now(),
        ended: false,
    };
    stores
        .postgres
        .enqueue(&CALL_LINES_ID, version, CursorPass::Live, &[fresh_row])
        .await
        .expect("enqueues");
    let config = ServerConfig {
        idle: Duration::from_mins(10),
        call_lines_idle: Duration::from_mins(10),
        call_lines_wait_max: Duration::ZERO,
        ..ServerConfig::default()
    };
    Arc::new(LinkConsumer::call_lines())
        .settle(&stores, &config)
        .await
        .expect("settles");
    let queued = call_lines_queue(&stores.postgres).await;
    assert_eq!(queued, [], "the call lines stored the session");
}

// The call lines read their session's current links, so a session linker's new batch queues the
// session's call lines again.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_linkers_batch_queues_the_sessions_call_lines() {
    let (_database, l) = Linking::isolated().await;
    let session = SessionId::from_bytes(random().to_be_bytes());
    l.write(vec![
        l.origin.session(session, None),
        l.origin.session_end(session),
    ])
    .await;
    l.link(&settle_at_once()).await;
    let queued: Vec<Unit> = call_lines_queue(&l.stores.postgres)
        .await
        .into_iter()
        .filter(|entry| entry.tenant_id() == l.origin.tenant_id)
        .map(|entry| entry.unit())
        .collect();
    assert_eq!(queued, [Unit::Session(session)]);
}

// The call lines read their sessions' turns' `codex.span` links, so a turn linker's new batch
// queues its session's call lines too: a sampling span that lands after its call's lines were
// stored reaches the call only through that batch.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_turn_linkers_batch_queues_its_sessions_call_lines() {
    let stores = Arc::new(stores().await);
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let (session, turn) = (
        SessionId::from_bytes(random().to_be_bytes()),
        TurnId::from_bytes(random().to_be_bytes()),
    );
    let linker: LinkerId = format!("test.t{}", hex()).parse().expect("valid id");
    let consumer = Arc::new(LinkConsumer::Linker {
        linker: Arc::new(EmptyBatchLinker::turns(linker.clone())),
        owner: ExtId::from(&EventsHarness::kind()),
    });
    let entry = Enqueue {
        tenant_id: tenant,
        unit: Unit::Turn { session, turn },
        seen_at: crate::link::now(),
        ended: true,
    };
    stores
        .postgres
        .enqueue(&linker, 1, CursorPass::Live, &[entry])
        .await
        .expect("enqueues");
    consumer
        .settle(&stores, &settle_at_once())
        .await
        .expect("settles");
    let queued: Vec<Unit> = call_lines_queue(&stores.postgres)
        .await
        .into_iter()
        .filter(|entry| entry.tenant_id() == tenant)
        .map(|entry| entry.unit())
        .collect();
    assert_eq!(queued, [Unit::Session(session)]);
}

/// Writes one hook run of the session `session` binds, of the tenant `tenant` binds: one step.
const HOOK_RUN_SQL: &str = "INSERT INTO core_hook_run (tenant_id, event_id, ts, stream, raw_ref, \
        session_id, start_time, status, event) \
     SELECT {tenant:UUID}, toFixedString(unhex({session:String}), 16), '2026-11-01 01:00:00', \
        'synthetic.hook', ('raw_otel_logs', 1, 0), toFixedString(unhex({session:String}), 16), \
        '2026-11-01 01:00:00', 'ok', 'Stop'";

/// Writes one hook run of `session` of `tenant` on `client`'s database: one step.
async fn write_hook_run(client: &clickhouse::Client, tenant: TenantId, session: SessionId) {
    client
        .query(HOOK_RUN_SQL)
        .param("tenant", tenant.to_string())
        .param("session", session.to_string())
        .execute()
        .await
        .expect("inserts a hook run");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn an_open_feed_stores_a_new_hook_step_within_fifteen_seconds() {
    let database = DedicatedDatabase::new("watched-step");
    let stores = Arc::new(stores_on((*database).clone()).await);
    let client = client_on(&database);
    let tenant = site_tenant();
    let session = SessionId::from_bytes(random().to_be_bytes());
    let app = app_on(Arc::clone(&stores), tenant);
    let (live, mut events) = broadcast::channel(1);
    let steps = Arc::new(LinkConsumer::session_steps().with_live(&live));
    let hooks = SourceTable::Core(CoreTable::HookRun);
    stores
        .postgres
        .open_linker_cursors(
            steps.id(),
            steps.version(),
            CoreTable::HookRun,
            head(&stores.clickhouse, hooks).await,
            BackfillStart::TableStart,
        )
        .await
        .expect("opens");
    let cursor = LinkCursor::for_consumer(&steps)
        .find(|cursor| cursor.key().table() == hooks && cursor.key().pass() == CursorPass::Live)
        .expect("the consumer reads hook runs");
    let (tracker, cancel) = (TaskTracker::new(), CancellationToken::new());
    let config = Arc::new(ServerConfig::default());
    crate::spawn_settle_loops(
        vec![steps],
        &stores,
        &config,
        &app.failures,
        &tracker,
        &cancel,
        &app.open_feeds,
    );
    let feed = router(Arc::clone(&app))
        .oneshot(
            Request::get("/api/v0/live")
                .body(Body::empty())
                .expect("valid request"),
        )
        .await
        .expect("the router is infallible");
    assert_eq!(feed.status(), StatusCode::OK);
    let stored = tokio::time::timeout(Duration::from_secs(15), async {
        write_hook_run(&client, tenant, session).await;
        while cursor
            .pass(&stores, &fresh(), &config)
            .await
            .expect("passes")
            == Progress::Advanced
        {}
        events.recv().await.expect("announces the stored step");
        step_batches(&client, tenant).await
    })
    .await;
    drop(feed);
    cancel.cancel();
    tracker.close();
    tracker.wait().await;
    let batches = stored.expect("the step reaches the store within fifteen seconds");
    assert!(matches!(batches.steps.as_slice(), [(_, 1)]));
}

#[tokio::test]
#[ignore = "needs the services"]
async fn without_a_feed_a_fifteen_second_old_step_still_waits() {
    let database = DedicatedDatabase::new("background-step");
    let stores = Arc::new(stores_on((*database).clone()).await);
    let client = client_on(&database);
    let tenant = site_tenant();
    let session = SessionId::from_bytes(random().to_be_bytes());
    write_hook_run(&client, tenant, session).await;
    let steps = Arc::new(LinkConsumer::session_steps());
    let entry = Enqueue {
        tenant_id: tenant,
        unit: Unit::Session(session),
        seen_at: link::now() - TimeDelta::seconds(15),
        ended: false,
    };
    stores
        .postgres
        .enqueue(steps.id(), steps.version(), CursorPass::Live, &[entry])
        .await
        .expect("queues");
    steps
        .settle(&stores, &ServerConfig::default())
        .await
        .expect("settles");
    assert_eq!(
        queued_steps(&stores.postgres, tenant).await,
        [Unit::Session(session)]
    );
    assert_eq!(step_batches(&client, tenant).await.steps, []);
}

/// Queues `session` of `tenant` for its steps, as an ended session the live cursor saw now.
async fn queue_steps(postgres: &Postgres, tenant: TenantId, session: SessionId) {
    let entry = Enqueue {
        tenant_id: tenant,
        unit: Unit::Session(session),
        seen_at: crate::link::now(),
        ended: true,
    };
    postgres
        .enqueue(
            &SESSION_STEPS_ID,
            scry_query::SESSION_STEPS_VERSION,
            CursorPass::Live,
            &[entry],
        )
        .await
        .expect("enqueues");
}

/// The units of `tenant` queued for their steps.
async fn queued_steps(postgres: &Postgres, tenant: TenantId) -> Vec<Unit> {
    session_steps_queue(postgres)
        .await
        .into_iter()
        .filter(|entry| entry.tenant_id() == tenant)
        .map(|entry| entry.unit())
        .collect()
}

/// The steps batches of a tenant stored on a database, each lowest generation first.
struct StepBatches {
    /// Each batch's `(generation, step count)`.
    steps: Vec<(u64, u64)>,
    /// Each steps header's generation.
    headers: Vec<u64>,
}

/// The steps batches of `tenant` stored on `client`'s database.
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
async fn step_batches(client: &clickhouse::Client, tenant: TenantId) -> StepBatches {
    let steps: Vec<(u64, u64)> = client
        .query(
            "SELECT generation, count() FROM core_session_step WHERE tenant_id = {tenant:UUID} \
             GROUP BY generation ORDER BY generation",
        )
        .param("tenant", tenant.to_string())
        .fetch_all()
        .await
        .expect("counts the steps");
    let headers: Vec<u64> = client
        .query(
            "SELECT generation FROM core_link WHERE tenant_id = {tenant:UUID} \
             AND linker = {linker:String} AND kind = 'batch' ORDER BY generation",
        )
        .param("tenant", tenant.to_string())
        .param("linker", SESSION_STEPS_ID.as_str())
        .fetch_all()
        .await
        .expect("reads the headers");
    StepBatches { steps, headers }
}

/// What a bulk that stores a half-marked batch's session again leaves of that batch's rows.
enum HalfMarked {
    /// They stay until a merge folds them into the newer batch's.
    Merged,
    /// The bulk deletes them.
    Deleted,
}

/// Runs a startup's bulk of `consumer`, which stores into `table`, on a database of its own named
/// by `label`, after a first start that stored one session whole and stopped after another's rows:
/// the bulk stores the rest, and the unmarked session again at a newer generation, leaving its
/// half-marked rows as `half_marked` says, while the marked session isn't stored twice. `seeds`
/// write each session's rows besides its own, binding `tenant` and `session`.
async fn check_a_bulk_cut_short(
    label: &str,
    consumer: LinkConsumer,
    table: &str,
    seeds: &[&str],
    half_marked: HalfMarked,
) {
    let database = DedicatedDatabase::new(label);
    let l = Linking::on(stores_on((*database).clone()).await).await;
    let Stores {
        clickhouse,
        postgres,
    } = &*l.stores;
    let client = client_on(&database);
    let [marked, unmarked, untouched] =
        [(); 3].map(|()| SessionId::from_bytes(random().to_be_bytes()));
    l.write(
        [marked, unmarked, untouched]
            .map(|session| l.origin.session(session, None))
            .into(),
    )
    .await;
    let tenant = l.origin.tenant_id;
    for session in [marked, unmarked, untouched] {
        for seed in seeds {
            client
                .query(seed)
                .param("tenant", tenant.to_string())
                .param("session", session.to_string())
                .execute()
                .await
                .expect("writes a session's rows");
        }
    }
    let consumer = Arc::new(consumer);
    let (id, version) = (consumer.id(), consumer.version());
    let rule = consumer.storage().expect("stores sessions").rule();
    let sql = rule.sql;

    // The first start stored one session whole, then stopped after another's rows.
    let batch = postgres
        .draw_consumer_batch(tenant, id.clone(), version, Box::new([marked]))
        .await
        .expect("draws");
    let generation = batch.generation();
    clickhouse
        .store_sessions(&batch, &rule, async |_| Ok(()))
        .await
        .expect("stores a batch");
    let cut_short = postgres.draw_generation().await.expect("draws");
    client
        .query(sql)
        .param("tenant_id", tenant.to_string())
        .with_setting("param_sessions", scry_query::sessions_param(&[unmarked]))
        .param("linker_version", version)
        .param("generation", cut_short)
        .execute()
        .await
        .expect("stores the rows alone");

    let running: Vec<CursorKey> = LinkCursor::for_consumer(&consumer)
        .map(|cursor| cursor.key().clone())
        .collect();
    link::prepare(&l.stores, &[Arc::clone(&consumer)], &running)
        .await
        .expect("starts");

    let finishes = matches!(*consumer, LinkConsumer::SessionFacts(_));
    assert_backfills_open(postgres, &running, finishes).await;

    let unstored = clickhouse
        .read_unstored_sessions(id, version)
        .await
        .expect("reads");
    assert!(!unstored.contains_key(&tenant), "{unstored:?}");
    let stored: Vec<(String, u64, u64)> = client
        .query(&format!(
            "SELECT lower(hex(session_id)) AS session, max(generation), count() \
             FROM {table} WHERE tenant_id = ? GROUP BY session ORDER BY session"
        ))
        .bind(tenant.to_string())
        .fetch_all()
        .await
        .expect("reads the rows");
    let of = |session: SessionId| {
        stored
            .iter()
            .find(|(id, _, _)| *id == session.to_string())
            .map(|&(_, newest, count)| (newest, count))
            .expect("a stored session")
    };
    assert_eq!(
        of(marked),
        (generation, 1),
        "a marked session isn't stored again"
    );
    let (newest, count) = of(unmarked);
    assert!(
        newest > cut_short,
        "the unmarked session is stored again, newer"
    );
    match half_marked {
        HalfMarked::Merged => {}
        HalfMarked::Deleted => assert_eq!(count, 1, "the bulk deletes the half-marked batch"),
    }
    assert_eq!(of(untouched).1, 1, "the rest is stored");

    // Each header is the one a settle that read no rows writes.
    assert_empty_settle_header(&client, tenant, id, untouched).await;
}

/// Asserts that each backfill cursor of `running` over a table with rows opened finished when
/// `finishes`, and at the table's start otherwise: the facts' bulk lists every session they store,
/// while a session with no session row has steps too.
async fn assert_backfills_open(postgres: &Postgres, running: &[CursorKey], finishes: bool) {
    let backfills: Vec<(u64, Option<u64>)> = postgres
        .cursors(running)
        .await
        .expect("reads the cursors")
        .iter()
        .filter(|row| row.key().pass() == CursorPass::Backfill)
        .map(|row| (row.done_hi(), row.stop_hi()))
        .collect();
    assert!(
        backfills
            .iter()
            .any(|&(_, stop_hi)| stop_hi.is_some_and(|hi| hi > 0)),
        "a table it reads holds rows"
    );
    for (done_hi, stop_hi) in backfills {
        let stop_hi = stop_hi.expect("a backfill cursor stops");
        if stop_hi > 0 {
            assert_eq!(done_hi == stop_hi, finishes, "{done_hi} of {stop_hi}");
        }
    }
}

/// Asserts that `consumer`'s header of `session` of `tenant` is the one a settle that read no rows
/// writes.
async fn assert_empty_settle_header(
    client: &clickhouse::Client,
    tenant: TenantId,
    consumer: &LinkerId,
    session: SessionId,
) {
    let header: (u64, String) = client
        .query(
            "SELECT unit_version, lower(hex(unit_digest)) FROM core_link \
             WHERE tenant_id = ? AND linker = ? AND unit = unhex(?) AND kind = 'batch'",
        )
        .bind(tenant.to_string())
        .bind(consumer.as_str())
        .bind(session.to_string())
        .fetch_one()
        .await
        .expect("reads the header");
    assert_eq!(
        header,
        (
            0,
            scry_schema::UnitDigest::of(std::iter::empty()).to_string()
        )
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_facts_bulk_cut_short_stores_the_rest_and_the_unmarked_again_on_the_next_start() {
    let facts = LinkConsumer::session_facts();
    let table = scry_schema::SESSION_FACT_TABLE;
    check_a_bulk_cut_short("facts-bulk", facts, table, &[], HalfMarked::Merged).await;
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_steps_bulk_cut_short_stores_the_rest_and_the_unmarked_again_on_the_next_start() {
    let steps = LinkConsumer::session_steps();
    let table = scry_schema::SESSION_STEP_TABLE;
    check_a_bulk_cut_short(
        "steps-bulk",
        steps,
        table,
        &[HOOK_RUN_SQL],
        HalfMarked::Deleted,
    )
    .await;
}

// A session queued for its steps when the startup's bulk stores it leaves the queue: the bulk's
// batch holds the rows the entry names, and settling the entry would land an older batch after the
// bulk's, which no delete removes. Its own database, so no other test's entry settles with it.
#[tokio::test]
#[ignore = "needs the services"]
async fn the_steps_bulk_dequeues_the_entries_queued_before_its_batch() {
    let database = DedicatedDatabase::new("steps-bulk-queued");
    let l = Linking::on(stores_on((*database).clone()).await).await;
    let session = SessionId::from_bytes(random().to_be_bytes());
    let tenant = l.origin.tenant_id;
    l.write(vec![l.origin.session(session, None)]).await;
    let client = client_on(&database);
    write_hook_run(&client, tenant, session).await;
    queue_steps(&l.stores.postgres, tenant, session).await;

    let consumer = Arc::new(LinkConsumer::session_steps());
    let running: Vec<CursorKey> = LinkCursor::for_consumer(&consumer)
        .map(|cursor| cursor.key().clone())
        .collect();
    link::prepare(&l.stores, &[Arc::clone(&consumer)], &running)
        .await
        .expect("starts");
    assert_eq!(
        queued_steps(&l.stores.postgres, tenant).await,
        [],
        "the bulk dequeues the entry its batch holds"
    );

    consumer
        .settle(&l.stores, &settle_at_once())
        .await
        .expect("settles");
    let StepBatches { steps, headers } = step_batches(&client, tenant).await;
    let [bulk] = headers.as_slice() else {
        panic!("only the bulk's header, not {headers:?}");
    };
    assert_eq!(steps, [(*bulk, 1)], "only the bulk's batch is stored");
}

// A bulk whose delete fails after its headers landed has already dequeued the entries queued
// before its batch: the next start skips the sessions the headers mark, so an entry left behind
// would settle an older batch after the bulk's, which no delete removes. A projection on the table
// refuses the delete. Its own database, so no other test's entry settles with it.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_steps_bulk_whose_delete_fails_has_dequeued_the_entries_queued_before_its_batch() {
    let database = DedicatedDatabase::new("steps-bulk-delete-fails");
    let l = Linking::on(stores_on((*database).clone()).await).await;
    let session = SessionId::from_bytes(random().to_be_bytes());
    let tenant = l.origin.tenant_id;
    l.write(vec![l.origin.session(session, None)]).await;
    let client = client_on(&database);
    write_hook_run(&client, tenant, session).await;
    queue_steps(&l.stores.postgres, tenant, session).await;
    client
        .query(
            "ALTER TABLE core_session_step \
             ADD PROJECTION by_generation (SELECT session_id, generation ORDER BY generation)",
        )
        .execute()
        .await
        .expect("adds a projection");

    let consumer = Arc::new(LinkConsumer::session_steps());
    let running: Vec<CursorKey> = LinkCursor::for_consumer(&consumer)
        .map(|cursor| cursor.key().clone())
        .collect();
    match link::prepare(&l.stores, &[Arc::clone(&consumer)], &running).await {
        Err(ServerError::StoreBulk(StoreBulkError::Store {
            source: StoreSessionsError::DeleteSuperseded(_),
            ..
        })) => {}
        other => panic!("the bulk's delete fails, not {other:?}"),
    }
    assert_eq!(
        queued_steps(&l.stores.postgres, tenant).await,
        [],
        "the bulk dequeued the entry before its batch landed"
    );
}

// A re-price pass that fails marks another pending, so the loop retries it after its wait rather
// than waiting for the next edit. A constraint on the facts table refuses the session's row. Its
// own database, so the pass stores no other test's sessions.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_failed_reprice_pass_leaves_another_pending() {
    let database = DedicatedDatabase::new("reprice-fails");
    let l = Linking::on(stores_on((*database).clone()).await).await;
    let session = SessionId::from_bytes(random().to_be_bytes());
    l.write(vec![l.origin.session(session, None)]).await;
    client_on(&database)
        .query("ALTER TABLE core_session_fact ADD CONSTRAINT refuse CHECK 0")
        .execute()
        .await
        .expect("adds the constraint");

    let pending = PendingReprice::default();
    pending.mark();
    let (live, mut events) = broadcast::channel(1);
    let pass = || tokio::time::timeout(Duration::from_secs(30), pending.run(&l.stores, &live));
    assert!(
        matches!(pass().await, Ok(Err(RepriceError::Store(_)))),
        "the marked pass fails"
    );
    // It stored the session's steps, which an open page may show.
    assert!(matches!(events.try_recv(), Ok(LiveEvent::Resync)));
    assert!(
        matches!(pass().await, Ok(Err(RepriceError::Store(_)))),
        "the failed pass left another pending"
    );
    // A retry, every poll, that stores nothing sends open pages no resync.
    assert!(events.try_recv().is_err());
}

// A session whose statement always fails holds back no other: the re-price stores its batch's
// other sessions one at a time, and the steps after the facts, and then fails with those that
// failed alone. A constraint on the facts table refuses two sessions' rows: one sorting first in
// a batch of its tenant's, and one alone in the first tenant's batch, before the other tenant's.
// Its own database, so the pass stores no other test's sessions.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_that_fails_to_reprice_holds_back_no_other() {
    let database = DedicatedDatabase::new("reprice-isolates");
    let l = Linking::on(stores_on((*database).clone()).await).await;
    let [refused, kept] = {
        let mut sessions = [(); 2].map(|()| SessionId::from_bytes(random().to_be_bytes()));
        sessions.sort_unstable();
        sessions
    };
    let alone = SessionId::from_bytes(random().to_be_bytes());
    let first = RowOrigin {
        tenant_id: TenantId::from_uuid(Uuid::from_u128(1)),
        harness: l.origin.harness.clone(),
        ts: l.origin.ts,
    };
    l.write(vec![
        l.origin.session(refused, None),
        l.origin.session(kept, None),
        first.session(alone, None),
    ])
    .await;
    client_on(&database)
        .query(&format!(
            "ALTER TABLE core_session_fact ADD CONSTRAINT refuse \
             CHECK session_id NOT IN (unhex('{refused}'), unhex('{alone}'))"
        ))
        .execute()
        .await
        .expect("adds the constraint");

    let pending = PendingReprice::default();
    pending.mark();
    let (live, mut events) = broadcast::channel(2);
    let failed = tokio::time::timeout(Duration::from_secs(60), pending.run(&l.stores, &live))
        .await
        .expect("a pass was marked");
    assert!(
        matches!(
            failed,
            Err(RepriceError::Store(StoreBulkError::Store {
                failed_count: 2,
                ..
            }))
        ),
        "{failed:?}"
    );
    let unstored = async |consumer: LinkConsumer| {
        l.stores
            .clickhouse
            .read_unstored_sessions(consumer.id(), consumer.version())
            .await
            .expect("reads")
    };
    assert_eq!(
        unstored(LinkConsumer::session_facts()).await,
        BTreeMap::from([
            (first.tenant_id, vec![alone]),
            (l.origin.tenant_id, vec![refused])
        ]),
        "the facts of the other session are stored"
    );
    assert_eq!(
        unstored(LinkConsumer::session_steps()).await,
        BTreeMap::new(),
        "the steps are stored after the facts failed"
    );
    // A retry stores none of the sessions the failed pass stored, so the failed pass tells open
    // pages, once.
    assert!(matches!(events.try_recv(), Ok(LiveEvent::Resync)));
    assert!(events.try_recv().is_err(), "one resync for the pass");
}

// A re-price pass that stores no session, as one marked by an edit the previous pass already
// priced, sends open pages no resync, and one that stores any sends one. Its own database, so
// the pass stores no other test's sessions.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_reprice_pass_that_stores_nothing_sends_no_resync() {
    let database = DedicatedDatabase::new("reprice-nothing");
    let l = Linking::on(stores_on((*database).clone()).await).await;
    let session = SessionId::from_bytes(random().to_be_bytes());
    l.write(vec![l.origin.session(session, None)]).await;

    let pending = PendingReprice::default();
    let (live, mut events) = broadcast::channel(2);
    let pass = async || {
        pending.mark();
        tokio::time::timeout(Duration::from_secs(60), pending.run(&l.stores, &live))
            .await
            .expect("a pass was marked")
            .expect("stores")
    };
    pass().await;
    assert!(
        matches!(events.try_recv(), Ok(LiveEvent::Resync)),
        "the pass stored the session"
    );
    pass().await;
    assert!(events.try_recv().is_err(), "the session was already priced");
}

// A bulk batch holds the settle passes' lock as a settle pass does, so it leaves out a session a
// replay is rewriting, which the replay's relink queues, rather than store it from rows the replay
// may swap or a secret purge delete beneath it. Its own database, so the step it begins is its
// own run's.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_bulk_leaves_out_a_session_a_replay_is_rewriting() {
    let database = DedicatedDatabase::new("bulk-replaying");
    let l = Linking::on(stores_on((*database).clone()).await).await;
    let [marked, kept] = [(); 2].map(|()| SessionId::from_bytes(random().to_be_bytes()));
    l.write(vec![
        l.origin.session(marked, None),
        l.origin.session(kept, None),
    ])
    .await;
    let (postgres, tenant) = (&l.stores.postgres, l.origin.tenant_id);
    let run = postgres
        .start_replay(&ReplayTrigger::All)
        .await
        .expect("starts");
    let step = ReplayStep::Session {
        tenant_id: tenant,
        harness: "claude-code".parse().expect("a valid kind"),
        session_id: marked,
    };
    postgres
        .list_steps(run.replay, &[step])
        .await
        .expect("lists");
    begin_one(postgres).await.expect("a step");

    let facts = LinkConsumer::session_facts();
    facts.store_in_bulk(&l.stores).await.ended.expect("stores");
    let unstored = l
        .stores
        .clickhouse
        .read_unstored_sessions(facts.id(), facts.version())
        .await
        .expect("reads");
    assert_eq!(
        unstored.get(&tenant).map(Vec::as_slice),
        Some([marked].as_slice())
    );
}

// A session purge that ends after a bulk read its list leaves the bulk a session with no session
// row and no batch, and no mark for the hold to find: the bulk stores no row or header of it. A
// stale facts row of a session nothing else names is the list read before the purge. Its own
// database, so the bulk stores no other test's sessions.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_bulk_stores_nothing_of_a_session_a_purge_deleted_after_the_list_was_read() {
    let database = DedicatedDatabase::new("bulk-purged");
    let l = Linking::on(stores_on((*database).clone()).await).await;
    let [purged, kept] = [(); 2].map(|()| SessionId::from_bytes(random().to_be_bytes()));
    let tenant = l.origin.tenant_id;
    l.write(vec![l.origin.session(kept, None)]).await;
    let client = client_on(&database);
    client
        .query(
            "INSERT INTO core_session_fact (tenant_id, session_id, price_digest) \
             SELECT {tenant:UUID}, toFixedString(unhex({session:String}), 16), 1",
        )
        .param("tenant", tenant.to_string())
        .param("session", purged.to_string())
        .execute()
        .await
        .expect("writes the stale row");

    let facts = LinkConsumer::session_facts();
    facts.store_in_bulk(&l.stores).await.ended.expect("stores");
    let rows_of = async |table: &str, column: &str| -> u64 {
        client
            .query(&format!(
                "SELECT count() FROM {table} WHERE tenant_id = {{tenant:UUID}} \
                 AND {column} = toFixedString(unhex({{session:String}}), 16)"
            ))
            .param("tenant", tenant.to_string())
            .param("session", purged.to_string())
            .fetch_one()
            .await
            .expect("counts")
    };
    assert_eq!(
        rows_of("core_link", "unit").await,
        0,
        "no header of the purged session"
    );
    assert_eq!(
        rows_of("core_session_fact", "session_id").await,
        1,
        "no facts row beside the stale one"
    );
    let unstored = l
        .stores
        .clickhouse
        .read_unstored_sessions(facts.id(), facts.version())
        .await
        .expect("reads");
    assert_eq!(unstored.get(&tenant), None, "the other session is stored");
}

// A bulk batch that can't read which of its sessions a purge left fails as that read, not as the
// read of the bulk's list. A view that sleeps on each insert into the facts table, then fails it,
// parks the first statement while the billing facets' table goes, so the read of each session's
// own batch after it fails. Its own database, so the bulk stores no other test's sessions.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_bulk_batch_that_cannot_read_its_sessions_rows_fails_as_that_read() {
    let database = DedicatedDatabase::new("bulk-unread");
    let l = Linking::on(stores_on((*database).clone()).await).await;
    let sessions = [(); 2].map(|()| SessionId::from_bytes(random().to_be_bytes()));
    l.write(
        sessions
            .map(|session| l.origin.session(session, None))
            .to_vec(),
    )
    .await;
    let client = client_on(&database);
    client
        .query(
            "CREATE MATERIALIZED VIEW park ENGINE = Null \
             AS SELECT throwIf(sleep(2) = 0, 'fails the batch') AS failed FROM core_session_fact",
        )
        .execute()
        .await
        .expect("creates the view");

    let stores = Arc::clone(&l.stores);
    let bulk = tokio::spawn(async move {
        LinkConsumer::session_facts()
            .store_in_bulk(&stores)
            .await
            .ended
    });
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let running: u64 = client
                .query(
                    "SELECT count() FROM system.processes \
                     WHERE current_database = currentDatabase() \
                        AND startsWith(query, 'INSERT INTO core_session_fact')",
                )
                .fetch_one()
                .await
                .expect("reads the processes");
            if running > 0 {
                break;
            }
            // test-wait: poll until ClickHouse reports the parked statement.
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the bulk's statement runs");
    client
        .query("RENAME TABLE core_session_billing TO core_session_billing_gone")
        .execute()
        .await
        .expect("renames the table");

    match bulk.await.expect("joins") {
        Err(StoreBulkError::ReadExistingSessions { .. }) => {}
        other => panic!("the read of the batch's sessions fails, not {other:?}"),
    }
}

// A bulk statement runs inside its hold on the settle passes' lock, so a replay's or a purge's
// wait for the settle passes ends only once the statement has landed, headers included. A view
// that sleeps on each insert into the facts table parks the statement. Its own database, so the
// bulk stores no other test's sessions.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_replays_wait_ends_only_once_the_bulk_statement_in_flight_lands() {
    let database = DedicatedDatabase::new("bulk-held");
    let l = Linking::on(stores_on((*database).clone()).await).await;
    let session = SessionId::from_bytes(random().to_be_bytes());
    l.write(vec![l.origin.session(session, None)]).await;
    let client = client_on(&database);
    client
        .query(
            "CREATE MATERIALIZED VIEW park ENGINE = Null \
             AS SELECT sleep(2) AS slept FROM core_session_fact",
        )
        .execute()
        .await
        .expect("creates the view");

    let stores = Arc::clone(&l.stores);
    let bulk = tokio::spawn(async move {
        LinkConsumer::session_facts()
            .store_in_bulk(&stores)
            .await
            .ended
    });
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let running: u64 = client
                .query(
                    "SELECT count() FROM system.processes \
                     WHERE current_database = currentDatabase() \
                        AND startsWith(query, 'INSERT INTO core_session_fact')",
                )
                .fetch_one()
                .await
                .expect("reads the processes");
            if running > 0 {
                break;
            }
            // test-wait: poll until ClickHouse reports the parked statement.
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the bulk's statement runs");

    l.stores
        .postgres
        .wait_for_settle_passes()
        .await
        .expect("waits");
    let facts = LinkConsumer::session_facts();
    let unstored = l
        .stores
        .clickhouse
        .read_unstored_sessions(facts.id(), facts.version())
        .await
        .expect("reads");
    assert_eq!(
        unstored.get(&l.origin.tenant_id),
        None,
        "the statement landed before the wait ended"
    );
    bulk.await.expect("joins").expect("stores");
}

// The session facts read their session's current links, so a session linker's new batch queues
// the session's facts again, by the facts' own trigger, to be stored at once: a root link moves
// the session to another tree.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_linkers_batch_queues_the_sessions_facts_at_once() {
    let (_database, l) = Linking::isolated().await;
    let session = SessionId::from_bytes(random().to_be_bytes());
    l.write(vec![
        l.origin.session(session, None),
        l.origin.session_end(session),
    ])
    .await;
    l.link(&settle_at_once()).await;
    let queued: Vec<(Unit, bool)> = session_facts_queue(&l.stores.postgres)
        .await
        .into_iter()
        .filter(|entry| entry.tenant_id() == l.origin.tenant_id)
        .map(|entry| (entry.unit(), entry.ended()))
        .collect();
    assert_eq!(queued, [(Unit::Session(session), true)]);
}

// The session facts and steps price the session's stored call lines, so storing a session's lines
// queues its facts and its steps to be stored at once. Its own database, so no other test's entry
// settles with it.
#[tokio::test]
#[ignore = "needs the services"]
async fn storing_a_sessions_call_lines_queues_its_facts_and_steps_at_once() {
    let database = DedicatedDatabase::new("lines-facts");
    let stores = Arc::new(stores_on((*database).clone()).await);
    let tenant_id = TenantId::from_uuid(Uuid::from_u128(random()));
    let session = Unit::Session(SessionId::from_bytes(random().to_be_bytes()));
    let entry = Enqueue {
        tenant_id,
        unit: session,
        seen_at: crate::link::now(),
        ended: true,
    };
    stores
        .postgres
        .enqueue(
            &CALL_LINES_ID,
            scry_query::CALL_LINES_VERSION,
            CursorPass::Live,
            &[entry],
        )
        .await
        .expect("enqueues");

    Arc::new(LinkConsumer::call_lines())
        .settle(&stores, &settle_at_once())
        .await
        .expect("settles");
    for (queue, of) in [
        (session_facts_queue(&stores.postgres).await, "facts"),
        (session_steps_queue(&stores.postgres).await, "steps"),
    ] {
        let queued: Vec<(Unit, bool)> = queue
            .into_iter()
            .filter(|entry| entry.tenant_id() == tenant_id)
            .map(|entry| (entry.unit(), entry.ended()))
            .collect();
        assert_eq!(queued, [(session, true)], "its {of}");
    }
}

// A settle stores one row per session, the newest version a read with `FINAL` keeps; once the
// session's rows are gone, the next settle stores it deleted, so it reads as absent. Its own
// database, so no other test's entry settles with it.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_is_stored_once_and_reads_as_absent_once_its_rows_are_gone() {
    let database = DedicatedDatabase::new("session-facts");
    let l = Linking::on(stores_on((*database).clone()).await).await;
    let session = SessionId::from_bytes(random().to_be_bytes());
    l.write(vec![
        l.origin.session(session, None),
        l.origin.session_end(session),
    ])
    .await;
    let store = || async {
        let entry = Enqueue {
            tenant_id: l.origin.tenant_id,
            unit: Unit::Session(session),
            seen_at: crate::link::now(),
            ended: true,
        };
        l.stores
            .postgres
            .enqueue(
                &SESSION_FACTS_ID,
                scry_schema::SESSION_FACTS_VERSION,
                CursorPass::Live,
                &[entry],
            )
            .await
            .expect("enqueues");
        Arc::new(LinkConsumer::session_facts())
            .settle(&l.stores, &settle_at_once())
            .await
            .expect("settles");
    };
    let client = client_on(&database);
    let count = |sql: &'static str| {
        let client = client.clone();
        async move {
            client
                .query(sql)
                .param("tenant", l.origin.tenant_id.to_string())
                .fetch_one::<(u64, u64)>()
                .await
                .expect("counts")
        }
    };
    let read = "SELECT count(), countIf(root_session_id = session_id) \
        FROM core_session_fact FINAL WHERE tenant_id = {tenant:UUID}";
    // Whether a version is on disk, and whether the newest is deleted, whatever merges have run.
    let stored = "SELECT toUInt64(count() > 0), toUInt64(argMax(is_deleted, generation)) \
        FROM core_session_fact WHERE tenant_id = {tenant:UUID}";

    store().await;
    assert_eq!(count(read).await, (1, 1), "one row, rooting its own tree");
    store().await;
    assert_eq!(
        count(read).await,
        (1, 1),
        "still one row after a second settle"
    );

    for table in ["core_session", "core_session_end"] {
        client
            .query(&format!(
                "DELETE FROM {table} WHERE tenant_id = {{tenant:UUID}}"
            ))
            .param("tenant", l.origin.tenant_id.to_string())
            .execute()
            .await
            .expect("deletes");
    }
    store().await;
    assert_eq!(count(read).await, (0, 0), "absent once its rows are gone");
    assert_eq!(count(stored).await, (1, 1), "the newest version is deleted");
}

// Startup raises generations before rebuilding facts, including after a recreated Postgres;
// physical replacement and re-pricing therefore keep the newer consumer's costs.
#[tokio::test]
#[ignore = "needs the services"]
#[expect(
    clippy::too_many_lines,
    reason = "one upgrade and price edit checked before and after physical replacement"
)]
async fn facts_startup_and_repricing_replace_older_versions_above_the_stored_generation() {
    let database = DedicatedDatabase::new("facts-generation");
    let l = Linking::on(stores_on((*database).clone()).await).await;
    let session = SessionId::from_bytes(random().to_be_bytes());
    let tenant = l.origin.tenant_id;
    l.write(vec![l.origin.session(session, None)]).await;
    let client = client_on(&database);
    let floor = l.stores.postgres.draw_generation().await.expect("draws") + 1000;
    for sql in [
        "INSERT INTO core_session_fact (tenant_id, session_id, linker_version, generation, \
         price_digest) SELECT {tenant:UUID}, unhex({session:String}), 1, {floor:UInt64}, 0",
        "INSERT INTO core_llm_call_line (tenant_id, session_id, llm_call_id, linker_version, \
         generation, ts, harness, line_model, billing_kind, line_count, input_uncached, \
         call_prompt_tokens) SELECT {tenant:UUID}, unhex({session:String}), \
         unhex({session:String}), {lines_version:UInt32}, {floor:UInt64}, \
         toDateTime64('2026-01-01 00:00:00', 9, 'UTC'), 'claude-code', \
         'facts-generation-model', 'metered', 1, 125, 125",
        "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, kind) \
         SELECT {tenant:UUID}, 'core.session_facts', 1, unhex({session:String}), \
         {floor:UInt64}, 'batch' UNION ALL SELECT {tenant:UUID}, 'core.call_lines', \
         {lines_version:UInt32}, unhex({session:String}), {floor:UInt64}, 'batch'",
    ] {
        client
            .query(sql)
            .param("tenant", tenant.to_string())
            .param("session", session.to_string())
            .param("floor", floor)
            .param("lines_version", scry_query::CALL_LINES_VERSION)
            .execute()
            .await
            .expect("seeds the older version and its stored lines");
    }
    let read = || async {
        client
            .query(
                "SELECT linker_version, generation, input_uncached, metered_nano_usd, \
                 unpriced_line_count FROM core_session_fact FINAL WHERE tenant_id = ?",
            )
            .bind(tenant.to_string())
            .fetch_one::<(u32, u64, u64, u64, u64)>()
            .await
            .expect("reads the visible facts")
    };
    assert_eq!(read().await, (1, floor, 0, 0, 0), "migrated defaults");
    // The final pre-crash write landed its facts but not its header; restored Postgres is below it.
    let unmarked = floor + 1000;
    client
        .query(
            "INSERT INTO core_session_fact (tenant_id, session_id, linker_version, generation, \
             price_digest) SELECT {tenant:UUID}, unhex({session:String}), 1, {unmarked:UInt64}, 0",
        )
        .param("tenant", tenant.to_string())
        .param("session", session.to_string())
        .param("unmarked", unmarked)
        .execute()
        .await
        .expect("lands the unmarked facts of the old consumer");
    let other = TenantId::from_uuid(Uuid::from_u128(random()));
    let other_floor = unmarked + 1000;
    client
        .query(&format!(
            "INSERT INTO core_session_fact (tenant_id, session_id, linker_version, generation, \
             price_digest) SELECT {{tenant:UUID}}, unhex({{session:String}}), 1, \
             {{generation:UInt64}}, {}",
            scry_query::price_digest_sql()
        ))
        .param("tenant", other.to_string())
        .param("session", session.to_string())
        .param("generation", other_floor)
        .execute()
        .await
        .expect("seeds another tenant's newer generation");

    let consumer = Arc::new(LinkConsumer::session_facts());
    let running: Vec<CursorKey> = LinkCursor::for_consumer(&consumer)
        .map(|cursor| cursor.key().clone())
        .collect();
    link::prepare(&l.stores, &[Arc::clone(&consumer)], &running)
        .await
        .expect("starts above every stored generation");
    let upgraded = read().await;
    let stale_sql = scry_feature_sessions::stale_session_facts_sql();

    client
        .query("OPTIMIZE TABLE core_session_fact FINAL")
        .execute()
        .await
        .expect("merges");
    assert_eq!(
        read().await,
        upgraded,
        "the priced version survives a physical merge"
    );
    let physical: u64 = client
        .query("SELECT count() FROM core_session_fact WHERE tenant_id = ?")
        .bind(tenant.to_string())
        .fetch_one()
        .await
        .expect("counts physical rows");
    assert_eq!(physical, 1, "the old default-cost row was replaced");
    assert_eq!(
        upgraded,
        (scry_schema::SESSION_FACTS_VERSION, upgraded.1, 125, 0, 1),
        "the new consumer's facts survive FINAL and the physical merge"
    );
    assert!(
        upgraded.1 > other_floor,
        "startup includes every tenant's unmarked facts"
    );
    assert!(
        !l.stores
            .clickhouse
            .read_listed_sessions(&stale_sql)
            .await
            .expect("lists")
            .contains_key(&tenant)
    );
    link::prepare(&l.stores, &[Arc::clone(&consumer)], &running)
        .await
        .expect("starts again");
    assert_eq!(
        read().await,
        upgraded,
        "restart keeps the already-fresh facts"
    );
    l.stores
        .postgres
        .raise_generation(1)
        .await
        .expect("a repeated floor never lowers it");

    l.stores
        .postgres
        .execute(
            tenant,
            &scry_query::Statement::new(
                "INSERT INTO prices (model, bucket, nano_usd_per_mtok, origin) VALUES \
         ('facts-generation-model', 'input_uncached', 1000000000, 'seed')",
                vec![],
            ),
        )
        .await
        .expect("adds the missing price");
    l.stores
        .clickhouse
        .reload_price_dictionaries()
        .await
        .expect("reloads");
    let stale = l
        .stores
        .clickhouse
        .read_listed_sessions(&stale_sql)
        .await
        .expect("lists");
    assert_eq!(
        stale.get(&tenant),
        Some(&vec![session]),
        "the current facts are stale"
    );
    let reprice = PendingReprice::default();
    reprice.mark();
    reprice
        .run(&l.stores, &broadcast::channel(1).0)
        .await
        .expect("re-prices the current facts");
    let repriced = read().await;
    assert!(repriced.1 > upgraded.1);
    assert_eq!(
        repriced,
        (
            scry_schema::SESSION_FACTS_VERSION,
            repriced.1,
            125,
            125_000,
            0
        )
    );
    assert!(
        !l.stores
            .clickhouse
            .read_listed_sessions(&stale_sql)
            .await
            .expect("lists")
            .contains_key(&tenant)
    );
    client
        .query("OPTIMIZE TABLE core_session_fact FINAL")
        .execute()
        .await
        .expect("merges");
    assert_eq!(
        read().await,
        repriced,
        "the re-priced row survives a physical merge"
    );
    let untouched: (u32, u64, u64, u64, u64) = client
        .query(
            "SELECT linker_version, generation, input_uncached, metered_nano_usd, \
             unpriced_line_count FROM core_session_fact FINAL WHERE tenant_id = ?",
        )
        .bind(other.to_string())
        .fetch_one()
        .await
        .expect("reads the other tenant");
    assert_eq!(
        untouched,
        (1, other_floor, 0, 0, 0),
        "the same session id in another tenant is untouched"
    );
}

// The steps read their session's current links, so a session linker's new batch queues the
// session's steps again, by the steps' own trigger.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_linkers_batch_queues_the_sessions_steps() {
    let (_database, l) = Linking::isolated().await;
    let session = SessionId::from_bytes(random().to_be_bytes());
    l.write(vec![
        l.origin.session(session, None),
        l.origin.session_end(session),
    ])
    .await;
    l.link(&settle_at_once()).await;
    let queued = queued_steps(&l.stores.postgres, l.origin.tenant_id).await;
    assert_eq!(queued, [Unit::Session(session)]);
}

// A tool call's context tokens are its result's share of the next model call's growth, so a model
// call that lands after the result's session settled queues the session's steps, and the next
// settle measures the result. Its own database, so the cursor over the calls reads no other
// test's rows.
#[tokio::test]
#[ignore = "needs the services"]
#[expect(
    clippy::too_many_lines,
    reason = "one settle before the late model call and one after it"
)]
async fn a_model_call_after_a_settled_result_queues_its_session_and_measures_the_result() {
    let database = DedicatedDatabase::new("late-context-reader");
    let l = Linking::with_stores(stores_on((*database).clone()).await);
    let Stores {
        clickhouse,
        postgres,
    } = &*l.stores;
    let tenant = l.origin.tenant_id;
    let session = SessionId::from_bytes(random().to_be_bytes());
    let client = client_on(&database);

    // A model call of 1,000 prompt tokens, then a tool call whose 100-byte result no call read yet.
    for insert in [
        format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, start_time, \
             served_model, input_uncached, output) VALUES ('{tenant}', unhex('{:032x}'), \
             '2099-12-31 23:00:00', '{harness}.transcript', unhex('{session}'), \
             '2099-12-31 23:00:00', 'late-model', 1000, 0)",
            random(),
            harness = l.origin.harness,
        ),
        format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, start_time, \
             name, kind, status) VALUES ('{tenant}', unhex('{:032x}'), '2099-12-31 23:10:00', \
             '{harness}.transcript', unhex('{session}'), '2099-12-31 23:10:00', 'Read', 'builtin', \
             'unknown')",
            random(),
            harness = l.origin.harness,
        ),
    ] {
        client.query(&insert).execute().await.expect("writes a row");
    }
    client
        .query(&format!(
            "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, \
                end_time, status, result_size_bytes) \
             SELECT tenant_id, event_id, '2099-12-31 23:20:00', stream, session_id, \
                '2099-12-31 23:20:00', 'ok', 100 FROM core_tool_call \
             WHERE tenant_id = '{tenant}'"
        ))
        .execute()
        .await
        .expect("writes the end");
    let calls = SourceTable::Core(CoreTable::LlmCall);
    let (uuid, hi) = (
        head(clickhouse, calls).await.uuid,
        block_max(clickhouse, calls).await,
    );
    postgres
        .open_linker_cursors(
            &SESSION_STEPS_ID,
            scry_query::SESSION_STEPS_VERSION,
            CoreTable::LlmCall,
            head_up_to(uuid, hi),
            BackfillStart::TableStart,
        )
        .await
        .expect("opens");
    let steps = Arc::new(LinkConsumer::session_steps());
    let context_tokens = || async {
        client
            .query(
                "SELECT context_tokens FROM core_session_step \
                 WHERE tenant_id = {tenant:UUID} AND kind = 'tool_call'",
            )
            .param("tenant", tenant.to_string())
            .fetch_all::<Option<f64>>()
            .await
            .expect("reads the stored tool call")
    };
    queue_steps(postgres, tenant, session).await;
    steps
        .settle(&l.stores, &settle_at_once())
        .await
        .expect("settles");
    assert_eq!(
        context_tokens().await,
        [None],
        "no call has read the result"
    );

    // The next model call's prompt grew by 300 tokens, all of them the result's.
    l.write(vec![l.origin.llm_call(
        EventId::from_bytes(random().to_be_bytes()),
        session,
        Some("late-model".parse().expect("valid model")),
        scry_schema::TokenBuckets {
            input_uncached: Some(1300),
            output: Some(0),
            ..scry_schema::TokenBuckets::default()
        },
    )])
    .await;
    let cursor = LinkCursor::for_consumer(&steps)
        .find(|cursor| cursor.key().table() == calls && cursor.key().pass() == CursorPass::Live)
        .expect("the consumer reads the calls");
    while cursor
        .pass(&l.stores, &fresh(), &settle_at_once())
        .await
        .expect("passes")
        == Progress::Advanced
    {}
    assert_eq!(
        queued_steps(postgres, tenant).await,
        [Unit::Session(session)]
    );
    steps
        .settle(&l.stores, &settle_at_once())
        .await
        .expect("settles");
    assert_eq!(context_tokens().await, [Some(300.0)]);
}

// A settle stores the session's steps as a batch under its header, then deletes the batches it
// superseded; and once the session's rows are gone, as after a replay emptied it, the next
// settle's header names no step and no older step is left. Its own database, so no other test's
// entry settles with it.
#[tokio::test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
async fn a_sessions_steps_are_stored_per_settle_and_an_emptied_session_stores_none() {
    let database = DedicatedDatabase::new("session-steps");
    let l = Linking::on(stores_on((*database).clone()).await).await;
    let session = SessionId::from_bytes(random().to_be_bytes());
    let client = client_on(&database);
    write_hook_run(&client, l.origin.tenant_id, session).await;
    let consumer = Arc::new(LinkConsumer::session_steps());
    let store = || async {
        queue_steps(&l.stores.postgres, l.origin.tenant_id, session).await;
        consumer.settle(&l.stores, &settle_at_once()).await
    };

    // Each settle's header supersedes the batch before it, which the settle then deletes.
    store().await.expect("settles");
    store().await.expect("settles");
    let StepBatches { steps, headers } = step_batches(&client, l.origin.tenant_id).await;
    let [_, newest] = headers.as_slice() else {
        panic!("one header per settle, not {headers:?}");
    };
    assert_eq!(steps, [(*newest, 1)], "only the newest batch is left");

    client
        .query("DELETE FROM core_hook_run WHERE tenant_id = {tenant:UUID}")
        .param("tenant", l.origin.tenant_id.to_string())
        .execute()
        .await
        .expect("deletes");
    store().await.expect("settles");
    let StepBatches { steps, headers } = step_batches(&client, l.origin.tenant_id).await;
    assert_eq!(headers.len(), 3);
    assert_eq!(steps, [], "the empty newest batch leaves no step");
}

// A settle pass whose delete fails after its batches' headers landed fails, and the session's next
// batch deletes the batches it supersedes, the one the failed delete left included. A projection on
// the table refuses the delete and lets the insert through. Its own database, so no other test's
// entry settles with it.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_failed_delete_of_superseded_steps_fails_the_pass_and_the_next_batch_deletes() {
    let database = DedicatedDatabase::new("steps-delete-retry");
    let l = Linking::on(stores_on((*database).clone()).await).await;
    let session = SessionId::from_bytes(random().to_be_bytes());
    let tenant = l.origin.tenant_id;
    let client = client_on(&database);
    write_hook_run(&client, tenant, session).await;
    let consumer = Arc::new(LinkConsumer::session_steps());
    let store = || async {
        queue_steps(&l.stores.postgres, tenant, session).await;
        consumer.settle(&l.stores, &settle_at_once()).await
    };

    // A first batch, then a second whose header lands and whose delete fails.
    store().await.expect("settles");
    client
        .query(
            "ALTER TABLE core_session_step \
             ADD PROJECTION by_generation (SELECT session_id, generation ORDER BY generation)",
        )
        .execute()
        .await
        .expect("adds a projection");
    match store().await {
        Err(PassError::LinkUnits {
            last_error: LinkUnitError::StoreSessions(StoreSessionsError::DeleteSuperseded(_)),
            ..
        }) => {}
        other => panic!("the delete fails, not {other:?}"),
    }
    let StepBatches { steps, headers } = step_batches(&client, tenant).await;
    assert_eq!(headers.len(), 2, "the second header landed");
    assert_eq!(steps.len(), 2, "the first batch is left");

    // The next batch deletes both older ones.
    client
        .query("ALTER TABLE core_session_step DROP PROJECTION by_generation")
        .execute()
        .await
        .expect("drops the projection");
    store().await.expect("settles");
    assert_eq!(queued_steps(&l.stores.postgres, tenant).await, []);
    let StepBatches { steps, headers } = step_batches(&client, tenant).await;
    let [.., newest] = headers.as_slice() else {
        panic!("one header per batch, not {headers:?}");
    };
    assert_eq!(steps, [(*newest, 1)], "only the newest batch is left");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn linking_a_unit_twice_writes_its_batch_once() {
    let (_database, l) = Linking::isolated().await;
    let session = SessionId::from_bytes(random().to_be_bytes());
    l.write(vec![
        l.origin.session(session, None),
        l.origin.session_end(session),
    ])
    .await;
    l.enqueue(&settle_at_once()).await;

    // A settle pass that dies between inserting its batch and dequeuing the entry.
    let Stores {
        clickhouse,
        postgres,
    } = &*l.stores;
    let [entry] = <[_; 1]>::try_from(
        postgres
            .due(
                &l.linker,
                1,
                later(),
                SettleRule::Idle(Duration::ZERO),
                usize::MAX,
                100,
            )
            .await
            .expect("reads the queue"),
    )
    .expect("one entry");
    let rows = clickhouse
        .read_unit(
            l.origin.tenant_id,
            Unit::Session(session),
            &[CoreTable::Session, CoreTable::SessionEnd],
        )
        .await
        .expect("reads");
    let _inserted = clickhouse
        .insert_links(entry.settle(&rows), &[])
        .await
        .expect("inserts");

    // The next pass links it again under the same generation, and the token drops the copy.
    l.link(&settle_at_once()).await;
    assert_eq!(l.batches(session).await, [2]);
    assert_eq!(l.queued().await, 0);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_late_row_relinks_its_unit_at_a_higher_unit_version() {
    let (_database, l) = Linking::isolated().await;
    let session = SessionId::from_bytes(random().to_be_bytes());
    l.write(vec![l.origin.session(session, None)]).await;
    l.link(&settle_at_once()).await;
    assert_eq!(l.batches(session).await, [1]);

    l.write(vec![l.origin.session_end(session)]).await;
    l.link(&settle_at_once()).await;
    assert_eq!(l.batches(session).await, [1, 2]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn an_unsettled_unit_is_not_linked() {
    let (_database, l) = Linking::isolated().await;
    let session = SessionId::from_bytes(random().to_be_bytes());
    l.write(vec![l.origin.session(session, None)]).await;

    // No end fact, and its row is younger than the idle timeout.
    l.link(&ServerConfig::default()).await;
    assert_eq!(l.batches(session).await, [0_u64; 0]);
    assert_eq!(l.queued().await, 1, "queued, waiting to settle");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_late_parent_relinks_its_child_and_a_late_grandparent_both() {
    let (_database, l) = Linking::isolated().await;
    let [child, parent, grandparent] =
        [(); 3].map(|()| SessionId::from_bytes(random().to_be_bytes()));
    let config = settle_at_once();

    l.write(vec![l.origin.session(child, Some(parent))]).await;
    l.link(&config).await;
    assert_eq!(l.batches(child).await, [1]);

    // Each batch read the unit's row and the sessions above it.
    l.write(vec![l.origin.session(parent, Some(grandparent))])
        .await;
    l.link(&config).await;
    assert_eq!(l.batches(child).await, [1, 2]);
    assert_eq!(l.batches(parent).await, [1]);

    l.write(vec![l.origin.session(grandparent, None)]).await;
    l.link(&config).await;
    assert_eq!(l.batches(child).await, [1, 2, 3]);
    assert_eq!(l.batches(parent).await, [1, 2]);
    assert_eq!(l.batches(grandparent).await, [1]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_metric_route_answers_404_for_an_unknown_metric_and_400_for_a_query_it_refuses() {
    let app = app(site_tenant()).await;
    count_usage(&app, site_tenant()).await;
    let answer = |query: &'static str| {
        let app = Arc::clone(&app);
        async move {
            let request = Request::get(format!("/api/v0/metrics/{query}"))
                .body(Body::empty())
                .expect("a valid request");
            let response = router(app)
                .oneshot(request)
                .await
                .expect("the router is infallible");
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("reads the body");
            let json: serde_json::Value = serde_json::from_slice(&body).expect("JSON");
            (status, json)
        }
    };
    assert_eq!(
        answer("test.none?from=2026-01-01T00:00:00Z&to=2026-01-02T00:00:00Z")
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    for (query, detail) in [
        (
            "scry.tokens?from=2026-01-01T00:00:00Z&to=2026-01-02T00:00:00Z&filter=nope:x",
            "`filter` names `nope`, but metric `scry.tokens` has no such dimension",
        ),
        (
            "scry.tokens?from=2026-01-01T00:00:00Z&to=2026-01-02T00:00:00Z&order=cost",
            "`order` names `cost`, but metric `scry.tokens` has no such value",
        ),
        (
            "scry.tokens?from=2026-01-01T00:00:00Z&to=2026-01-02T00:00:00Z&order=tokens&bucket=1h",
            "`order` takes no `bucket`",
        ),
        (
            "scry.tokens?from=2026-01-01T00:00:00Z&to=2026-01-02T00:00:00Z&time_zone=Mars%2FOlympus",
            "`time_zone` must be one of this install's time zones (`UTC`, `America/Los_Angeles`), \
             not `Mars/Olympus`",
        ),
    ] {
        let (status, problem) = answer(query).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
        assert_eq!(problem["detail"], detail, "{query}");
    }

    // A table that keeps no dimension and a day bucket in a zone both run.
    let (status, table) = answer(
        "scry.tokens?from=2026-01-01T00:00:00Z&to=2026-01-02T00:00:00Z&group_by=&order=tokens",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{table}");
    assert_eq!(table["dimensions"], serde_json::json!([]));
    assert_eq!(table["bucket"], serde_json::Value::Null);
    let (status, daily) = answer(
        "scry.tokens?from=2026-01-01T00:00:00Z&to=2026-01-02T00:00:00Z&bucket=1d\
         &time_zone=America%2FLos_Angeles&group_by=kind",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{daily}");
    assert_eq!(
        daily["bucket"],
        serde_json::json!({ "count": 1, "unit": "day", "time_zone": "America/Los_Angeles" })
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_live_feed_is_open_until_its_client_leaves() {
    let app = app(site_tenant()).await;
    let open = async || {
        let request = Request::get("/api/v0/live").body(Body::empty());
        router(Arc::clone(&app))
            .oneshot(request.expect("a valid request"))
            .await
            .expect("the router is infallible")
    };
    let (first, second) = (open().await, open().await);
    assert_eq!(*app.open_feeds.borrow(), 2);
    drop(first);
    assert_eq!(*app.open_feeds.borrow(), 1);
    drop(second);
    assert_eq!(*app.open_feeds.borrow(), 0);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn responses_are_compressed_as_the_request_accepts_and_the_live_feed_streams_unencoded() {
    let (live, live_rx) = broadcast::channel(1);
    let mut app = Arc::into_inner(app(site_tenant()).await).expect("no other owner");
    let (feed, recorder) = live::record(live_rx, 1);
    tokio::spawn(recorder);
    app.live = feed;
    let app = Arc::new(app);
    let get = |uri: &str, accept_encoding: Option<&str>| {
        let mut request = Request::get(uri);
        if let Some(accept_encoding) = accept_encoding {
            request = request.header(header::ACCEPT_ENCODING, accept_encoding);
        }
        router(Arc::clone(&app)).oneshot(request.body(Body::empty()).expect("a valid request"))
    };

    // The API and the app take the best encoding the request accepts, and none when it accepts
    // none; the API sets no cache header, and the app's shell revalidates.
    let chrome_and_firefox = "gzip, deflate, br, zstd";
    let safari = "gzip, deflate, br";
    for (uri, accept_encoding, encoding, cache_control) in [
        (
            "/api/v0/openapi.json",
            Some(chrome_and_firefox),
            Some("zstd"),
            None,
        ),
        ("/api/v0/openapi.json", Some(safari), Some("br"), None),
        ("/api/v0/openapi.json", Some("gzip"), Some("gzip"), None),
        ("/api/v0/openapi.json", None, None, None),
        (
            "/sessions/abc",
            Some(chrome_and_firefox),
            Some("zstd"),
            Some("no-cache"),
        ),
        ("/sessions/abc", None, None, Some("no-cache")),
    ] {
        let response = get(uri, accept_encoding)
            .await
            .expect("the router is infallible");
        assert_eq!(response.status(), StatusCode::OK, "{uri}");
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_ENCODING)
                .map(|value| value.to_str().expect("ASCII")),
            encoding,
            "{uri} {accept_encoding:?}"
        );
        assert_eq!(
            response
                .headers()
                .get(header::CACHE_CONTROL)
                .map(|value| value.to_str().expect("ASCII")),
            cache_control,
            "{uri}"
        );
    }

    // MCP's answers are one JSON body each, compressed like the API's.
    let list_tools = Request::post("/mcp")
        .header(header::HOST, "127.0.0.1")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream")
        .header(header::ACCEPT_ENCODING, "gzip")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        ))
        .expect("a valid request");
    let response = router(Arc::clone(&app))
        .oneshot(list_tools)
        .await
        .expect("the router is infallible");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_ENCODING], "gzip");

    // The live feed is never encoded, since an encoder holds events back until its buffer fills.
    let response = get("/api/v0/live", Some(chrome_and_firefox))
        .await
        .expect("the router is infallible");
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );
    assert_eq!(response.headers().get(header::CONTENT_ENCODING), None);
    assert_eq!(response.headers()["x-accel-buffering"], "no");
    live.send(LiveEvent::NormalizerProgress(NormalizerProgress {
        normalizer: "test.n".to_owned(),
        raw_table: "raw_otel_logs".to_owned(),
        done_hi: 1,
    }))
    .expect("the feed subscribed");
    let mut frames = response.into_body().into_data_stream();
    let frame = tokio::time::timeout(Duration::from_secs(5), frames.next())
        .await
        .expect("the event arrives while the stream stays open")
        .expect("the stream is open")
        .expect("a readable frame");
    // Each event carries its id, which a reconnecting feed sends back.
    let frame = String::from_utf8(frame.to_vec()).expect("UTF-8");
    let (id, data) = frame.split_once('\n').expect("an id line, then the data");
    assert!(id.starts_with("id: "), "{frame}");
    assert!(
        data.starts_with(r#"data: {"kind":"normalizer_progress""#),
        "{frame}"
    );
}

/// What `GET uri` answers on `app`: its status, its headers and its body as text.
pub(crate) async fn get_text(
    app: &Arc<App>,
    uri: &str,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let request = Request::get(uri)
        .body(Body::empty())
        .expect("a valid request");
    let response = router(Arc::clone(app))
        .oneshot(request)
        .await
        .expect("the router is infallible");
    let (status, headers) = (response.status(), response.headers().clone());
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("reads the body");
    let text = String::from_utf8(bytes.to_vec()).expect("UTF-8");
    (status, headers, text)
}

/// Sends `method` `uri` with the JSON `body` to the app's router, and returns the status, the
/// `Location` header and the body as JSON (null when empty); a refusal's body is a problem.
pub(crate) async fn send(
    app: &Arc<App>,
    method: &str,
    uri: &str,
    body: Option<&str>,
) -> (StatusCode, Option<String>, serde_json::Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_owned())))
        .expect("a valid request");
    let response = router(Arc::clone(app))
        .oneshot(request)
        .await
        .expect("the router is infallible");
    let status = response.status();
    let location = response
        .headers()
        .get(header::LOCATION)
        .map(|value| value.to_str().expect("ASCII").to_owned());
    if status.is_client_error() {
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/problem+json",
            "{method} {uri}"
        );
    }
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("reads the body");
    let json = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("JSON")
    };
    (status, location, json)
}

/// The server's own time as SQL: it tells by its clock what is old or still runs, and the
/// database's can differ.
#[expect(
    clippy::disallowed_methods,
    reason = "a row of now, as the server under test reads it"
)]
pub(crate) fn server_now() -> String {
    format!(
        "fromUnixTimestamp64Milli({})",
        Utc::now().timestamp_millis()
    )
}

/// `at` as RFC 3339 text in UTC, to the second, as a request names an instant.
pub(crate) fn rfc3339(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_price_and_mapping_routes_add_rows_and_refuse_bad_fields_and_tokens() {
    let app = app(TenantId::from_uuid(Uuid::from_u128(random()))).await;
    let model = format!("m-route-{}", hex());
    let price = |model: &str, bucket: &str| {
        format!(
            r#"{{"model":"{model}","bucket":"{bucket}","speed":"standard","service_tier":"","region":"","prompt_tier":"base","effective_from":null,"nano_usd_per_mtok":1000}}"#
        )
    };

    let (status, location, row) = send(
        &app,
        "POST",
        "/api/v0/prices",
        Some(&price(&model, "output")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        (&row["model"], &row["origin"]),
        (&serde_json::json!(model), &serde_json::json!("user"))
    );
    let id = row["id"].as_str().expect("an id").to_owned();
    let read_back = format!("/api/v0/prices?page_token={id}&limit=1");
    assert_eq!(location.as_deref(), Some(read_back.as_str()));
    let (status, _, page) = send(&app, "GET", &read_back, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["items"][0]["id"], serde_json::json!(id));

    // A blank model is a field error; a bucket no price names, or a body that isn't JSON, a bad request.
    assert_eq!(
        send(&app, "POST", "/api/v0/prices", Some(&price(" ", "output")))
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        send(
            &app,
            "POST",
            "/api/v0/prices",
            Some(&price(&model, "audio"))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        send(&app, "POST", "/api/v0/prices", Some("{")).await.0,
        StatusCode::BAD_REQUEST
    );
    // A token that isn't a row id is a bad request, never a failed query.
    for list in ["/api/v0/prices", "/api/v0/model-aliases"] {
        let uri = format!("{list}?page_token=9223372036854775808");
        assert_eq!(
            send(&app, "GET", &uri, None).await.0,
            StatusCode::BAD_REQUEST,
            "{uri}"
        );
    }

    let mapping = |alias: &str, model: &str| {
        format!(r#"{{"alias":"{alias}","model":"{model}","effective_from":"2026-01-01"}}"#)
    };
    let (status, location, row) = send(
        &app,
        "POST",
        "/api/v0/model-aliases",
        Some(&mapping(&format!("{model}-alias"), &model)),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(row["effective_from"], serde_json::json!("2026-01-01"));
    let id = row["id"].as_str().expect("an id");
    assert_eq!(
        location,
        Some(format!("/api/v0/model-aliases?page_token={id}&limit=1"))
    );
    assert_eq!(
        send(
            &app,
            "POST",
            "/api/v0/model-aliases",
            Some(&mapping(&model, &model))
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_price_page_hands_on_the_next_rows_id_and_the_largest_exact_price_is_taken() {
    let app = app(TenantId::from_uuid(Uuid::from_u128(random()))).await;
    let model = format!("m-route-{}", hex());
    let price = |model: &str, bucket: &str, nano_usd_per_mtok: u64| {
        format!(
            r#"{{"model":"{model}","bucket":"{bucket}","speed":"standard","service_tier":"","region":"","prompt_tier":"base","effective_from":null,"nano_usd_per_mtok":{nano_usd_per_mtok}}}"#
        )
    };
    // Two rows: a page of one starting at the later hands on the earlier's id, which reads it.
    let (_, _, earlier) = send(
        &app,
        "POST",
        "/api/v0/prices",
        Some(&price(&model, "output", 1000)),
    )
    .await;
    let (_, _, later) = send(
        &app,
        "POST",
        "/api/v0/prices",
        Some(&price(&model, "input_uncached", 1000)),
    )
    .await;
    let (earlier, later) = (&earlier["id"], &later["id"]);
    let (_, _, page) = send(
        &app,
        "GET",
        &format!(
            "/api/v0/prices?page_token={}&limit=1",
            later.as_str().expect("an id")
        ),
        None,
    )
    .await;
    assert_eq!(
        (&page["items"][0]["id"], &page["next_page_token"]),
        (later, earlier)
    );
    let (status, _, next) = send(
        &app,
        "GET",
        &format!(
            "/api/v0/prices?page_token={}&limit=1",
            earlier.as_str().expect("an id")
        ),
        None,
    )
    .await;
    assert_eq!((status, &next["items"][0]["id"]), (StatusCode::OK, earlier));

    // The largest price a JavaScript number holds exactly is taken, one more is refused.
    let largest = 9_007_199_254_740_991_u64;
    assert_eq!(
        send(
            &app,
            "POST",
            "/api/v0/prices",
            Some(&price(&model, "cache_read", largest))
        )
        .await
        .0,
        StatusCode::CREATED
    );
    assert_eq!(
        send(
            &app,
            "POST",
            "/api/v0/prices",
            Some(&price(&model, "cache_read", largest + 1))
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_hosts_person_maps_the_host_from_git_only_where_nothing_does_and_from_config_always() {
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app(tenant).await;
    let host = HostId::from_uuid(Uuid::from_u128(random()));
    let person = |email: &str| email.parse::<Person>().expect("a valid person");
    // The name of the person the host maps to.
    let on_host = scry_feature_usage_cost::Identity::Host(host);
    let hosts_person = async || {
        app.stores
            .postgres
            .fetch(tenant, &scry_feature_usage_cost::list_people())
            .await
            .expect("reads the people")
            .into_iter()
            .filter(|person| person.identities.contains(&on_host))
            .map(|person| person.name.as_str().to_owned())
            .collect::<Vec<_>>()
    };
    let record = async |person: HostPerson| {
        record_host_person(&app.stores, tenant, host, &person)
            .await
            .expect("records the host's person");
    };

    record(HostPerson::FromGit(person("ada@example.com"))).await;
    assert_eq!(hosts_person().await, ["ada@example.com"]);
    record(HostPerson::FromGit(person("bob@example.com"))).await;
    assert_eq!(hosts_person().await, ["ada@example.com"]);
    record(HostPerson::Configured(person("cy@example.com"))).await;
    assert_eq!(hosts_person().await, ["cy@example.com"]);
    // The person a `scry.person` names already stays theirs: no second Ada.
    record(HostPerson::Configured(person("ada@example.com"))).await;
    assert_eq!(hosts_person().await, ["ada@example.com"]);
    let people = app
        .stores
        .postgres
        .fetch(tenant, &scry_feature_usage_cost::list_people())
        .await
        .expect("reads the people");
    assert_eq!(people.len(), 2, "Ada and Cy, once each");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn seeding_the_prices_fills_an_empty_database_with_the_catalogs_prices_and_models() {
    // An empty price history, so the seed's rows are the only ones.
    let database = DedicatedDatabase::new("seed");
    let stores = stores_on(database.clone()).await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    seed_prices(&stores, tenant).await.expect("seeds");
    let count = async |table: &str| {
        let query: CompiledQuery<serde_json::Value> =
            CompiledQuery::new(format!("SELECT count(*) AS n FROM {table}"), Vec::new());
        stores
            .postgres
            .fetch(tenant, &query)
            .await
            .expect("counts")
            .first()
            .and_then(|row| row["n"].as_u64())
            .expect("a count")
    };
    let catalog = price_catalog().models();
    let prices: usize = catalog.iter().map(|model| model.prices.len()).sum();
    // A model row holds a context window or a long-prompt size; a model with neither has none.
    let models = catalog
        .iter()
        .filter(|model| {
            model.context_window_tokens.is_some() || model.long_prompt_above_tokens.is_some()
        })
        .count();
    assert_eq!(
        (count("prices").await, count("models").await),
        (
            u64::try_from(prices).expect("fits"),
            u64::try_from(models).expect("fits")
        )
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_people_routes_add_merge_and_remove_a_person_by_id() {
    let app = app(TenantId::from_uuid(Uuid::from_u128(random()))).await;
    let host = Uuid::from_u128(random()).to_string();
    let body = |name: &str, identities: &str| {
        format!(r#"{{"name":"{name}","identities":[{identities}]}}"#)
    };
    let email = r#"{"identity_kind":"email","identity":" ada@example.com "}"#;
    let on_host = format!(r#"{{"identity_kind":"host","identity":"{host}"}}"#);

    // Added with its identities trimmed, at an id path; listed.
    let (status, location, ada) =
        send(&app, "POST", "/api/v0/people", Some(&body("Ada", email))).await;
    assert_eq!(status, StatusCode::CREATED);
    let id = ada["id"].as_str().expect("an id").to_owned();
    let path = format!("/api/v0/people/{id}");
    assert_eq!(location.as_deref(), Some(path.as_str()));
    assert_eq!(
        ada["identities"],
        serde_json::json!([{ "identity_kind": "email", "identity": "ada@example.com" }])
    );
    let (_, _, list) = send(&app, "GET", "/api/v0/people", None).await;
    assert_eq!(list["items"], serde_json::json!([ada]));

    // A host id in another spelling is stored as the calls' `host` holds it.
    let upper_host = format!(
        r#"{{"identity_kind":"host","identity":"{}"}}"#,
        host.to_uppercase()
    );
    let (_, _, ada_lovelace) = send(
        &app,
        "POST",
        "/api/v0/people",
        Some(&body("A. Lovelace", &upper_host)),
    )
    .await;
    assert_eq!(
        ada_lovelace["identities"],
        serde_json::json!([{ "identity_kind": "host", "identity": host }])
    );

    // Another person's identity moves to Ada with a PUT, which merges them; the name changes too.
    let (status, _, merged) = send(
        &app,
        "PUT",
        &path,
        Some(&body("Ada Lovelace", &format!("{email},{on_host}"))),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(merged["name"], serde_json::json!("Ada Lovelace"));
    assert_eq!(merged["identities"].as_array().map(Vec::len), Some(2));
    let other = format!(
        "/api/v0/people/{}",
        ada_lovelace["id"].as_str().expect("an id")
    );
    let (_, _, emptied) = send(&app, "GET", &other, None).await;
    assert_eq!(emptied["identities"], serde_json::json!([]));

    // A PUT that leaves an identity out takes it from them.
    let (status, _, host_only) =
        send(&app, "PUT", &path, Some(&body("Ada Lovelace", &on_host))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        host_only["identities"],
        serde_json::json!([{ "identity_kind": "host", "identity": host }])
    );
    assert_eq!(send(&app, "GET", &path, None).await.2, host_only);

    // A blank name or identity, or a host that isn't a host id, is a field error.
    for refused in [
        body(" ", email),
        body("Ada", r#"{"identity_kind":"email","identity":"  "}"#),
        body("Ada", r#"{"identity_kind":"host","identity":"h-1"}"#),
    ] {
        assert_eq!(
            send(&app, "PUT", &path, Some(&refused)).await.0,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{refused}"
        );
    }
    // An unknown kind doesn't parse; a path that isn't an id names no one.
    assert_eq!(
        send(
            &app,
            "POST",
            "/api/v0/people",
            Some(&body("Ada", r#"{"identity_kind":"team","identity":"t"}"#))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        send(&app, "GET", "/api/v0/people/ada@example.com", None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );

    assert_eq!(
        send(&app, "DELETE", &path, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        send(&app, "DELETE", &path, None).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_persons_put_replaces_the_identities_a_concurrent_write_gave_them() {
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app(tenant).await;
    let (_, _, ada) = send(
        &app,
        "POST",
        "/api/v0/people",
        Some(r#"{"name":"Ada","identities":[]}"#),
    )
    .await;
    let id = ada["id"].as_str().expect("an id").to_owned();

    // A write that holds Ada's row, gives her an email, and commits once another write waits on
    // it, or fails when none does within five seconds; its id marks it in `pg_stat_activity`.
    // A transaction reads one `pg_stat_activity` snapshot until it clears it.
    let marker = format!("{:032x}", random());
    let holder = scry_query::Statement::new(
        format!(
            "DO $$ /* {marker} */ BEGIN \
             PERFORM 1 FROM people WHERE person_id = '{id}'::uuid FOR UPDATE; \
             INSERT INTO person_identities (tenant_id, identity_kind, identity, person_id) \
             VALUES (current_setting('scry.tenant')::uuid, 'email', 'a@example.com', '{id}'::uuid); \
             FOR _ IN 1..500 LOOP \
                 PERFORM pg_stat_clear_snapshot(); \
                 IF EXISTS (SELECT 1 FROM pg_stat_activity \
                     WHERE pg_backend_pid() = ANY (pg_blocking_pids(pid))) THEN RETURN; END IF; \
                 PERFORM pg_sleep(0.01); \
             END LOOP; \
             RAISE EXCEPTION 'no write waited on the holder'; \
             END $$"
        ),
        Vec::new(),
    );
    let holding = tokio::spawn({
        let app = Arc::clone(&app);
        async move { app.stores.postgres.execute(tenant, &holder).await }
    });
    let is_holding: CompiledQuery<serde_json::Value> = CompiledQuery::new(
        "SELECT pid FROM pg_stat_activity WHERE wait_event = 'PgSleep' AND query LIKE $1",
        vec![scry_query::Param::new(
            "marker",
            scry_query::ParamValue::Text(format!("%{marker}%")),
        )],
    );
    let is_waiting = async {
        while app
            .stores
            .postgres
            .fetch(tenant, &is_holding)
            .await
            .expect("reads the activity")
            .is_empty()
        {
            // test-wait: poll the blocking database session until the deadline.
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), is_waiting)
        .await
        .expect("the holding write reaches its wait within ten seconds, so it hasn't failed");

    // The PUT starts while the email is uncommitted, and still replaces it once it lands.
    let path = format!("/api/v0/people/{id}");
    let (status, _, replaced) = send(
        &app,
        "PUT",
        &path,
        Some(
            r#"{"name":"Ada","identities":[{"identity_kind":"email","identity":"b@example.com"}]}"#,
        ),
    )
    .await;
    holding
        .await
        .expect("the write ran")
        .expect("the write succeeds");
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        replaced["identities"],
        serde_json::json!([{ "identity_kind": "email", "identity": "b@example.com" }])
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn sharing_an_account_takes_it_from_its_person_and_the_set_replaces_the_last() {
    let app = app(TenantId::from_uuid(Uuid::from_u128(random()))).await;
    let body = |name: &str, identities: &str| {
        format!(r#"{{"name":"{name}","identities":[{identities}]}}"#)
    };
    // Sharing an account takes it from its person; the set replaces the last one.
    let (_, _, pat) = send(
        &app,
        "POST",
        "/api/v0/people",
        Some(&body(
            "Pat",
            r#"{"identity_kind":"account","identity":"a-1"}"#,
        )),
    )
    .await;
    let shared = "/api/v0/shared-accounts";
    let (status, _, accounts) = send(
        &app,
        "PUT",
        shared,
        Some(r#"{"accounts":["a-2"," a-1 ","a-1"]}"#),
    )
    .await;
    assert_eq!(
        (status, &accounts),
        (
            StatusCode::OK,
            &serde_json::json!({ "accounts": ["a-1", "a-2"] })
        )
    );
    let pat = format!("/api/v0/people/{}", pat["id"].as_str().expect("an id"));
    assert_eq!(
        send(&app, "GET", &pat, None).await.2["identities"],
        serde_json::json!([])
    );
    send(&app, "PUT", shared, Some(r#"{"accounts":["a-2"]}"#)).await;
    assert_eq!(
        send(&app, "GET", shared, None).await.2,
        serde_json::json!({ "accounts": ["a-2"] })
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_usage_sessions_route_ranks_sessions_or_trees_by_spend_and_refuses_a_bad_range() {
    let database = DedicatedDatabase::new("usage-sessions");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    write_ranked_sessions(&app, &client_on(&database), tenant).await;
    count_calls(&app, &client_on(&database), tenant).await;
    let sessions = "/api/v0/usage/sessions?from=2026-11-01T00:00:00Z";
    for (query, field) in [
        ("&to=2026-11-02T00:00:00Z&limit=0", "limit"),
        ("&to=2026-11-02T00:00:00Z&limit=101", "limit"),
        ("&to=2026-11-01T00:00:00Z", "to"),
        ("&to=2026-10-31T00:00:00Z", "to"),
    ] {
        let (status, _, problem) = send(&app, "GET", &format!("{sessions}{query}"), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {problem}");
        assert!(
            problem["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains(&format!("`{field}`"))),
            "{query}: {problem}"
        );
    }

    // A range with no call lists nothing, by session or by tree.
    for query in ["", "&tree=true"] {
        let (status, _, page) = send(
            &app,
            "GET",
            &format!("{sessions}&to=2026-11-01T09:00:00Z{query}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{query}: {page}");
        assert_eq!(page["items"], serde_json::json!([]));
        assert_eq!(page["total_usd"], page["omitted_usd"]);
        assert_eq!(page["total_usd"]["unknown"], "0.000000000000000");
        assert!(page["table"].is_string());
        assert_eq!(page["next_page_token"], serde_json::Value::Null);
    }

    // Each answer's sessions, costliest first.
    let ranked = async |query: &str| {
        let (status, _, page) = send(
            &app,
            "GET",
            &format!("{sessions}&to=2026-11-02T00:00:00Z{query}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{query}: {page}");
        page
    };
    let order = |page: &serde_json::Value| -> Vec<String> {
        page["items"]
            .as_array()
            .expect("a list")
            .iter()
            .map(|item| item["session_id"].as_str().expect("an id").to_owned())
            .collect()
    };
    let ids = [21, 22, 23, 24].map(|n| hex_id_for(tenant, n));
    let [root, child, plan, unknown] = ids.each_ref().map(String::as_str);
    for (query, expected) in [
        ("", [unknown, plan, root, child]),
        ("&rank_by=total", [unknown, plan, root, child]),
        ("&rank_by=spent", [root, child, plan, unknown]),
        ("&rank_by=plan_value", [plan, root, child, unknown]),
    ] {
        assert_eq!(order(&ranked(query).await), expected, "{query}");
    }

    // A tree's row carries the root's own cost and the tree's rebuild cost beside its total.
    let trees = ranked("&tree=true&rank_by=spent").await;
    assert_eq!(order(&trees), [root, plan, unknown]);
    let kinds = |metered: u64| {
        serde_json::json!({
            "included": 0,
            "overflow": 0,
            "metered": metered,
            "unknown": 0,
        })
    };
    let root_tree = &trees["items"][0];
    assert_eq!(
        (
            &root_tree["cost_estimated_nano_usd"],
            &root_tree["tree"]["own_cost_estimated_nano_usd"],
            &root_tree["tree"]["cache_rebuild_nano_usd"],
            &root_tree["tree"]["child_session_count"],
        ),
        (
            &kinds(4_000_000_000),
            &kinds(3_000_000_000),
            &kinds(1_000_000_000),
            &serde_json::json!(1),
        )
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_usage_work_route_ranks_each_kind_of_group_and_refuses_a_bad_query() {
    let database = DedicatedDatabase::new("usage-work");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    let client = client_on(&database);
    write_ranked_sessions(&app, &client, tenant).await;
    write_linked_pull_request(&client, tenant).await;
    count_calls(&app, &client, tenant).await;
    let work = "/api/v0/usage/work?from=2026-11-01T00:00:00Z&to=2026-11-02T00:00:00Z";
    for (query, named) in [
        ("&group_by=repository&limit=0", "`limit`"),
        ("&group_by=repository&limit=101", "`limit`"),
        ("", "`group_by`"),
        ("&group_by=folder", "`folder`"),
    ] {
        let (status, _, problem) = send(&app, "GET", &format!("{work}{query}"), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {problem}");
        assert!(
            problem["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains(named)),
            "{query}: {problem}"
        );
    }

    let read = async |query: &str| {
        let (status, _, mut answer) = send(&app, "GET", &format!("{work}{query}"), None).await;
        assert_eq!(status, StatusCode::OK, "{query}: {answer}");
        check_work_page(query, &mut answer);
        answer
    };
    let cost = |included: u64, metered: u64, unknown: u64| serde_json::json!({ "included": included, "overflow": 0, "metered": metered, "unknown": unknown });
    // Each kind of group names only its own keys; the calls that led to no pull request are one
    // group with none. By the total, the default, those calls' $50 outrank #7's $4; by money spent,
    // #7's $4 outranks their nothing.
    let pull_request = serde_json::json!({
        "kind": "pull_request",
        "repository": "github.com/org/repo",
        "branch": "main",
        "pull_request": {
            "url": "https://github.com/Org/Repo/pull/7",
            "number": 7,
            "title": "Seven",
        },
        "session_count": 1,
        "cost_estimated_nano_usd": cost(0, 4_000_000_000, 0),
        "unpriced_line_count": 0,
    });
    let no_pull_request = serde_json::json!({
        "kind": "no_pull_request",
        "session_count": 2,
        "cost_estimated_nano_usd": cost(20_000_000_000, 0, 30_000_000_000),
        "unpriced_line_count": 0,
    });
    assert_eq!(
        read("&group_by=pull_request").await,
        serde_json::json!({
            "items": [no_pull_request.clone(), pull_request.clone()],
            "is_truncated": false,
        })
    );
    assert_eq!(
        read("&group_by=pull_request&rank_by=spent").await,
        serde_json::json!({ "items": [pull_request, no_pull_request], "is_truncated": false })
    );
    assert_eq!(
        read("&group_by=branch&repository=github.com/Org/Repo").await,
        serde_json::json!({
            "items": [{
                "kind": "branch",
                "repository": "github.com/org/repo",
                "branch": "main",
                "session_count": 1,
                "cost_estimated_nano_usd": cost(0, 4_000_000_000, 0),
                "unpriced_line_count": 0,
            }],
            "is_truncated": false,
        })
    );
    // A list cut at its limit says so.
    assert_eq!(
        read("&group_by=repository&rank_by=plan_value&limit=1").await,
        serde_json::json!({
            "items": [{
                "kind": "repository",
                "repository": null,
                "session_count": 2,
                "cost_estimated_nano_usd": cost(20_000_000_000, 0, 30_000_000_000),
                "unpriced_line_count": 0,
            }],
            "is_truncated": true,
        })
    );
}

fn check_work_page(query: &str, answer: &mut serde_json::Value) {
    let exact = |included: u64, metered: u64, unknown: u64| {
        serde_json::json!({
            "included": format!("{included}.000000000000000"),
            "metered": format!("{metered}.000000000000000"),
            "overflow": "0.000000000000000",
            "unknown": format!("{unknown}.000000000000000"),
        })
    };
    let fields = answer.as_object_mut().expect("a page");
    assert!(fields.remove("table").expect("count").is_string());
    assert_eq!(
        fields.remove("total_usd").expect("total"),
        if query.contains("repository=") {
            exact(0, 4, 0)
        } else {
            exact(20, 4, 30)
        }
    );
    let token = fields.remove("next_page_token").expect("continuation");
    assert_eq!(token.is_string(), query.contains("limit=1"));
    assert_eq!(
        fields.remove("omitted_usd").expect("outside this page"),
        if token.is_string() {
            exact(0, 4, 0)
        } else {
            exact(0, 0, 0)
        }
    );
    for row in answer["items"].as_array_mut().expect("groups") {
        let dollars = |name: &str| {
            row["cost_estimated_nano_usd"][name]
                .as_u64()
                .expect("money")
                / 1_000_000_000
        };
        let expected = exact(dollars("included"), dollars("metered"), dollars("unknown"));
        assert_eq!(
            row.as_object_mut().expect("row").remove("cost_usd"),
            Some(expected)
        );
    }
}

/// Seed the test tenant's copies from the same rows as an upgrade, without
/// replacing any other tenant's table in a shared database.
pub(crate) async fn count_calls(app: &App, client: &clickhouse::Client, tenant: TenantId) {
    let (_, seed) =
        include_str!("../../store/migrations/clickhouse/20270101230356_call_copies.sql")
            .split_once("AS WITH name")
            .expect("the copy seed");
    // Synthetic rows inserted directly into core have no raw record.
    let seed = seed
        .trim()
        .trim_end_matches(';')
        .replace(
            "SELECT * REPLACE (",
            "SELECT * REPLACE (tuple('raw_otel_logs', toUInt64(1), toUInt64(0)) AS raw_ref,",
        )
        .replace(
            "\nSETTINGS join_algorithm",
            "\nWHERE tenant_id = {tenant:UUID}\nSETTINGS join_algorithm",
        );
    client
        .query(&format!("INSERT INTO core_call_copy WITH name{seed}"))
        .param("tenant", tenant.to_string())
        .execute()
        .await
        .expect("seed copies");
    count_usage(app, tenant).await;
}

/// A real read also checks the tenant's lifetime and purge generation in Postgres.
pub(crate) async fn count_usage(app: &App, tenant: TenantId) {
    assert_eq!(
        app.stores
            .postgres
            .install_tenant(tenant)
            .await
            .expect("installs"),
        tenant
    );
    crate::counter::Inputs::default().tick(app, tenant).await;
}

/// Writes the newest facts of `tenant`'s root session 21 ([`write_ranked_sessions`]), on `main` of
/// `Org/Repo`, and its link to #7 at 10:20, so its tree's calls count toward #7.
async fn write_linked_pull_request(client: &clickhouse::Client, tenant: TenantId) {
    let root = id_literal_for(tenant, 21);
    for insert in [
        format!(
            "INSERT INTO core_session_fact (tenant_id, session_id, root_session_id, harness, \
             start, generation, git_repository_url, git_branch) VALUES ('{tenant}', {root}, \
             {root}, 'claude-code', '2026-11-01 10:00:00', 1, 'git@github.com:Org/Repo.git', \
             'main')"
        ),
        format!(
            "INSERT INTO core_artifact (tenant_id, event_id, ts, stream, session_id, kind, url, \
             repository, number, title) VALUES ('{tenant}', {}, '2026-11-01 10:20:00', \
             'claude-code.transcript', {root}, 'pull_request', \
             'https://github.com/Org/Repo/pull/7', 'Org/Repo', 7, 'Seven')",
            id_literal_for(tenant, 36)
        ),
    ] {
        client
            .query(&insert)
            .execute()
            .await
            .expect("writes the fixture's rows");
    }
}

/// Words of every prompt [`write_prompts`] writes, and of nothing else.
pub(crate) const PROMPT_WORDS: &str = "before the launch";

/// Gives [`write_ranked_sessions`]' sessions of `tenant` a prompt each, its secret masked,
/// after a message their harness wrote: 21, root of its subagent 22, and 24 have no title, and
/// 23 has one.
pub(crate) async fn write_prompts(app: &App, client: &clickhouse::Client, tenant: TenantId) {
    let id = |n| id_literal_for(tenant, n);
    let at = "'2026-11-01 10:00:00'";
    let mut statements = vec![
        format!(
            "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness, \
             parent_session_id, root_session_id, relation) VALUES \
             ('{tenant}', {root}, {at}, {claude}, NULL, NULL, NULL), \
             ('{tenant}', {}, {at}, {claude}, {root}, {root}, 'subagent'), \
             ('{tenant}', {}, {at}, {claude}, NULL, NULL, NULL), \
             ('{tenant}', {}, {at}, 'codex.rollout', 'codex', NULL, NULL, NULL)",
            id(22),
            id(23),
            id(24),
            root = id(21),
            claude = "'claude-code.transcript', 'claude-code'",
        ),
        format!(
            "INSERT INTO core_session_event (tenant_id, event_id, ts, stream, session_id, \
             kind, title) VALUES \
             ('{tenant}', {}, {at}, 'claude-code.transcript', {}, 'ai-title', 'Ship the parser')",
            id(50),
            id(23)
        ),
    ];
    for session in 21..=24 {
        for (offset, is_injected, text) in [
            (0, true, "<environment_context>".to_owned()),
            (
                1,
                false,
                format!("Rotate [secret:test-rule:0] {PROMPT_WORDS} of {session}\\nThen push"),
            ),
        ] {
            let event = id(session * 10 + offset);
            let row = format!(
                "'{tenant}', {event}, '2026-11-01 10:00:0{offset}', 'claude-code.transcript', {}",
                id(session)
            );
            statements.push(format!(
                "INSERT INTO core_message (tenant_id, event_id, ts, stream, session_id, role, \
                 is_injected) VALUES ({row}, 'user', {is_injected})"
            ));
            statements.push(format!(
                "INSERT INTO core_content_messages (tenant_id, event_id, ts, stream, \
                 session_id, blocks, text, secrets) VALUES \
                 ({row}, '[]', '{text}', ['tok-synthetic'])"
            ));
        }
    }
    for statement in statements {
        client
            .query(&statement)
            .execute()
            .await
            .expect("writes the prompts' rows");
    }
    let sessions = [21, 22, 23, 24].map(|n| hex_id_for(tenant, n));
    store_session_facts_on(
        &app.stores,
        tenant,
        &sessions.each_ref().map(String::as_str),
    )
    .await;
}

/// Writes `tenant`'s calls on 2026-11-01 at a fresh model's prices, output $20 and five-minute
/// cache writes $5 a million tokens. Root session 21 runs Claude Code through Bedrock
/// (`metered`): a $2 call, then 40 minutes later a $1 cache write after an idle gap, a rebuild.
/// Its child 22 makes a $1 call. Session 23, Codex on a Plus plan below its limits (`included`),
/// makes a $20 call. Session 24, Codex with no billing evidence (`unknown`), makes a $30 call.
pub(crate) async fn write_ranked_sessions(
    app: &App,
    client: &clickhouse::Client,
    tenant: TenantId,
) {
    // The count takes seed rates from the compiled catalog. A new model needs a user rate.
    let model = format!("m-ranked-{}", hex());
    app.stores
        .postgres
        .execute(
            tenant,
            &scry_query::Statement::new(
                format!(
                    "INSERT INTO prices (model, bucket, nano_usd_per_mtok, origin) VALUES \
                     ('{model}', 'output', 20000000000, 'user'), \
                     ('{model}', 'cache_write_5m', 5000000000, 'user')"
                ),
                vec![],
            ),
        )
        .await
        .expect("adds the prices");
    app.stores
        .clickhouse
        .reload_price_dictionaries()
        .await
        .expect("reloads");
    let [root, child, plan, unknown] = [21, 22, 23, 24].map(|n| id_literal_for(tenant, n));
    // Each call: its id, start minute, stream, session, requested model, then its cache-write and
    // output tokens.
    let call = |n: u32, time: &str, stream: &str, session: &str, requested: &str, tokens: &str| {
        format!(
            "('{tenant}', {}, '2026-11-01 {time}:00', '2026-11-01 {time}:00', \
              '2026-11-01 {time}:10', '{stream}', {session}, {requested}, '{model}', {tokens})",
            id_literal_for(tenant, n)
        )
    };
    let bedrock = format!("'us.anthropic.{model}'");
    let claude = "claude-code.transcript";
    let calls = [
        call(31, "10:00", claude, &root, &bedrock, "0, 100000"),
        call(32, "10:40", claude, &root, &bedrock, "200000, 0"),
        call(33, "10:05", claude, &child, &bedrock, "0, 50000"),
        call(34, "10:10", "codex.rollout", &plan, "NULL", "0, 1000000"),
        call(36, "10:20", "codex.rollout", &unknown, "NULL", "0, 1500000"),
    ];
    for insert in [
        format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, end_time, stream, \
             session_id, requested_model, served_model, cache_write_5m, output) VALUES {}",
            calls.join(", ")
        ),
        format!(
            "INSERT INTO core_quota_sample (tenant_id, event_id, ts, stream, harness, session_id, \
             account, window, used_basis_points, fetched_at, source, codex_plan_type) VALUES \
             ('{tenant}', {}, '2026-11-01 09:00:00', 'codex.rollout', 'codex', {plan}, NULL, \
              'five_hour', 2000, '2026-11-01 09:00:00', 'rollout', 'plus')",
            id_literal_for(tenant, 35)
        ),
        format!(
            "INSERT INTO core_session_fact (tenant_id, session_id, root_session_id, harness, \
             start) VALUES \
             ('{tenant}', {root}, {root}, 'claude-code', '2026-11-01 10:00:00'), \
             ('{tenant}', {child}, {root}, 'claude-code', '2026-11-01 10:05:00')"
        ),
    ] {
        client
            .query(&insert)
            .execute()
            .await
            .expect("writes the fixture's rows");
    }
    let sessions = [21, 22, 23, 24].map(|n| hex_id_for(tenant, n).parse().expect("a session id"));
    store_call_lines_on(client, tenant, &sessions).await;
}

// Readings 40 days back fall outside the route's 32 days and 31 days back inside them. Account a
// was on 31 days back, then off at its organisation's limit two days back and yesterday, so it has
// been off since two days back; account b was off 40 days back and on yesterday, so it held on
// through every reading the route reads; account c's only reading is 40 days back, and account
// d's is another tenant's.
#[tokio::test]
#[ignore = "needs the services"]
async fn the_extra_usage_route_reads_each_accounts_state_over_its_days_of_readings() {
    use chrono::SubsecRound as _;

    let database = DedicatedDatabase::new("extra-usage");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let other = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    #[expect(
        clippy::disallowed_methods,
        reason = "the route reads the readings of the days before now"
    )]
    let now = Utc::now().trunc_subsecs(0);
    let days_ago = |days| now - TimeDelta::days(days);
    let on = "true, NULL, false, false, NULL, 'USD'";
    let off = "false, 'org_level_disabled_until', true, false, NULL, 'USD'";
    let reading = |tenant: TenantId, event, account: &str, days, state: &str| {
        let fetched_at = days_ago(days).format("%Y-%m-%d %H:%M:%S");
        format!(
            "('{tenant}', {}, '{fetched_at}', 'claude-code.quota', 'claude-code', NULL, \
              '{account}', 'extra_usage', '{fetched_at}', 'cached_usage', {state})",
            id_literal_for(tenant, event)
        )
    };
    let readings = [
        reading(tenant, 1, "acct-a", 31, on),
        reading(tenant, 2, "acct-a", 2, off),
        reading(tenant, 3, "acct-a", 1, off),
        reading(tenant, 4, "acct-b", 40, off),
        reading(tenant, 5, "acct-b", 1, on),
        reading(tenant, 6, "acct-c", 40, on),
        reading(other, 7, "acct-d", 1, on),
    ];
    client_on(&database)
        .query(&format!(
            "INSERT INTO core_quota_sample (tenant_id, event_id, ts, stream, harness, session_id, \
             account, window, fetched_at, source, claude_code_extra_usage_is_enabled, \
             claude_code_extra_usage_disabled_reason, \
             claude_code_extra_usage_is_spend_limit_reached, \
             claude_code_extra_usage_is_user_disabled, \
             claude_code_extra_usage_monthly_limit_cents, claude_code_extra_usage_currency) \
             VALUES {}",
            readings.join(", ")
        ))
        .execute()
        .await
        .expect("writes the readings");

    let (status, _, extra_usage) = send(&app, "GET", "/api/v0/quota/extra-usage", None).await;
    assert_eq!(status, StatusCode::OK, "{extra_usage}");
    let instant = |days| days_ago(days).to_rfc3339_opts(SecondsFormat::Secs, true);
    let state = |account: &str, is_enabled: bool, since: Option<String>| {
        serde_json::json!({
            "account": account,
            "is_enabled": is_enabled,
            "disabled_reason": (!is_enabled).then_some("org_level_disabled_until"),
            "is_spend_limit_reached": !is_enabled,
            "is_user_disabled": false,
            "monthly_limit_cents": null,
            "currency": "USD",
            "since": since,
            "fetched_at": instant(1),
        })
    };
    assert_eq!(
        extra_usage,
        serde_json::json!({
            "accounts": [
                state("acct-a", false, Some(instant(2))),
                state("acct-b", true, None),
            ],
            "readings_days": 32,
        })
    );
}

/// Writes five calls of `tenant`'s on `client`, around 2026-11-01 09:00 to 11:00 UTC, and stores
/// their lines. From 09:00, session 11 calls an unknown model and `m-a`, and call 5's two
/// iterations run on `m-a` and `m-c`, so the sessions and calls per model add up to more than
/// there are.
async fn write_figure_calls(client: &clickhouse::Client, tenant: TenantId) {
    let id = |n| id_literal_for(tenant, n);
    let rows: Vec<_> = [
        (
            1,
            "2026-11-01 08:10:00",
            "claude-code.transcript",
            11,
            "'m-a', 10, 20, 30",
        ),
        (
            2,
            "2026-11-01 09:40:00",
            "codex.rollout",
            12,
            "'m-b', 40, NULL, 50",
        ),
        (
            3,
            "2026-11-01 10:05:00",
            "claude-code.transcript",
            11,
            "NULL, 1, 2, NULL",
        ),
        (
            4,
            "2026-11-01 10:20:00",
            "claude-code.transcript",
            11,
            "'m-a', 3, 4, 5",
        ),
        (
            5,
            "2026-11-01 10:30:00",
            "claude-code.transcript",
            13,
            "'m-a', 6, 7, 8",
        ),
    ]
    .iter()
    .map(|&(n, ts, stream, session, rest)| {
        format!(
            "('{tenant}', {}, '{ts}', '{ts}', '{stream}', {}, {rest})",
            id(n),
            id(session)
        )
    })
    .collect();
    client
        .query(&format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, stream, session_id, \
             served_model, input_uncached, cache_read, output) VALUES {}",
            rows.join(", ")
        ))
        .execute()
        .await
        .expect("writes the calls");
    client
        .query(&format!(
            "INSERT INTO core_claude_code_llm_call_iteration (tenant_id, event_id, ts, stream, \
             session_id, parent_event_id, iteration, model, input_uncached, output) VALUES \
             ('{tenant}', {}, '2026-11-01 10:30:00', 'claude-code.transcript', {}, {}, 1, 'm-a', \
              2, 3), \
             ('{tenant}', {}, '2026-11-01 10:30:00', 'claude-code.transcript', {}, {}, 2, 'm-c', \
              4, 5)",
            id(31),
            id(13),
            id(5),
            id(32),
            id(13),
            id(5)
        ))
        .execute()
        .await
        .expect("writes call 5's iterations");
    let sessions = [11, 12, 13].map(|n| hex_id_for(tenant, n).parse().expect("a session id"));
    store_call_lines_on(client, tenant, &sessions).await;
}

/// `figure`'s groupings over `[current, compared]`, the ranges' query strings, cut as `shape` says:
/// a figure whose value doesn't add answers its line over every call, and its totals and series
/// per harness and per model, each as the metric route groups it; one that adds answers none,
/// since its series regroup.
async fn assert_groupings_answer_as_the_metric_route(
    app: &Arc<App>,
    figure: &serde_json::Value,
    spans: [&str; 2],
    shape: &str,
) {
    let metric = figure["metric"].as_str().expect("a metric id");
    let is_additive = matches!(
        metric,
        "usage.cost_estimated" | "scry.tokens" | "usage.unpriced_tokens"
    );
    for (period, span) in ["current", "compared"].into_iter().zip(spans) {
        let groupings = &figure[period]["groupings"];
        assert_eq!(
            groupings.is_null(),
            is_additive,
            "{metric} {period}: {groupings}"
        );
        if is_additive {
            continue;
        }
        for (pointer, query) in [
            ("/overall", format!("{span}&{shape}&group_by=")),
            ("/harness/total", format!("{span}&group_by=harness")),
            (
                "/harness/buckets",
                format!("{span}&{shape}&group_by=harness"),
            ),
            ("/model/total", format!("{span}&group_by=model")),
            ("/model/buckets", format!("{span}&{shape}&group_by=model")),
        ] {
            let uri = format!("/api/v0/metrics/{metric}?{query}&limit=1000");
            let (status, _, expected) = send(app, "GET", &uri, None).await;
            assert_eq!(status, StatusCode::OK, "{uri}: {expected}");
            assert_eq!(
                groupings.pointer(pointer),
                Some(&expected),
                "{metric} {period} {pointer}"
            );
        }
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_usage_figures_route_answers_each_figure_as_the_metric_route_does() {
    let database = DedicatedDatabase::new("usage-figures");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let mut app = app_reading((*database).clone(), tenant).await;
    // An install whose first zone isn't UTC, so a request without `time_zone` shows which it cuts,
    // and a request naming its second zone shows that the named one cuts: Kathmandu's hours start
    // at a quarter past.
    Arc::get_mut(&mut app).expect("one owner").time_zones =
        Arc::new(time_zones(&["America/Los_Angeles", "Asia/Kathmandu"]));
    write_figure_calls(&client_on(&database), tenant).await;
    count_calls(&app, &client_on(&database), tenant).await;

    // Each figure's six answers are the metric route's, byte for byte, on one page; a headline
    // keeps only the metric's required dimensions, spend's billing kind.
    let range = "from=2026-11-01T09:00:00Z&to=2026-11-01T11:00:00Z";
    let (compared_from, compared_to) = ("2026-11-01T07:00:00Z", "2026-11-01T09:00:00Z");
    let compared = format!("from={compared_from}&to={compared_to}");
    let shape = "bucket=1h&time_zone=Asia%2FKathmandu";
    let uri = format!(
        "/api/v0/usage/figures?{range}&compared_from={compared_from}&compared_to={compared_to}\
         &{shape}"
    );
    let (status, _, answer) = send(&app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let table = answer["table"].as_str().expect("count number");
    // Call 1, the tenant's first line, as the feature reader reads it.
    assert_eq!(answer["first_line_at"], "2026-11-01T08:10:00Z", "{answer}");
    let figures = answer["figures"].as_array().expect("figures");
    assert_eq!(
        figures
            .iter()
            .map(|figure| figure["metric"].as_str().expect("a metric id"))
            .collect::<Vec<_>>(),
        [
            "usage.cost_estimated",
            "scry.tokens",
            "usage.calls",
            "usage.sessions",
            "usage.cache_read_share",
            "usage.unpriced_tokens"
        ]
    );
    for figure in figures {
        let metric = figure["metric"].as_str().expect("a metric id");
        let headline = if metric == "usage.cost_estimated" {
            "group_by=billing_kind"
        } else {
            "group_by="
        };
        for (period, part, query) in [
            ("current", "total", range.to_owned()),
            ("current", "buckets", format!("{range}&{shape}")),
            ("current", "headline", format!("{range}&{headline}")),
            ("compared", "total", compared.clone()),
            ("compared", "buckets", format!("{compared}&{shape}")),
            ("compared", "headline", format!("{compared}&{headline}")),
        ] {
            let uri = format!("/api/v0/metrics/{metric}?{query}&limit=1000&table={table}");
            let (status, _, expected) = send(&app, "GET", &uri, None).await;
            assert_eq!(status, StatusCode::OK, "{uri}: {expected}");
            assert_eq!(figure[period][part], expected, "{metric} {period} {part}");
        }
        assert_groupings_answer_as_the_metric_route(&app, figure, [range, &compared], shape).await;
    }
    // No price is seeded, so Spend has no series, but Tokens has.
    assert!(
        figures[1]["current"]["buckets"]["series"]
            .as_array()
            .is_some_and(|series| !series.is_empty()),
        "{answer}"
    );

    // A compared range with no calls still answers each overall line as the metric route does,
    // one series of empty buckets.
    let (empty_from, empty_to) = ("2025-06-01T09:00:00Z", "2025-06-01T11:00:00Z");
    let uri = format!(
        "/api/v0/usage/figures?{range}&compared_from={empty_from}&compared_to={empty_to}&{shape}"
    );
    let (status, _, answer) = send(&app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let empty = format!("from={empty_from}&to={empty_to}");
    for figure in answer["figures"].as_array().expect("figures") {
        assert_groupings_answer_as_the_metric_route(&app, figure, [range, &empty], shape).await;
    }

    // With no compared range and no zone, each figure answers the range alone, its buckets cut in
    // the install's first zone, as the metric route cuts them without `time_zone`.
    let (status, _, answer) = send(
        &app,
        "GET",
        &format!("/api/v0/usage/figures?{range}&bucket=1h"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    // The range alone doesn't hold call 1, which is still the tenant's first line.
    assert_eq!(answer["first_line_at"], "2026-11-01T08:10:00Z", "{answer}");
    let figures = answer["figures"].as_array().expect("figures");
    assert_eq!(figures.len(), 6);
    for figure in figures {
        let metric = figure["metric"].as_str().expect("a metric id");
        assert_eq!(figure["compared"], serde_json::Value::Null, "{metric}");
        assert_eq!(
            figure["current"]["buckets"]["bucket"]["time_zone"], "America/Los_Angeles",
            "{metric}"
        );
        for (part, query) in [
            ("total", range.to_owned()),
            ("buckets", format!("{range}&bucket=1h")),
        ] {
            let uri = format!("/api/v0/metrics/{metric}?{query}&limit=1000");
            let (status, _, expected) = send(&app, "GET", &uri, None).await;
            assert_eq!(status, StatusCode::OK, "{uri}: {expected}");
            assert_eq!(figure["current"][part], expected, "{metric} {part}");
        }
    }
}

// A compared range needs both ends in order, each range is worded by its own parameters, and
// neither is cut into more buckets than a metric answers.
#[tokio::test]
#[ignore = "needs the services"]
async fn the_usage_figures_route_refuses_a_bad_range_or_bucket_naming_the_parameters_at_fault() {
    let database = DedicatedDatabase::new("usage-figures-refusals");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    let range = "from=2026-11-01T09:00:00Z&to=2026-11-01T11:00:00Z";
    let shape = "bucket=1h&time_zone=Asia%2FKathmandu";
    for (query, detail) in [
        (
            format!("{range}&compared_from=2026-11-01T07:00:00Z&{shape}"),
            "`compared_from` and `compared_to` come together".to_owned(),
        ),
        (
            format!(
                "{range}&compared_from=2026-11-01T09:00:00Z&compared_to=2026-11-01T08:00:00Z\
                 &{shape}"
            ),
            "`compared_to` must be after `compared_from`".to_owned(),
        ),
        (
            "from=2026-01-01T00:00:00Z&to=2026-01-02T00:00:00Z\
             &compared_from=1969-12-31T00:00:00Z&compared_to=1970-01-01T12:00:00Z&bucket=1h"
                .to_owned(),
            "`compared_from` must be at or after 1970-01-06T01:00:00Z and `compared_to` at or \
             before 2106-02-07T06:28:15Z for this `bucket`"
                .to_owned(),
        ),
        (
            format!("{range}&bucket=1x"),
            "`bucket` must be a count and a unit, `m`, `h`, `d` or `w`, such as `1h`".to_owned(),
        ),
        (
            "from=2026-11-01T00:00:00Z&to=2027-01-24T00:00:00Z&bucket=1h".to_owned(),
            "`bucket` cuts the range from `from` to `to` into more than 2000 buckets: widen the \
             bucket or narrow the range"
                .to_owned(),
        ),
        (
            format!(
                "{range}&compared_from=2026-01-01T00:00:00Z&compared_to=2026-11-01T00:00:00Z\
                 &bucket=1h"
            ),
            "`bucket` cuts the range from `compared_from` to `compared_to` into more than 2000 \
             buckets: widen the bucket or narrow the range"
                .to_owned(),
        ),
    ] {
        let (status, _, problem) =
            send(&app, "GET", &format!("/api/v0/usage/figures?{query}"), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {problem}");
        assert_eq!(problem["detail"], detail, "{query}");
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_lag_route_reports_the_freshness_of_the_callers_tenant_only() {
    let (tenant, other) = (Uuid::from_u128(random()), Uuid::from_u128(random()));
    let [stream, other_stream]: [StreamName; 2] =
        [(); 2].map(|()| format!("test.s{}", hex()).parse().expect("valid stream"));
    // The app migrates the stores, which the inserts need.
    let app = app(TenantId::from_uuid(tenant)).await;
    insert_logs(&server_test_database(), tenant, &stream, &["1"]).await;
    insert_logs(&server_test_database(), other, &other_stream, &["1"]).await;

    let request = Request::get("/api/v0/pipeline/lag")
        .body(Body::empty())
        .expect("a valid request");
    let response = router(app)
        .oneshot(request)
        .await
        .expect("the router is infallible");
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("reads the body");
    let lag: serde_json::Value = serde_json::from_slice(&body).expect("JSON");
    let streams: Vec<&str> = lag["freshness"]
        .as_array()
        .expect("a freshness list")
        .iter()
        .map(|newest| newest["stream"].as_str().expect("a stream"))
        .collect();
    assert_eq!(streams, [stream.as_str()]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_lag_route_gives_each_stream_the_role_its_running_harness_declares() {
    let tenant = Uuid::from_u128(random());
    let unlisted = format!("test.s{}", hex());
    let mut app = Arc::into_inner(app(TenantId::from_uuid(tenant)).await).expect("one owner");
    app.harnesses = [Arc::new(Installed::new(Some("2.0.0"))) as Arc<dyn Harness>].into();
    for stream in [
        "test-installed.transcript",
        "test-installed.hooks",
        "test-installed.quota",
        &unlisted,
    ] {
        let stream = stream.parse().expect("valid stream");
        insert_logs(&server_test_database(), tenant, &stream, &["1"]).await;
    }

    // The transcript is the session log though OTLP declares it too, and no harness declares the
    // last stream.
    let lag = lag_from(Arc::new(app)).await;
    let roles: Vec<(&str, &serde_json::Value)> = lag["freshness"]
        .as_array()
        .expect("a freshness list")
        .iter()
        .map(|newest| {
            (
                newest["stream"].as_str().expect("a stream"),
                &newest["role"],
            )
        })
        .collect();
    assert_eq!(
        roles,
        [
            ("test-installed.hooks", &serde_json::json!("hooks")),
            ("test-installed.quota", &serde_json::json!("custom")),
            (
                "test-installed.transcript",
                &serde_json::json!("session_log")
            ),
            (unlisted.as_str(), &serde_json::Value::Null),
        ]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_lag_route_reports_when_counting_began_for_the_callers_tenant_only() {
    let (tenant, other) = (Uuid::from_u128(random()), Uuid::from_u128(random()));
    let stores = Arc::new(stores().await);
    assert_eq!(
        lag_of(&stores, tenant).await["counting_start"],
        serde_json::Value::Null,
        "nothing is counted yet"
    );

    // The tenant's ranges counted at 00:10 and 00:05, and another tenant's a month before.
    let range = |tenant: Uuid, ts: &str| {
        format!(
            "('{tenant}', toFixedString(unhex('{:032x}'), 16), '{ts}')",
            random()
        )
    };
    raw_client()
        .query(&format!(
            "INSERT INTO core_pipeline_range (tenant_id, event_id, ts) VALUES {}, {}, {}",
            range(tenant, "2026-01-01 00:10:00"),
            range(tenant, "2026-01-01 00:05:00"),
            range(other, "2025-12-01 00:00:00"),
        ))
        .execute()
        .await
        .expect("inserts range counts");
    assert_eq!(
        lag_of(&stores, tenant).await["counting_start"],
        "2026-01-01T00:05:00Z"
    );
}

/// A raw logs or traces table with only the columns freshness is read from, numbered by block
/// as the raw tables are.
fn create_freshness_table(table: &str) -> String {
    format!(
        "CREATE TABLE {table} (tenant_id UUID, stream String, Timestamp DateTime64(9, 'UTC')) \
         ENGINE = MergeTree ORDER BY tuple() SETTINGS enable_block_number_column = 1"
    )
}

/// A raw logs table of its own for freshness, with `tenant`'s rows written through `insert`.
struct FreshnessLogs {
    database: DedicatedDatabase,
    client: clickhouse::Client,
    tenant: TenantId,
}

impl FreshnessLogs {
    async fn new() -> Self {
        let database = DedicatedDatabase::new("fresh");
        let client = empty_database(&database).await;
        let logs = Self {
            database,
            client,
            tenant: TenantId::from_uuid(Uuid::from_u128(random())),
        };
        logs.run(&create_freshness_table("raw_otel_logs")).await;
        logs
    }

    /// Runs `sql` on the database.
    async fn run(&self, sql: &str) {
        self.client.query(sql).execute().await.expect("runs");
    }

    /// Inserts one row of the tenant on `stream` at second `second`, as a block of its own.
    async fn insert(&self, stream: &str, second: u32) {
        self.insert_into("raw_otel_logs", stream, second).await;
    }

    /// Inserts one row of the tenant into `table` on `stream` at second `second`, as a block of
    /// its own.
    async fn insert_into(&self, table: &str, stream: &str, second: u32) {
        self.client
            .query(&format!(
                "INSERT INTO {table} \
                 SELECT {{tenant:UUID}}, {{stream:String}}, fromUnixTimestamp64Nano({{ns:Int64}}, 'UTC')"
            ))
            .param("tenant", self.tenant.as_uuid().to_string())
            .param("stream", stream)
            .param("ns", at(second).timestamp_nanos_opt().expect("in range"))
            .execute()
            .await
            .expect("inserts");
    }

    /// The tenant's freshness, as (stream, newest) pairs, from a read of every table.
    async fn read(&self, freshness: &Freshness) -> Vec<(String, DateTime<Utc>)> {
        let (streams, unread) = self.try_read(freshness).await;
        assert!(unread.is_empty(), "reads every table, not {unread:?}");
        streams
    }

    /// The tenant's freshness, as (stream, newest) pairs, and the tables that couldn't be read.
    async fn try_read(&self, freshness: &Freshness) -> (Vec<(String, DateTime<Utc>)>, Vec<String>) {
        let clickhouse = ClickHouse::new(&clickhouse_config(), (*self.database).clone());
        let FreshnessRead { streams, errors } = freshness.read(&clickhouse, self.tenant).await;
        (
            streams
                .into_iter()
                .map(|(stream, newest)| (stream.to_string(), newest))
                .collect(),
            errors.into_iter().map(|error| error.table).collect(),
        )
    }
}

/// Second `second` of a fixed minute.
fn at(second: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, second)
        .single()
        .expect("a valid time")
}

#[tokio::test]
#[ignore = "needs the services"]
async fn freshness_merges_each_requests_new_rows_by_their_newest_time() {
    let logs = FreshnessLogs::new().await;
    let freshness = Freshness::default();
    logs.insert("test.a", 5).await;
    logs.insert("test.b", 2).await;
    assert_eq!(
        logs.read(&freshness).await,
        [("test.a".to_owned(), at(5)), ("test.b".to_owned(), at(2))]
    );

    // An older row of a, a newer one of b, and a new stream c.
    logs.insert("test.a", 3).await;
    logs.insert("test.b", 6).await;
    logs.insert("test.c", 4).await;
    assert_eq!(
        logs.read(&freshness).await,
        [
            ("test.a".to_owned(), at(5)),
            ("test.b".to_owned(), at(6)),
            ("test.c".to_owned(), at(4)),
        ]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn freshness_starts_over_on_a_recreated_table() {
    let logs = FreshnessLogs::new().await;
    let freshness = Freshness::default();
    logs.insert("test.a", 9).await;
    assert_eq!(logs.read(&freshness).await, [("test.a".to_owned(), at(9))]);

    // The new table's head is no higher than the old table's last covered block.
    logs.run("DROP TABLE raw_otel_logs SYNC").await;
    logs.run(&create_freshness_table("raw_otel_logs")).await;
    logs.insert("test.b", 1).await;
    assert_eq!(logs.read(&freshness).await, [("test.b".to_owned(), at(1))]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn freshness_reads_only_the_blocks_inserted_since_the_last_request() {
    let logs = FreshnessLogs::new().await;
    let freshness = Freshness::default();
    logs.insert("test.a", 5).await;
    assert_eq!(logs.read(&freshness).await, [("test.a".to_owned(), at(5))]);

    // Only a reread of the covered blocks would see the row's later time.
    logs.run(
        "ALTER TABLE raw_otel_logs UPDATE Timestamp = Timestamp + 4 WHERE stream = 'test.a' \
         SETTINGS mutations_sync = 2",
    )
    .await;
    logs.insert("test.b", 2).await;
    assert_eq!(
        logs.read(&freshness).await,
        [("test.a".to_owned(), at(5)), ("test.b".to_owned(), at(2))]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_stream_in_several_raw_tables_is_as_fresh_as_its_newest_row() {
    let logs = FreshnessLogs::new().await;
    logs.run(&create_freshness_table("raw_otel_traces")).await;
    // The logs table is read first, so its newer row must outlast the older trace.
    logs.insert("test.a", 7).await;
    logs.insert_into("raw_otel_traces", "test.a", 3).await;
    assert_eq!(
        logs.read(&Freshness::default()).await,
        [("test.a".to_owned(), at(7))]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_failed_freshness_read_loses_no_rows() {
    let logs = FreshnessLogs::new().await;
    logs.run(&create_freshness_table("raw_otel_traces")).await;
    let freshness = Freshness::default();
    logs.insert("test.a", 5).await;
    assert_eq!(logs.read(&freshness).await, [("test.a".to_owned(), at(5))]);

    // The traces table can't be read, after the logs table's new block has been: the answer
    // names it and still holds what the logs table read.
    logs.insert("test.b", 6).await;
    logs.insert_into("raw_otel_traces", "test.c", 4).await;
    logs.run("ALTER TABLE raw_otel_traces RENAME COLUMN Timestamp TO T")
        .await;
    assert_eq!(
        logs.try_read(&freshness).await,
        (
            vec![("test.a".to_owned(), at(5)), ("test.b".to_owned(), at(6))],
            vec!["raw_otel_traces".to_owned()]
        )
    );

    // The logs table keeps its progress: only a reread of its blocks would see b's later time.
    logs.run(
        "ALTER TABLE raw_otel_logs UPDATE Timestamp = Timestamp + 4 WHERE stream = 'test.b' \
         SETTINGS mutations_sync = 2",
    )
    .await;
    logs.run("ALTER TABLE raw_otel_traces RENAME COLUMN T TO Timestamp")
        .await;
    logs.insert("test.a", 8).await;
    assert_eq!(
        logs.read(&freshness).await,
        [
            ("test.a".to_owned(), at(8)),
            ("test.b".to_owned(), at(6)),
            ("test.c".to_owned(), at(4)),
        ]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_startup_opens_each_linker_tables_cursors_and_retires_every_other_consumers() {
    // Startup deletes every consumer's rows it doesn't run, so it gets databases of its own.
    let database = DedicatedDatabase::new("startup");
    let l = Linking::with_stores(stores_on(database.clone()).await);
    let Stores {
        clickhouse,
        postgres,
    } = &*l.stores;

    // A linker this server no longer runs, with its cursors and a queued unit.
    let stale: LinkerId = format!("test.l{}", hex()).parse().expect("valid id");
    let uuid = head(clickhouse, SourceTable::Core(CoreTable::Session))
        .await
        .uuid;
    postgres
        .open_linker_cursors(
            &stale,
            1,
            CoreTable::Session,
            head_up_to(uuid, 0),
            BackfillStart::TableStart,
        )
        .await
        .expect("opens");
    let unit = Unit::Session(SessionId::from_bytes(random().to_be_bytes()));
    let entry = Enqueue {
        tenant_id: l.origin.tenant_id,
        unit,
        seen_at: later(),
        ended: true,
    };
    postgres
        .enqueue(&stale, 1, CursorPass::Live, &[entry])
        .await
        .expect("enqueues");

    l.start().await;
    let running = l.running();
    assert_eq!(
        postgres.cursors(&running).await.expect("reads").len(),
        running.len(),
        "every cursor of the running linker is open"
    );
    let stale_keys = [CursorPass::Live, CursorPass::Backfill].map(|pass| CursorKey::Linker {
        id: stale.clone(),
        version: 1,
        table: CoreTable::Session,
        pass,
    });
    assert_eq!(postgres.cursors(&stale_keys).await.expect("reads").len(), 0);
    assert_eq!(
        postgres
            .due(
                &stale,
                1,
                later(),
                SettleRule::Idle(Duration::ZERO),
                usize::MAX,
                100
            )
            .await
            .expect("reads the queue")
            .len(),
        0
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_delivery_expires_the_shared_head_and_wakes_idle_log_scans_before_the_poll() {
    let database = DedicatedDatabase::new("delivery");
    let stores = Arc::new(stores_on(database.clone()).await);
    let (live, mut changes) = broadcast::channel(16);
    let stream: StreamName = "test.lines".parse().expect("valid stream");
    let tenant = Uuid::from_u128(random());
    let config = Arc::new(ServerConfig {
        poll: Duration::from_mins(5),
        ..replay_config()
    });
    let normalizer: Arc<dyn Normalizer> = Arc::new(SessionEnds::new(
        "test.ends".parse().expect("valid id"),
        stream.clone(),
    ));
    let scans = normalizer_scans(&normalizer, &live, config.pass_blocks_max);
    let delivered = Arc::new(tokio::sync::Notify::new());
    let (tracker, cancel) = (TaskTracker::new(), CancellationToken::new());
    insert_logs(&database, tenant, &stream, &["1"]).await;
    let runner = Runner::new(&[], &[], &config);
    crate::spawn_cursor_loops(
        crate::CursorLoops::new(
            scans,
            Vec::new(),
            runner,
            Arc::clone(&delivered),
            open_feed(),
        ),
        &stores,
        &config,
        &Arc::default(),
        &tracker,
        &cancel,
    );
    let next = async |changes: &mut broadcast::Receiver<LiveEvent>| {
        tokio::time::timeout(Duration::from_secs(15), changes.recv())
            .await
            .expect("before the next poll")
            .expect("progress");
    };
    next(&mut changes).await;
    insert_logs(&database, tenant, &stream, &["2"]).await;
    delivered.notify_one();
    next(&mut changes).await;
    cancel.cancel();
    tracker.close();
    tracker.wait().await;
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_delivery_recheck_sees_a_log_inserted_after_the_first_head_read() {
    let database = DedicatedDatabase::new("late-delivery");
    let stores = stores_on(database.clone()).await;
    let stream: StreamName = "test.lines".parse().expect("valid stream");
    let tenant = Uuid::from_u128(random());
    let table = SourceTable::Raw(RawTable::Logs);
    let heads = Arc::new(CachedHeads::new(Duration::from_mins(5), []));
    let delivered = Arc::new(tokio::sync::Notify::new());
    let (tracker, cancel) = (TaskTracker::new(), CancellationToken::new());
    let mut changes =
        Arc::clone(&heads).watch_deliveries(Arc::clone(&delivered), &tracker, cancel.clone());

    // An unrelated insert can move the head before the acknowledged batch lands.
    insert_logs(&database, tenant, &stream, &["1"]).await;
    // Keep the two wakes distinct even if the test thread is descheduled.
    tokio::time::pause();
    delivered.notify_one();
    tokio::time::timeout(Duration::from_secs(15), changes.changed())
        .await
        .expect("first wake")
        .expect("watcher running");
    tokio::time::resume();
    let first = heads
        .read(&stores.clickhouse, table)
        .await
        .expect("read")
        .expect("logs");

    // Even if the recheck fires during this insert, it only clears the snapshot.
    // This test is the sole reader and waits for the insert before reading again.
    insert_logs(&database, tenant, &stream, &["2"]).await;
    tokio::time::timeout(Duration::from_secs(15), changes.changed())
        .await
        .expect("recheck without another delivery")
        .expect("watcher running");
    // Model a busy scan that acts on the recheck four minutes into a five-minute poll.
    tokio::time::pause();
    tokio::time::advance(Duration::from_mins(4)).await;
    tokio::time::resume();
    let second = heads
        .read(&stores.clickhouse, table)
        .await
        .expect("read")
        .expect("logs");
    assert!(
        second.block_max > first.block_max,
        "the cached head was refreshed"
    );
    cancel.cancel();
    tracker.close();
    tracker.wait().await;

    // A third insert has no notice. The original poll, not five minutes after
    // the recheck, must refresh the head.
    insert_logs(&database, tenant, &stream, &["3"]).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_mins(1)).await;
    tokio::time::resume();
    let polled = heads
        .read(&stores.clickhouse, table)
        .await
        .expect("read")
        .expect("logs");
    assert!(
        polled.block_max > second.block_max,
        "fresh head at the original deadline"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn quiet_heads_are_read_less_often_until_a_delivery() {
    let database = DedicatedDatabase::new("quiet-heads");
    let stores = stores_on(database.clone()).await;
    let table = SourceTable::Raw(RawTable::Logs);
    let heads = Arc::new(CachedHeads::new(Duration::from_mins(1), []));
    let delivered = Arc::new(tokio::sync::Notify::new());
    let (tracker, cancel) = (TaskTracker::new(), CancellationToken::new());
    let mut changes =
        Arc::clone(&heads).watch_deliveries(Arc::clone(&delivered), &tracker, cancel.clone());
    let read = async || {
        let head = heads.read(&stores.clickhouse, table).await.expect("read");
        head.expect("logs").block_max
    };
    let next_minute = async || {
        tokio::time::pause();
        tokio::time::advance(Duration::from_mins(1)).await;
        tokio::time::resume();
    };
    let head_reads = async || -> u64 {
        query_log(
            &client_on(&database),
            OwnQueries::InDatabase(&database),
            "count()",
            "type = 'QueryFinish' AND query LIKE '%FROM system.parts%' \
             AND query LIKE '%max_block_number%'",
        )
        .await
        .fetch_one()
        .await
        .expect("reads the query log")
    };

    let first = read().await;
    for _ in 0..12 {
        next_minute().await;
        assert_eq!(read().await, first);
    }
    // At 0, 1 and 2 minutes, then every five.
    assert_eq!(head_reads().await, 5);

    let stream: StreamName = "test.lines".parse().expect("valid stream");
    insert_logs(&database, Uuid::from_u128(random()), &stream, &["1"]).await;
    delivered.notify_one();
    tokio::time::timeout(Duration::from_secs(15), changes.changed())
        .await
        .expect("a wake")
        .expect("watcher running");
    let second = read().await;
    assert!(second > first, "the delivery refreshed the head");

    // The heads just moved, so a row without a delivery is seen at the next poll again.
    cancel.cancel();
    tracker.close();
    tracker.wait().await;
    insert_logs(&database, Uuid::from_u128(random()), &stream, &["2"]).await;
    next_minute().await;
    assert!(read().await > second);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn with_no_feed_open_a_delivery_waits_for_the_fifth_poll_or_a_feed_to_open() {
    let database = DedicatedDatabase::new("unwatched-heads");
    let stores = stores_on(database.clone()).await;
    let table = SourceTable::Raw(RawTable::Logs);
    let stream: StreamName = "test.lines".parse().expect("valid stream");
    let open_feeds = watch::Sender::new(0);
    let heads = Arc::new(
        CachedHeads::new(Duration::from_mins(1), []).with_open_feeds(open_feeds.subscribe()),
    );
    let delivered = Arc::new(tokio::sync::Notify::new());
    let (tracker, cancel) = (TaskTracker::new(), CancellationToken::new());
    let mut changes =
        Arc::clone(&heads).watch_deliveries(Arc::clone(&delivered), &tracker, cancel.clone());
    let read = async || {
        let head = heads.read(&stores.clickhouse, table).await.expect("read");
        head.expect("logs").block_max
    };
    let pass_minutes = async |minutes| {
        tokio::time::pause();
        tokio::time::advance(Duration::from_mins(minutes)).await;
        tokio::time::resume();
    };
    let deliver = async |line| {
        insert_logs(&database, Uuid::from_u128(random()), &stream, &[line]).await;
        delivered.notify_one();
    };

    let empty = read().await;
    deliver("1").await;
    tokio::time::timeout(Duration::from_secs(1), changes.changed())
        .await
        .expect_err("a delivery wakes no scan");
    pass_minutes(4).await;
    assert_eq!(read().await, empty);
    pass_minutes(1).await;
    let first = read().await;
    assert!(first > empty);

    deliver("2").await;
    open_feeds.send_replace(1);
    tokio::time::timeout(Duration::from_secs(15), changes.changed())
        .await
        .expect("the opened feed's wake")
        .expect("watcher running");
    assert!(read().await > first);
    cancel.cancel();
    tracker.close();
    tracker.wait().await;
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_new_poll_cannot_publish_heads_while_the_previous_one_reads_positions() {
    let database = DedicatedDatabase::new("slow-positions");
    let l = Linking::on(stores_on(database.clone()).await).await;
    let live = l.cursor(CoreTable::Session, CursorPass::Live);
    let poll = Duration::from_mins(1);
    let heads = CachedHeads::new(poll, []).with_cursors(l.running().into());
    let held = HeldTable::take(&l.stores.postgres, "cursors").await;
    let (first, ()) = tokio::join!(heads.read_for(&l.stores, live.key()), async {
        wait_for_blocked_table_lock(&l.stores.postgres).await;
        let mut waiting = std::pin::pin!(heads.read_for(&l.stores, live.key()));
        assert!(
            tokio::time::timeout(Duration::ZERO, &mut waiting)
                .await
                .is_err()
        );
        tokio::time::pause();
        tokio::time::advance(poll).await;
        tokio::time::resume();

        // Even a reader needing only ClickHouse cannot replace the head under the first poll.
        let second = heads.read(&l.stores.clickhouse, live.key().table());
        assert!(
            tokio::time::timeout(Duration::from_secs(1), second)
                .await
                .is_err()
        );
        held.commit().await;
        l.write(vec![
            l.origin
                .session(SessionId::from_bytes(random().to_be_bytes()), None),
        ])
        .await;
        // This caller arrived before the poll expired, so it shares the original head.
        assert!(waiting.await.expect("reads").is_none());
    });
    assert!(first.expect("reads").is_none());
    assert!(
        heads
            .read_for(&l.stores, live.key())
            .await
            .expect("reads")
            .is_some()
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn one_poll_skips_only_caught_up_cursors_and_the_next_sees_new_work() {
    let database = DedicatedDatabase::new("idle-cursors");
    let l = Linking::with_stores(stores_on(database.clone()).await);
    let session = || {
        l.origin
            .session(SessionId::from_bytes(random().to_be_bytes()), None)
    };
    l.write(vec![session()]).await;
    l.start().await;
    let live = l.cursor(CoreTable::Session, CursorPass::Live);
    let backfill = l.cursor(CoreTable::Session, CursorPass::Backfill);
    let poll = Duration::from_mins(1);
    let heads = CachedHeads::new(poll, []).with_cursors(l.running().into());
    let has_work = async |cursor: &LinkCursor| {
        heads
            .read_for(&l.stores, cursor.key())
            .await
            .expect("reads")
            .is_some()
    };
    assert!(!has_work(&live).await);
    assert!(has_work(&backfill).await);
    let config = ServerConfig::default();
    assert_eq!(
        backfill
            .pass(&l.stores, &heads, &config)
            .await
            .expect("passes"),
        Progress::Advanced
    );
    l.write(vec![session()]).await;
    // Both cursors still see the first poll's positions, even after the backfill advanced.
    assert!(has_work(&backfill).await);
    assert!(!has_work(&live).await);
    tokio::time::pause();
    tokio::time::advance(poll).await;
    tokio::time::resume();
    assert!(has_work(&live).await);
    assert!(!has_work(&backfill).await);
    assert_eq!(
        live.pass(&l.stores, &heads, &config).await.expect("passes"),
        Progress::Advanced
    );

    // The pass that finds nothing more is the last to take the lock for these heads.
    assert_eq!(
        live.pass(&l.stores, &heads, &config).await.expect("passes"),
        Progress::Idle
    );
    assert!(!has_work(&live).await);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_backfill_cursor_plans_only_while_its_linkers_backfill_queue_is_under_the_cap() {
    let database = DedicatedDatabase::new("backfill");
    let l = Linking::with_stores(stores_on(database.clone()).await);
    let [first, second] = [(); 2].map(|()| SessionId::from_bytes(random().to_be_bytes()));

    // Two blocks of history, written before the server starts.
    l.write(vec![l.origin.session(first, None)]).await;
    l.write(vec![l.origin.session(second, None)]).await;
    l.start().await;

    // One block per range, and a cap of one queued backfill entry.
    let config = ServerConfig {
        idle: Duration::ZERO,
        call_lines_idle: Duration::ZERO,
        backfill_queue: blocks(1),
        backfill_blocks: blocks(1),
        ..ServerConfig::default()
    };
    let backfill = l.cursor(CoreTable::Session, CursorPass::Backfill);
    let queued = || l.stores.postgres.backfill_queued(&l.linker, 1);

    // Under the cap it queues the first block's session, then waits at the cap.
    let pass = backfill
        .pass(&l.stores, &fresh(), &config)
        .await
        .expect("passes");
    assert_eq!(
        (pass, queued().await.expect("counts")),
        (Progress::Advanced, 1)
    );
    let pass = backfill
        .pass(&l.stores, &fresh(), &config)
        .await
        .expect("passes");
    assert_eq!((pass, queued().await.expect("counts")), (Progress::Idle, 1));

    // Once that entry settles, it queues the next block's.
    l.consumer
        .settle(&l.stores, &config)
        .await
        .expect("settles");
    assert_eq!(queued().await.expect("counts"), 0);
    let pass = backfill
        .pass(&l.stores, &fresh(), &config)
        .await
        .expect("passes");
    assert_eq!(
        (pass, queued().await.expect("counts")),
        (Progress::Advanced, 1)
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_started_server_serves_its_build_and_the_api_until_cancelled() {
    // Startup retires every consumer's rows, and this server runs none.
    let database = DedicatedDatabase::new("run");
    let api = TcpListener::bind("127.0.0.1:0").await.expect("binds");
    let admin = TcpListener::bind("127.0.0.1:0").await.expect("binds");
    let address = api.local_addr().expect("a local address");
    let cancel = CancellationToken::new();
    let server = tokio::spawn(crate::run(
        stores_on(database.clone()).await,
        Arc::new(SingleTenant::new(TenantId::from_uuid(Uuid::from_u128(
            random(),
        )))),
        crate::Roles {
            harnesses: Vec::new(),
            connectors: Vec::new(),
        },
        host(),
        ServerConfig {
            build: Some(Build::new("0123abc-dirty")),
            delete_sessions_after_days: Some(90.try_into().expect("a valid expiry")),
            ..ServerConfig::default()
        },
        crate::Listeners {
            api,
            admin,
            sign_in_key: SignInKey::new("synthetic-key"),
            delivery_notice: Arc::default(),
            states: Arc::default(),
            open_feeds: watch::Sender::default(),
            deleted_sessions: Arc::default(),
            restore_pending: false,
            unread_paths: UnreadPaths::default(),
        },
        cancel.clone(),
    ));

    let mut connection = TcpStream::connect(address).await.expect("connects");
    connection
        .write_all(b"GET /api/v0/health HTTP/1.0\r\n\r\n")
        .await
        .expect("sends the request");
    let mut response = String::new();
    tokio::time::timeout(
        Duration::from_secs(10),
        connection.read_to_string(&mut response),
    )
    .await
    .expect("the server answers within the deadline")
    .expect("reads the response");
    assert!(response.starts_with("HTTP/1.0 200 OK"), "{response}");
    let (_, body) = response.split_once("\r\n\r\n").expect("a body");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(body).expect("a JSON body"),
        serde_json::json!({
            "build": "0123abc-dirty",
            "clickhouse": "up",
            "postgres": "up",
            "delete_sessions_after_days": 90,
        }),
    );

    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(10), server)
        .await
        .expect("the server stops within the deadline")
        .expect("the server doesn't panic")
        .expect("the server stops cleanly");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_server_refuses_to_start_with_a_metric_time_zone_clickhouse_doesnt_know() {
    let api = TcpListener::bind("127.0.0.1:0").await.expect("binds");
    let admin = TcpListener::bind("127.0.0.1:0").await.expect("binds");
    let refused = crate::run(
        stores().await,
        Arc::new(SingleTenant::new(TenantId::from_uuid(Uuid::from_u128(
            random(),
        )))),
        crate::Roles {
            harnesses: Vec::new(),
            connectors: Vec::new(),
        },
        host(),
        ServerConfig {
            metric_time_zones: Some(["UTC", "Mars/Olympus"].map(Box::from).into()),
            ..ServerConfig::default()
        },
        crate::Listeners {
            api,
            admin,
            sign_in_key: SignInKey::new("synthetic-key"),
            delivery_notice: Arc::default(),
            states: Arc::default(),
            open_feeds: watch::Sender::default(),
            deleted_sessions: Arc::default(),
            restore_pending: false,
            unread_paths: UnreadPaths::default(),
        },
        CancellationToken::new(),
    )
    .await
    .expect_err("refused before serving");
    assert!(
        matches!(
            &refused,
            ServerError::MetricTimeZones(InvalidTimeZonesError::Unknown { name })
                if &**name == "Mars/Olympus"
        ),
        "{refused:?}"
    );
}

/// The blocking calls of the passes that run at once, the most that ever did, and a barrier that
/// holds the first calls until `target` of them run at once.
///
/// The calls wait for each other, not for a clock, so whether passes overlap doesn't depend on
/// how the runtime spreads them. A call that waits [`Overlap::PATIENCE`] in vain marks the overlap
/// missed and lets every call go, so the loops drain and the test fails.
struct Overlap {
    target: usize,
    /// When the loops began, which the calls' times count from.
    began: std::sync::OnceLock<std::time::Instant>,
    seen: std::sync::Mutex<OverlapSeen>,
    changed: std::sync::Condvar,
}

/// What an [`Overlap`] saw, the failure message of its test.
#[derive(Clone, Debug, Default)]
struct OverlapSeen {
    running: usize,
    most: usize,
    /// When `target` calls first ran at once.
    reached: Option<Duration>,
    /// Whether a call gave up waiting for `target` calls to run at once.
    is_missed: bool,
    /// When each caller's calls ran: for a normalizer, when its pass's read ended and its maps did.
    spans: BTreeMap<String, CallSpan>,
}

/// When a caller's first call began and its last call ended, since the loops began.
#[derive(Clone, Copy, Debug)]
struct CallSpan {
    #[expect(
        dead_code,
        reason = "read through Debug alone, in the test's failure message"
    )]
    first_began: Duration,
    last_ended: Duration,
}

impl Overlap {
    /// How long a call waits for the others, far beyond a pass's reads.
    const PATIENCE: Duration = Duration::from_secs(30);

    fn new(target: usize) -> Arc<Self> {
        Arc::new(Self {
            target,
            began: std::sync::OnceLock::new(),
            seen: std::sync::Mutex::default(),
            changed: std::sync::Condvar::new(),
        })
    }

    /// Starts the clock the calls' times count from, as the loops begin.
    fn begin(&self) {
        #[expect(
            clippy::disallowed_methods,
            reason = "the failure message says when each pass's calls ran"
        )]
        let now = std::time::Instant::now();
        self.began.set(now).expect("the loops begin once");
    }

    fn since_began(&self) -> Duration {
        self.began.get().expect("the loops began").elapsed()
    }

    fn seen(&self) -> std::sync::MutexGuard<'_, OverlapSeen> {
        self.seen
            .lock()
            .expect("no call panics while it holds the state")
    }

    /// Runs one blocking call of `caller`: waits until `target` calls run at once, then holds a
    /// while longer, so a pass that the limit should keep out still has a call running to
    /// overlap.
    fn hold(&self, caller: &str) {
        let (mut seen, waited) = self
            .changed
            .wait_timeout_while(self.enter(caller), Self::PATIENCE, |seen| {
                seen.reached.is_none() && !seen.is_missed
            })
            .expect("no call panics while it holds the state");
        if waited.timed_out() {
            seen.is_missed = true;
            self.changed.notify_all();
        }
        drop(seen);
        // test-wait: measure whether excess blocking calls overlap the active ones.
        std::thread::sleep(Duration::from_millis(20));
        self.leave(caller);
    }

    /// Counts a call of `caller` running, and wakes the waiting calls once `target` run at once.
    fn enter(&self, caller: &str) -> std::sync::MutexGuard<'_, OverlapSeen> {
        let mut seen = self.seen();
        let now = self.since_began();
        seen.spans.entry(caller.to_owned()).or_insert(CallSpan {
            first_began: now,
            last_ended: now,
        });
        seen.running += 1;
        seen.most = seen.most.max(seen.running);
        if seen.running >= self.target && seen.reached.is_none() {
            seen.reached = Some(now);
            self.changed.notify_all();
        }
        seen
    }

    /// Counts a call of `caller` ended.
    fn leave(&self, caller: &str) {
        let end = self.since_began();
        let mut seen = self.seen();
        seen.running -= 1;
        if let Some(span) = seen.spans.get_mut(caller) {
            span.last_ended = end;
        }
    }

    /// Asserts that `target` calls ran at once, with no wait given up, and that no more ever did.
    fn assert_target_reached_never_passed(&self) {
        // A copy, since a call the loops' cancel left running on its blocking thread still ends.
        let seen = self.seen().clone();
        assert!(
            seen.reached.is_some() && !seen.is_missed,
            "{} calls ran at once only after a wait was given up, or never: {seen:#?}",
            self.target
        );
        assert!(
            seen.most <= self.target,
            "more than {} calls ran at once: {seen:#?}",
            self.target
        );
    }
}

/// Wraps [`SessionEnds`], holding its maps in an [`Overlap`].
struct CountingMaps {
    inner: SessionEnds,
    overlap: Arc<Overlap>,
}

impl Normalizer for CountingMaps {
    fn id(&self) -> &NormalizerId {
        self.inner.id()
    }

    fn version(&self) -> u32 {
        self.inner.version()
    }

    fn inputs(&self) -> &[scry_pipeline::RawInput] {
        self.inner.inputs()
    }

    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        self.overlap.hold(self.inner.id().as_str());
        self.inner.map(record)
    }
}

// Several workers competing for the pass permits, as the server runs them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "needs the services"]
async fn at_most_the_configured_normalize_passes_run_at_once() {
    assert_passes_reach_their_limit("permits").await;
}

// One worker, which a pass mapping on it would hold, so no other pass could reach its maps.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
#[ignore = "needs the services"]
async fn normalize_passes_reach_their_limit_on_one_runtime_worker() {
    assert_passes_reach_their_limit("permits-one-worker").await;
}

/// Runs six normalizers' loops under a limit of two passes at once, holding their maps until two
/// run at once, and asserts that two did and no more ever did. `name` names its databases.
async fn assert_passes_reach_their_limit(name: &str) {
    // Databases of their own, so each loop's first pass reads only this test's blocks.
    let database = DedicatedDatabase::new(name);
    let stores = Arc::new(stores_on((*database).clone()).await);
    let limit = std::num::NonZeroUsize::new(2).expect("2 is not zero");
    let overlap = Overlap::new(limit.get());
    let tenant = Uuid::from_u128(random());
    let bodies: Vec<String> = (1..=50).map(|n| n.to_string()).collect();
    let bodies: Vec<&str> = bodies.iter().map(String::as_str).collect();
    let (live, mut normalizers, mut loops) = (broadcast::channel(64).0, Vec::new(), Vec::new());
    for _ in 0..6 {
        let stream: StreamName = format!("test.s{}", hex()).parse().expect("valid stream");
        insert_logs(&database, tenant, &stream, &bodies).await;
        let normalizer = Arc::new(CountingMaps {
            inner: SessionEnds::new(
                format!("test.n{}", hex()).parse().expect("valid id"),
                stream,
            ),
            overlap: Arc::clone(&overlap),
        });
        let registered: Arc<dyn Normalizer> = Arc::<CountingMaps>::clone(&normalizer);
        loops.extend(normalizer_scans(
            &registered,
            &live,
            ServerConfig::default().pass_blocks_max,
        ));
        normalizers.push(normalizer);
    }
    let config = ServerConfig {
        parallel_normalize_passes: limit,
        ..replay_config()
    };
    let (tracker, cancel) = (TaskTracker::new(), CancellationToken::new());

    overlap.begin();
    crate::spawn_cursor_loops(
        crate::CursorLoops::new(
            loops,
            Vec::new(),
            Runner::new(&[], &[], &config),
            Arc::default(),
            open_feed(),
        ),
        &stores,
        &Arc::new(config),
        &Arc::default(),
        &tracker,
        &cancel,
    );
    tokio::time::timeout(Duration::from_secs(60), async {
        while normalizers
            .iter()
            .any(|n| n.inner.seen.load(Ordering::SeqCst) < bodies.len())
        {
            // test-wait: poll the normalizers' progress until the deadline.
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "every loop drains within the timeout: {:#?}",
            *overlap.seen()
        )
    });
    cancel.cancel();
    tracker.close();
    tracker.wait().await;

    overlap.assert_target_reached_never_passed();
}

/// [`EventsHarness`], holding the `ids` calls its scan makes in an [`Overlap`] and counting them.
struct CountingIds {
    inner: EventsHarness,
    seen: AtomicUsize,
    overlap: Arc<Overlap>,
}

#[scry_pipeline::async_trait]
impl Harness for CountingIds {
    fn def(&self) -> &scry_pipeline::HarnessDef {
        self.inner.def()
    }

    fn file_context(
        &self,
        surface: &scry_pipeline::JsonlTail,
        line: &[u8],
        ctx: &mut scry_pipeline::FileContext,
    ) {
        self.inner.file_context(surface, line, ctx);
    }

    fn ids(&self, raw: &scry_pipeline::RawRecord) -> scry_pipeline::NativeIds {
        self.overlap.hold("the harness's ids");
        self.seen.fetch_add(1, Ordering::SeqCst);
        self.inner.ids(raw)
    }

    fn sources(&self, roots: &Roots) -> Vec<Box<dyn scry_pipeline::Source>> {
        self.inner.sources(roots)
    }

    fn normalizers(&self) -> Vec<Box<dyn Normalizer>> {
        self.inner.normalizers()
    }

    fn linkers(&self) -> Vec<Box<dyn scry_pipeline::Linker>> {
        self.inner.linkers()
    }

    async fn detect(&self, host: &HostContext) -> scry_pipeline::Detection {
        self.inner.detect(host).await
    }

    fn telemetry_plan(
        &self,
        host: &HostContext,
        detection: &scry_pipeline::Detection,
    ) -> scry_pipeline::TelemetryPlan {
        self.inner.telemetry_plan(host, detection)
    }
}

// Several workers, as the server runs, where a worker that blocks stalls the others' store calls.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "needs the services"]
async fn the_replay_runner_and_a_harness_scan_share_the_scan_pass_permits() {
    // Databases of their own, so each loop's first pass reads only this test's blocks.
    let database = DedicatedDatabase::new("shared-permits");
    let stores = Arc::new(stores_on((*database).clone()).await);
    // The runner's permits, less the one it holds.
    let overlap = Overlap::new(replay_config().parallel_normalize_passes.get() - 1);
    let tenant = Uuid::from_u128(random());
    let live = broadcast::channel(64).0;

    // Three connector normalizers and a harness, each with 50 records to work through.
    let (mut normalizers, mut loops) = (Vec::new(), Vec::new());
    for _ in 0..3 {
        let stream: StreamName = format!("test.s{}", hex()).parse().expect("valid stream");
        let bodies: Vec<String> = (1..=50).map(|n| n.to_string()).collect();
        insert_logs(
            &database,
            tenant,
            &stream,
            &bodies.iter().map(String::as_str).collect::<Vec<_>>(),
        )
        .await;
        let normalizer = Arc::new(CountingMaps {
            inner: SessionEnds::new(
                format!("test.n{}", hex()).parse().expect("valid id"),
                stream,
            ),
            overlap: Arc::clone(&overlap),
        });
        let registered: Arc<dyn Normalizer> = Arc::<CountingMaps>::clone(&normalizer);
        loops.extend(normalizer_scans(
            &registered,
            &live,
            ServerConfig::default().pass_blocks_max,
        ));
        normalizers.push(normalizer);
    }
    let bodies: Vec<String> = (1..=50).map(|n| format!("a:{n}:v")).collect();
    insert_logs(
        &database,
        tenant,
        &EventsHarness::stream(),
        &bodies.iter().map(String::as_str).collect::<Vec<_>>(),
    )
    .await;
    let counting = Arc::new(CountingIds {
        inner: EventsHarness::new(1),
        seen: AtomicUsize::new(0),
        overlap: Arc::clone(&overlap),
    });
    let harness: Arc<dyn Harness> = Arc::<CountingIds>::clone(&counting);
    loops.extend(Scan::for_harness(
        &harness,
        &live,
        ServerConfig::default().pass_blocks_max,
    ));

    // The runner holds one of its permits throughout, as a replay does while it reads.
    let runner = Runner::new(&[Arc::clone(&harness)], &[], &replay_config());
    let held = Arc::clone(runner.permits())
        .acquire_owned()
        .await
        .expect("the semaphore is open");
    let (tracker, cancel) = (TaskTracker::new(), CancellationToken::new());
    overlap.begin();
    crate::spawn_cursor_loops(
        crate::CursorLoops::new(loops, Vec::new(), runner, Arc::default(), open_feed()),
        &stores,
        &Arc::new(ServerConfig::default()),
        &Arc::default(),
        &tracker,
        &cancel,
    );
    tokio::time::timeout(Duration::from_secs(60), async {
        while normalizers
            .iter()
            .any(|n| n.inner.seen.load(Ordering::SeqCst) < 50)
            || counting.seen.load(Ordering::SeqCst) < 50
        {
            // test-wait: poll both scans until the deadline.
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "every loop drains within the timeout: {:#?}",
            *overlap.seen()
        )
    });
    cancel.cancel();
    tracker.close();
    tracker.wait().await;
    drop(held);

    overlap.assert_target_reached_never_passed();
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_cursor_and_replay_loops_report_their_failing_passes_in_the_map_they_share() {
    // A ClickHouse database that doesn't exist fails every cursor pass at its first step;
    // nothing creates it, since only migrations do. The Postgres database of that name has no
    // tables, so every replay pass fails at its first read.
    let missing = DedicatedDatabase::new("missing");
    let stores = Arc::new(Stores {
        clickhouse: ClickHouse::new(&clickhouse_config(), missing.clone()),
        postgres: Postgres::connect(&postgres_config(), missing.clone())
            .await
            .expect("connects"),
    });
    let normalizer: Arc<dyn Normalizer> = Arc::new(SessionEnds::new(
        "test.ends".parse().expect("valid id"),
        "test.rows".parse().expect("valid stream"),
    ));
    let loops = normalizer_scans(
        &normalizer,
        &broadcast::channel(1).0,
        ServerConfig::default().pass_blocks_max,
    );
    let key = LoopKey::Cursor(loops[0].key().clone());
    let (tracker, cancel) = (TaskTracker::new(), CancellationToken::new());
    let config = ServerConfig {
        parallel_normalize_passes: std::num::NonZeroUsize::MIN,
        ..replay_config()
    };

    let failures = Arc::new(Failures::default());
    crate::spawn_cursor_loops(
        crate::CursorLoops::new(
            loops,
            Vec::new(),
            Runner::new(&[], &[], &config),
            Arc::default(),
            open_feed(),
        ),
        &stores,
        &Arc::new(config),
        &failures,
        &tracker,
        &cancel,
    );
    let [failing, replay_failing] = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let (Some(cursor), Some(replay)) =
                (failures.get(&key), failures.get(&LoopKey::Replay))
            {
                return [cursor, replay];
            }
            // test-wait: poll the failure map for both loops within the deadline.
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the first passes fail within the timeout");
    cancel.cancel();
    tracker.close();
    tracker.wait().await;

    assert!(
        failing
            .error
            .starts_with("cannot read the source tables' heads: "),
        "{}",
        failing.error
    );
    assert!(
        replay_failing
            .error
            .starts_with("cannot kill the failed partition rewrites: "),
        "{}",
        replay_failing.error
    );
}

/// A [`SessionLinker`] that panics on the `failing` session while `is_failing` holds.
struct FlakyLinker {
    inner: SessionLinker,
    failing: SessionId,
    is_failing: AtomicBool,
}

impl Linker for FlakyLinker {
    fn id(&self) -> &LinkerId {
        self.inner.id()
    }

    fn version(&self) -> u32 {
        self.inner.version()
    }

    fn unit(&self) -> UnitKind {
        self.inner.unit()
    }

    fn reads(&self) -> &[CoreTable] {
        self.inner.reads()
    }

    fn related(&self) -> Related {
        self.inner.related()
    }

    fn link(&self, input: &LinkInput<'_>) -> Vec<Link> {
        let fails =
            input.unit == Unit::Session(self.failing) && self.is_failing.load(Ordering::SeqCst);
        assert!(!fails, "a linker bug");
        self.inner.link(input)
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_settle_loop_reports_a_unit_that_fails_to_link_until_it_links() {
    let (_database, l) = Linking::isolated().await;
    // The failing unit settles first, so the other one linking shows the pass goes on past it:
    // units of one enqueue settle in unit id order.
    let [failing, linking] = {
        let mut ids = [random(), random()];
        ids.sort_unstable();
        ids.map(|id| SessionId::from_bytes(id.to_be_bytes()))
    };
    l.write(vec![
        l.origin.session(failing, None),
        l.origin.session(linking, None),
    ])
    .await;
    let config = settle_at_once();
    l.enqueue(&config).await;

    // The settle loop alone, over a linker that panics on one of the two queued units.
    let linker = Arc::new(FlakyLinker {
        inner: SessionLinker {
            id: l.linker.clone(),
            related: Related::SessionAncestors,
        },
        failing,
        is_failing: AtomicBool::new(true),
    });
    let consumer = Arc::new(LinkConsumer::Linker {
        linker: Arc::<FlakyLinker>::clone(&linker),
        owner: ExtId::from(&l.origin.harness),
    });
    let key = LoopKey::Settle(SettleLoop {
        id: l.linker.clone(),
        version: 1,
    });
    let (tracker, cancel) = (TaskTracker::new(), CancellationToken::new());
    let failures = Arc::new(Failures::default());
    crate::spawn_settle_loops(
        vec![consumer],
        &l.stores,
        &Arc::new(config),
        &failures,
        &tracker,
        &cancel,
        &watch::Sender::default(),
    );

    // The failed unit fails the pass, and the other unit links.
    let failing_run = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(run) = failures.get(&key) {
                return run;
            }
            // test-wait: poll the failure map for the linker within the deadline.
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the first pass fails within the timeout");
    assert_eq!(
        failing_run.error,
        format!(
            "cannot link 1 of the 2 due units, the last unit {failing}: linking the unit panicked"
        )
    );
    assert_eq!(l.batches(linking).await, [1]);
    assert_eq!(l.batches(failing).await, [0_u64; 0]);

    // The lag reports the failing run beside the cursors, though the loop has no cursor.
    let mut app =
        Arc::into_inner(app_on(Arc::clone(&l.stores), l.origin.tenant_id)).expect("one owner");
    app.settle_loops = Box::new([SettleLoop {
        id: l.linker.clone(),
        version: 1,
    }]);
    app.failures = Arc::clone(&failures);
    let lag = lag_from(Arc::new(app)).await;
    let settle_loops = lag["settle_loops"].as_array().expect("a settle loop list");
    assert_eq!(settle_loops.len(), 1);
    assert_eq!(settle_loops[0]["consumer"], l.linker.as_str());
    assert_eq!(settle_loops[0]["version"], 1);
    // A later pass of the run may have failed since, with the one unit left due.
    let last_error = settle_loops[0]["last_error"]
        .as_str()
        .expect("the run's error");
    assert!(
        last_error.starts_with("cannot link 1 of the ")
            && last_error.ends_with(&format!(
                " due units, the last unit {failing}: linking the unit panicked"
            )),
        "{last_error}"
    );
    assert_eq!(
        settle_loops[0]["failing_since"],
        serde_json::to_value(failing_run.since).expect("a time")
    );

    // Once the linker stops failing, the next pass links the unit and ends the run.
    linker.is_failing.store(false, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(10), async {
        while failures.get(&key).is_some() {
            // test-wait: poll for the linker failure to clear within ten seconds.
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("a pass links the unit within the timeout");
    cancel.cancel();
    tracker.close();
    tracker.wait().await;
    assert_eq!(l.batches(failing).await, [1]);
}

/// [`EventsHarness`]'s stores on databases of their own, with the loops and the replay runner
/// driven pass by pass.
struct Replaying {
    database: DedicatedDatabase,
    stores: Arc<Stores>,
    tenant: Uuid,
    heads: CachedHeads,
    live: broadcast::Sender<LiveEvent>,
}

impl Replaying {
    async fn new(label: &str) -> Self {
        let database = DedicatedDatabase::new(label);
        let stores = Arc::new(stores_on((*database).clone()).await);
        Self {
            database,
            stores,
            tenant: Uuid::from_u128(random()),
            heads: fresh(),
            live: broadcast::channel(64).0,
        }
    }

    /// Inserts one log per body, of the tenant on [`EventsHarness`]'s stream, as one block.
    async fn insert(&self, bodies: &[&str]) {
        self.insert_of(
            &bodies
                .iter()
                .map(|body| (self.tenant, *body))
                .collect::<Vec<_>>(),
        )
        .await;
    }

    /// Inserts one log per (tenant, body) on [`EventsHarness`]'s stream, as one block.
    async fn insert_of(&self, records: &[(Uuid, &str)]) {
        self.insert_on(&EventsHarness::stream(), records).await;
    }

    /// Inserts one log per (tenant, body) on `stream`, as one block.
    async fn insert_on(&self, stream: &StreamName, records: &[(Uuid, &str)]) {
        let (tenants, bodies): (Vec<String>, Vec<&str>) = records
            .iter()
            .map(|(tenant, body)| (tenant.to_string(), *body))
            .unzip();
        client_on(&self.database)
            .query(
                "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes, Body) \
                 SELECT toDateTime64('2026-01-02 03:04:05', 9), \
                   map('scry.tenant_id', record.1, 'scry.stream', {stream:String}), record.2 \
                 FROM (SELECT arrayJoin(arrayZip({tenants:Array(String)}, {bodies:Array(String)})) \
                   AS record)",
            )
            .param("stream", stream.as_str())
            .param("tenants", &tenants)
            .param("bodies", &bodies)
            .execute()
            .await
            .expect("inserts logs");
    }

    /// Inserts a block step's worth of blocks of [`EventsConnector`] records that name no
    /// session, a record each, so a record inserted before them lists in an older step of the
    /// connector than one inserted after.
    async fn fill_connector_step(&self) {
        // The settings write each row as a block of its own.
        client_on(&self.database)
            .query(
                "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes, Body) \
                 SELECT toDateTime64('2026-01-02 03:04:05', 9), \
                   map('scry.tenant_id', {tenant:String}, 'scry.stream', {stream:String}), \
                   '-:q:filler' \
                 FROM numbers({blocks:UInt64}) \
                 SETTINGS max_block_size = 1, min_insert_block_size_rows = 1",
            )
            .param("tenant", self.tenant.to_string())
            .param("stream", EventsConnector::stream().as_str())
            .param("blocks", STEP_BLOCKS)
            .execute()
            .await
            .expect("inserts logs");
    }

    /// Runs `harness`'s scan passes until each is idle, and stores its normalizers' versions as
    /// the ones its scans mapped with unless some are stored, as a start of `harness` would have.
    async fn normalize(&self, harness: &Arc<dyn Harness>) {
        let scans = Scan::for_harness(harness, &self.live, blocks(8));
        let owner = ExtId::from(&harness.def().kind);
        self.run_scans(&scans, &owner, &harness.storage_normalizers())
            .await;
    }

    /// Runs `connector`'s scan passes as [`Self::normalize`] runs a harness's.
    async fn normalize_connector(&self, connector: &dyn Connector) {
        let scans = Scan::for_connector(connector, &self.live, blocks(8));
        self.run_scans(&scans, connector.id(), &connector.normalizers())
            .await;
    }

    /// Runs `scans`, `owner`'s, until each is idle, and stores the versions of `normalizers`,
    /// `owner`'s, as the ones its scans mapped with unless some are stored.
    async fn run_scans(&self, scans: &[Scan], owner: &ExtId, normalizers: &[Box<dyn Normalizer>]) {
        for scan in scans {
            while scan.pass(&self.stores, &self.heads).await.expect("passes") == Progress::Advanced
            {
            }
        }
        store_scan_versions(
            &self.stores.postgres,
            owner,
            &running_normalizers(normalizers),
        )
        .await;
    }

    /// Starts `harness`'s scans, with a version-bump run when its normalizers' versions changed,
    /// and retires the recorded index version of every stream it doesn't read, as a start of it
    /// alone does.
    async fn start(&self, harness: &Arc<dyn Harness>) {
        self.start_owners(std::slice::from_ref(harness), &[]).await;
    }

    /// Starts the scans of `harnesses` and `connectors` and retires the recorded index version of
    /// every stream they don't read, as a start does; returns the version-bump runs it started.
    async fn start_owners(
        &self,
        harnesses: &[Arc<dyn Harness>],
        connectors: &[Box<dyn Connector>],
    ) -> Vec<ReplayId> {
        let heads = self
            .stores
            .clickhouse
            .read_heads()
            .await
            .expect("reads the heads");
        let starts = owner_starts(harnesses, connectors, &heads).expect("every raw table exists");
        let runs = self
            .stores
            .postgres
            .start_scans(&starts)
            .await
            .expect("starts the scans");
        retire_stale_index_versions(&self.stores.postgres, harnesses)
            .await
            .expect("retires the stale index versions");
        runs
    }

    /// Starts a run replaying session `native` of the tenant.
    async fn start_session(&self, harness: &Arc<dyn Harness>, native: &str) {
        self.stores
            .postgres
            .start_replay(&ReplayTrigger::Session {
                tenant_id: TenantId::from_uuid(self.tenant),
                harness: harness.def().kind.clone(),
                session_id: EventsHarness::session(native),
            })
            .await
            .expect("starts the run");
    }

    /// Starts a run replaying every record of `owner`.
    async fn start_owner(&self, owner: &ExtId) {
        self.stores
            .postgres
            .start_replay(&ReplayTrigger::Owner {
                owner: owner.clone(),
            })
            .await
            .expect("starts the run");
    }

    /// Runs `runner` until it finds nothing to do.
    async fn replay(&self, runner: &Runner) {
        while runner.pass(&self.stores).await.expect("replays") == Progress::Advanced {}
    }

    /// Leaves a saved plan of `harness`'s scan of the logs up to their newest block, as a live
    /// pass that fails before its inserts does.
    async fn save_plan(&self, harness: &Arc<dyn Harness>) {
        let Stores {
            clickhouse,
            postgres,
        } = &*self.stores;
        let uuid = head(clickhouse, LOGS).await.uuid;
        let hi = block_max(clickhouse, LOGS).await;
        drop(plan_cursor(postgres, logs_scan(harness), uuid, hi).await);
    }

    /// Where `harness`'s scan of the logs stands.
    async fn done_hi(&self, harness: &Arc<dyn Harness>) -> Option<u64> {
        self.scan_done_hi(logs_scan(harness)).await
    }

    /// Where `scan` stands; `None` before its cursor exists.
    async fn scan_done_hi(&self, scan: CursorKey) -> Option<u64> {
        let rows = self.stores.postgres.cursors(&[scan]).await.expect("reads");
        rows.first().map(CursorRow::done_hi)
    }

    /// `tenant`'s session events, as (session, event, title), duplicates kept.
    async fn events_of(&self, tenant: Uuid) -> Vec<(String, String, String)> {
        client_on(&self.database)
            .query(
                "SELECT lower(hex(session_id)), lower(hex(event_id)), assumeNotNull(title) \
                 FROM core_session_event WHERE tenant_id = {tenant:UUID} \
                 ORDER BY session_id, event_id, title",
            )
            .param("tenant", tenant.to_string())
            .fetch_all()
            .await
            .expect("reads core_session_event")
    }

    /// The tenant's session events, as (session, event, title), duplicates kept.
    async fn events(&self) -> Vec<(String, String, String)> {
        self.events_of(self.tenant).await
    }

    /// The titles of `tenant`'s session `session`'s events, sorted, duplicates kept.
    async fn titles_of(&self, tenant: Uuid, session: &str) -> Vec<String> {
        let session = EventsHarness::session(session).to_string();
        let mut titles: Vec<String> = self
            .events_of(tenant)
            .await
            .into_iter()
            .filter(|(of, _, _)| *of == session)
            .map(|(_, _, title)| title)
            .collect();
        titles.sort();
        titles
    }

    /// The titles of the tenant's session `session`'s events, sorted, duplicates kept.
    async fn titles(&self, session: &str) -> Vec<String> {
        self.titles_of(self.tenant, session).await
    }

    /// The reasons of the ends of the tenant's session `session`, sorted, duplicates kept.
    async fn ends(&self, session: &str) -> Vec<String> {
        client_on(&self.database)
            .query(
                "SELECT assumeNotNull(reason) FROM core_session_end \
                 WHERE tenant_id = {tenant:UUID} \
                   AND session_id = toFixedString(unhex({session:String}), 16) ORDER BY reason",
            )
            .param("tenant", self.tenant.to_string())
            .param("session", EventsHarness::session(session).to_string())
            .fetch_all()
            .await
            .expect("reads core_session_end")
    }

    /// The accounts of the tenant's quota samples, sorted, duplicates kept.
    async fn accounts(&self) -> Vec<String> {
        client_on(&self.database)
            .query(
                "SELECT assumeNotNull(account) FROM core_quota_sample \
                 WHERE tenant_id = {tenant:UUID} ORDER BY account",
            )
            .param("tenant", self.tenant.to_string())
            .fetch_all()
            .await
            .expect("reads core_quota_sample")
    }

    /// `tenant`'s records `normalizer` counted, of every version, as (mapped, duplicate).
    async fn mapped_and_duplicate_in(&self, tenant: Uuid, normalizer: &str) -> (u64, u64) {
        client_on(&self.database)
            .query(
                "SELECT sum(mapped_count), sum(duplicate_count) FROM core_pipeline_range \
                 WHERE tenant_id = {tenant:UUID} AND CAST(normalizer, 'String') = {normalizer:String}",
            )
            .param("tenant", tenant.to_string())
            .param("normalizer", normalizer)
            .fetch_one()
            .await
            .expect("reads core_pipeline_range")
    }

    /// The tenant's records `normalizer` counted, of every version, as (mapped, duplicate).
    async fn mapped_and_duplicate_of(&self, normalizer: &str) -> (u64, u64) {
        self.mapped_and_duplicate_in(self.tenant, normalizer).await
    }

    /// The tenant's record counts per normalizer and version, as (normalizer, version, mapped,
    /// unmapped).
    async fn counts_by_normalizer(&self) -> Vec<(String, u32, u64, u64)> {
        client_on(&self.database)
            .query(
                "SELECT CAST(normalizer, 'String'), normalizer_version, sum(mapped_count), \
                   sum(unmapped_count) FROM core_pipeline_range \
                 WHERE tenant_id = {tenant:UUID} GROUP BY ALL ORDER BY ALL",
            )
            .param("tenant", self.tenant.to_string())
            .fetch_all()
            .await
            .expect("reads core_pipeline_range")
    }

    /// The tenant's range counts, as (mapped, duplicate) per row, in block order.
    async fn range_counts(&self) -> Vec<(u64, u64)> {
        client_on(&self.database)
            .query(
                "SELECT mapped_count, duplicate_count FROM core_pipeline_range \
                 WHERE tenant_id = {tenant:UUID} ORDER BY block_first",
            )
            .param("tenant", self.tenant.to_string())
            .fetch_all()
            .await
            .expect("reads core_pipeline_range")
    }

    /// Writes `rows` as another owner's normalizer would, under a cursor of its own.
    async fn write_foreign(&self, rows: impl IntoIterator<Item = CoreRow>) {
        let Stores {
            clickhouse,
            postgres,
        } = &*self.stores;
        let uuid = head(clickhouse, LOGS).await.uuid;
        let plan = plan_cursor(postgres, scan_key(), uuid, 1).await;
        for table in TableRows::group(rows) {
            clickhouse
                .insert_new_core(table, &plan, &BTreeSet::new())
                .await
                .expect("inserts");
        }
        plan.finish()
            .await
            .expect("finishes")
            .release()
            .await
            .expect("releases");
    }

    /// Writes line `line` of `call`'s stored call lines, of the tenant's `session` on `account`,
    /// in batch `generation`, as the `core.call_lines` consumer would.
    async fn write_call_line(
        &self,
        session: SessionId,
        call: EventId,
        line: u32,
        generation: u64,
        account: &str,
    ) {
        client_on(&self.database)
            .query(
                "INSERT INTO core_llm_call_line \
                    (tenant_id, session_id, llm_call_id, line, generation, account) \
                 SELECT {tenant:UUID}, toFixedString(unhex({session:String}), 16), \
                    toFixedString(unhex({call:String}), 16), {line:UInt32}, \
                    {generation:UInt64}, {account:String}",
            )
            .param("tenant", self.tenant.to_string())
            .param("session", session.to_string())
            .param("call", call.to_string())
            .param("line", line)
            .param("generation", generation)
            .param("account", account)
            .execute()
            .await
            .expect("writes a call line");
    }

    /// Writes a stored facts row of `session` at `generation`, titled `title`, as the
    /// `core.session_facts` consumer would.
    async fn write_session_fact_titled(&self, session: SessionId, generation: u64, title: &str) {
        client_on(&self.database)
            .query(
                "INSERT INTO core_session_fact (tenant_id, session_id, root_session_id, \
                    generation, title) \
                 SELECT {tenant:UUID}, toFixedString(unhex({session:String}), 16), \
                    toFixedString(unhex({session:String}), 16), {generation:UInt64}, \
                    {title:String}",
            )
            .param("tenant", self.tenant.to_string())
            .param("session", session.to_string())
            .param("generation", generation)
            .param("title", title)
            .execute()
            .await
            .expect("writes a session's facts");
    }

    /// Each visible stored session title of `tenant`, by session.
    async fn read_stored_titles(&self, tenant: TenantId) -> BTreeMap<SessionId, String> {
        let rows: Vec<(String, String)> = client_on(&self.database)
            .query(
                "SELECT lower(hex(session_id)), ifNull(title, '') FROM core_session_fact FINAL \
             WHERE tenant_id = {tenant:UUID} ORDER BY session_id",
            )
            .param("tenant", tenant.to_string())
            .fetch_all()
            .await
            .expect("reads stored titles");
        rows.into_iter()
            .map(|(session, title)| (session.parse().expect("hex session id"), title))
            .collect()
    }

    /// How many of the tenant's stored call lines of `session` a reader sees.
    async fn call_line_count(&self, session: SessionId) -> u64 {
        client_on(&self.database)
            .query(
                "SELECT count() FROM core_llm_call_line WHERE tenant_id = {tenant:UUID} \
                 AND session_id = toFixedString(unhex({session:String}), 16)",
            )
            .param("tenant", self.tenant.to_string())
            .param("session", session.to_string())
            .fetch_one()
            .await
            .expect("counts the call lines")
    }

    /// Runs the first try of the next plan of `harness`'s normalizer, which lands only its first
    /// chunk of rows, leaving out `replaying`'s sessions, and then fails.
    async fn fail_after_one_chunk(
        &self,
        harness: &Arc<dyn Harness>,
        replaying: &BTreeSet<(TenantId, SessionId)>,
    ) {
        let normalizer = harness
            .normalizers()
            .into_iter()
            .next()
            .expect("one normalizer");
        self.land_one_chunk(
            logs_scan(harness),
            normalizer,
            Some(&**harness),
            &EventsHarness::stream(),
            replaying,
        )
        .await;
    }

    /// Runs the first try of the next plan of `connector`'s scan of the logs, which lands only
    /// its first chunk of rows and then fails.
    async fn fail_connector_after_one_chunk(&self, connector: &dyn Connector) {
        let normalizer = connector
            .normalizers()
            .into_iter()
            .next()
            .expect("one normalizer");
        let scan = CursorKey::Scan {
            owner: connector.id().clone(),
            table: RawTable::Logs,
        };
        self.land_one_chunk(
            scan,
            normalizer,
            None,
            &EventsConnector::stream(),
            &BTreeSet::new(),
        )
        .await;
    }

    /// Plans `scan`'s next range of `stream`'s logs, indexes it by session for `harness`, maps it
    /// with `normalizer` and lands only the first chunk of its rows, leaving out `replaying`'s
    /// sessions, keeping the plan saved.
    async fn land_one_chunk(
        &self,
        scan: CursorKey,
        normalizer: Box<dyn Normalizer>,
        harness: Option<&dyn Harness>,
        stream: &StreamName,
        replaying: &BTreeSet<(TenantId, SessionId)>,
    ) {
        let Stores {
            clickhouse,
            postgres,
        } = &*self.stores;
        let uuid = head(clickhouse, LOGS).await.uuid;
        let hi = block_max(clickhouse, LOGS).await;
        let plan = plan_cursor(postgres, scan, uuid, hi).await;
        let records = clickhouse
            .read_raw(
                RawTable::Logs,
                plan.range(),
                std::slice::from_ref(stream),
                &|_| true,
                usize::MAX,
            )
            .await
            .expect("reads")
            .expect("an unbounded read fits")
            .records;
        if let Some(harness) = harness {
            clickhouse
                .insert_session_blocks(&session_blocks(harness, RawTable::Logs, &records), &plan)
                .await
                .expect("indexes");
        }
        let MappedRange { tables, .. } = MappedRange::from_records(
            &[Arc::from(normalizer)],
            harness,
            &records,
            &PurgeReach::default(),
        );
        let [table] = <[TableRows; 1]>::try_from(tables).expect("one table");
        clickhouse
            .insert_new_core_partly(table, &plan, replaying, 1)
            .await
            .expect("inserts");
        drop(plan);
    }

    /// Runs the first try of the next plan of `harness`'s scan of the logs up to its record counts:
    /// it lands every row and count of the plan, as a pass does, and stops before finishing it.
    async fn stop_before_finish(&self, harness: &Arc<dyn Harness>) {
        let Stores {
            clickhouse,
            postgres,
        } = &*self.stores;
        let uuid = head(clickhouse, LOGS).await.uuid;
        let hi = block_max(clickhouse, LOGS).await;
        let plan = plan_cursor(postgres, logs_scan(harness), uuid, hi).await;
        let records = clickhouse
            .read_raw(
                RawTable::Logs,
                plan.range(),
                &[EventsHarness::stream()],
                &|_| true,
                usize::MAX,
            )
            .await
            .expect("reads")
            .expect("an unbounded read fits")
            .records;
        clickhouse
            .insert_session_blocks(&session_blocks(&**harness, RawTable::Logs, &records), &plan)
            .await
            .expect("indexes");
        let normalizers: Vec<Arc<dyn Normalizer>> = harness
            .storage_normalizers()
            .into_iter()
            .map(Arc::from)
            .collect();
        let MappedRange { tables, counts, .. } = MappedRange::from_records(
            &normalizers,
            Some(&**harness),
            &records,
            &PurgeReach::default(),
        );
        let replaying = BTreeSet::new();
        let mut first_writers = BTreeSet::new();
        for table in tables {
            let written = clickhouse
                .insert_new_core(table, &plan, &replaying)
                .await
                .expect("inserts");
            first_writers.extend(written.first_writers);
        }
        let range_counts = range_count_rows(
            counts,
            &normalizers,
            Some(&harness.def().versions),
            RawTable::Logs,
            &first_writers,
            |normalizer| {
                let (normalizer, plan) = (normalizer.id().clone(), &plan);
                move |key| plan.range_count_id(&normalizer, key)
            },
        );
        clickhouse
            .insert_range_counts(range_counts, &plan, &replaying)
            .await
            .expect("inserts the counts");
        drop(plan);
    }

    /// The generations of `linker`'s batches of the tenant's unit `unit`, ascending.
    async fn generations(&self, linker: &LinkerId, unit: EventId) -> Vec<u64> {
        client_on(&self.database)
            .query(
                "SELECT generation FROM core_link WHERE tenant_id = {tenant:UUID} \
                 AND linker = {linker:String} AND unit = unhex({unit:String}) AND kind = 'batch' \
                 ORDER BY generation",
            )
            .param("tenant", self.tenant.to_string())
            .param("linker", linker.as_str())
            .param("unit", unit.to_string())
            .fetch_all()
            .await
            .expect("reads core_link")
    }
}

/// One linker of [`EventsHarness`]'s harness, its cursors open, linked pass by pass.
struct EventsLinking {
    consumer: Arc<LinkConsumer>,
    cursors: Vec<LinkCursor>,
}

impl EventsLinking {
    /// Opens `linker`'s cursors on `stores`.
    async fn open(stores: &Stores, linker: Arc<dyn scry_pipeline::Linker>) -> Self {
        let consumer = Arc::new(LinkConsumer::Linker {
            linker,
            owner: ExtId::from(&EventsHarness::kind()),
        });
        let cursors: Vec<LinkCursor> = LinkCursor::for_consumer(&consumer).collect();
        let running: Vec<CursorKey> = cursors.iter().map(|cursor| cursor.key().clone()).collect();
        link::prepare(stores, &[Arc::clone(&consumer)], &running)
            .await
            .expect("opens the cursors");
        Self { consumer, cursors }
    }

    /// Queues each unit with new rows, then links every queued unit.
    async fn link(&self, stores: &Arc<Stores>) {
        for cursor in &self.cursors {
            while cursor
                .pass(stores, &fresh(), &settle_at_once())
                .await
                .expect("passes")
                == Progress::Advanced
            {}
        }
        self.consumer
            .settle(stores, &settle_at_once())
            .await
            .expect("settles");
    }
}

/// Holds the next map of a [`Parked`] normalizer, once armed, until the test lets it go.
#[derive(Default)]
struct Park {
    armed: std::sync::Mutex<Option<(oneshot::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
}

impl Park {
    /// Arms the park: the next map says on the first channel that it is held, then waits for
    /// the second.
    fn arm(&self) -> (oneshot::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (held, parked) = oneshot::channel();
        let (release, released) = std::sync::mpsc::channel();
        *self.armed.lock().expect("no map panicked") = Some((held, released));
        (parked, release)
    }

    /// Holds the calling map while the park is armed, and disarms it.
    fn hold(&self) {
        let armed = self.armed.lock().expect("no map panicked").take();
        if let Some((held, released)) = armed {
            // A test that stopped waiting drops its end; the map then goes on rather than block
            // for good.
            let _ = held.send(());
            let _ = released.recv();
        }
    }
}

/// A normalizer whose maps first wait at its `park`.
struct Parked {
    inner: Box<dyn Normalizer>,
    park: Arc<Park>,
}

impl Normalizer for Parked {
    fn id(&self) -> &NormalizerId {
        self.inner.id()
    }

    fn version(&self) -> u32 {
        self.inner.version()
    }

    fn inputs(&self) -> &[scry_pipeline::RawInput] {
        self.inner.inputs()
    }

    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        self.park.hold();
        self.inner.map(record)
    }
}

/// [`EventsHarness`] at `version`, its normalizer [`Parked`] at `map_park` and its `ids` at
/// `ids_park`, with the normalizers and linkers `normalizers` and `linkers` build beside its own.
struct Extended {
    inner: EventsHarness,
    map_park: Arc<Park>,
    ids_park: Arc<Park>,
    normalizers: fn() -> Vec<Box<dyn Normalizer>>,
    linkers: fn() -> Vec<Box<dyn scry_pipeline::Linker>>,
}

impl Extended {
    fn new(
        version: u32,
        normalizers: fn() -> Vec<Box<dyn Normalizer>>,
        linkers: fn() -> Vec<Box<dyn scry_pipeline::Linker>>,
    ) -> Self {
        Self {
            inner: EventsHarness::new(version),
            map_park: Arc::default(),
            ids_park: Arc::default(),
            normalizers,
            linkers,
        }
    }
}

#[scry_pipeline::async_trait]
impl Harness for Extended {
    fn def(&self) -> &scry_pipeline::HarnessDef {
        self.inner.def()
    }

    fn file_context(
        &self,
        surface: &scry_pipeline::JsonlTail,
        line: &[u8],
        ctx: &mut scry_pipeline::FileContext,
    ) {
        self.inner.file_context(surface, line, ctx);
    }

    fn ids(&self, raw: &scry_pipeline::RawRecord) -> scry_pipeline::NativeIds {
        self.ids_park.hold();
        self.inner.ids(raw)
    }

    fn sources(&self, roots: &Roots) -> Vec<Box<dyn scry_pipeline::Source>> {
        self.inner.sources(roots)
    }

    fn normalizers(&self) -> Vec<Box<dyn Normalizer>> {
        let own = self.inner.normalizers().into_iter().map(|inner| {
            Box::new(Parked {
                inner,
                park: Arc::clone(&self.map_park),
            }) as Box<dyn Normalizer>
        });
        own.chain((self.normalizers)()).collect()
    }

    fn linkers(&self) -> Vec<Box<dyn scry_pipeline::Linker>> {
        let mut linkers = self.inner.linkers();
        linkers.extend((self.linkers)());
        linkers
    }

    async fn detect(&self, host: &HostContext) -> scry_pipeline::Detection {
        self.inner.detect(host).await
    }

    fn telemetry_plan(
        &self,
        host: &HostContext,
        detection: &scry_pipeline::Detection,
    ) -> scry_pipeline::TelemetryPlan {
        self.inner.telemetry_plan(host, detection)
    }
}

/// The id of [`Extended`]'s turn linker.
fn turn_linker_id() -> LinkerId {
    "test-replay.turns".parse().expect("a valid id")
}

/// [`EventsHarness`] at `version` with a turn linker beside its own linker.
fn with_turns(version: u32) -> Extended {
    Extended::new(version, Vec::new, || {
        vec![Box::new(EmptyBatchLinker::turns(turn_linker_id()))]
    })
}

/// A Codex span row of another owner, of `session`'s turn `turn` in trace `trace`.
fn foreign_span(r: &Replaying, session: &str, turn: &str, trace: &TraceId) -> CoreRow {
    let connector = RowOrigin {
        tenant_id: TenantId::from_uuid(r.tenant),
        harness: "test-connector".parse().expect("a valid kind"),
        ts: later(),
    };
    CoreRow::CodexLlmCallSpan(Box::new(scry_schema::CodexLlmCallSpanRow {
        header: connector.header(EventId::from_bytes(random().to_be_bytes())),
        session_id: Some(EventsHarness::session(session)),
        turn_id: Some(EventsHarness::turn(session, turn)),
        kind: scry_schema::CodexSpanKind::Sampling,
        trace_id: trace.clone(),
        span_id: format!("{:016x}", random() >> 64)
            .parse()
            .expect("a valid span id"),
        parent_span_id: None,
        start_time: later(),
        end_time: later(),
        check: scry_schema::TokenCheck::default(),
    }))
}

fn events_harness(version: u32) -> Arc<dyn Harness> {
    Arc::new(EventsHarness::new(version))
}

fn runner(harness: &Arc<dyn Harness>) -> Runner {
    Runner::new(&[Arc::clone(harness)], &[], &replay_config())
}

/// A runner's config that never waits for ClickHouse memory, which the shared dev server rarely
/// has to spare, or for disk past its reserve, which a CI runner may not have.
fn replay_config() -> ServerConfig {
    ServerConfig {
        replay_memory_headroom_mib: 0,
        replay_disk_headroom_mib: 0,
        ..ServerConfig::default()
    }
}

/// A value whose title [`EventsHarness`] pads to about 450 kB: two rows of it fill one insert
/// chunk.
fn large(value: &str) -> String {
    format!("{value}+450000")
}

/// `harness`'s scan of the logs.
fn logs_scan(harness: &Arc<dyn Harness>) -> CursorKey {
    CursorKey::Scan {
        owner: ExtId::from(&harness.def().kind),
        table: RawTable::Logs,
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_version_bump_rewrites_every_session_from_raw_keeping_each_event_once() {
    let r = Replaying::new("bump").await;
    let v1 = events_harness(1);
    r.insert(&["a:1:first", "a:2:second", "b:1:third"]).await;
    // A later record of an event already stored: the first record's row stays.
    r.insert(&["a:1:later"]).await;
    r.normalize(&v1).await;
    assert_eq!(r.titles("a").await, ["v1:first", "v1:second"]);

    // A bump leaves the harness's scan where it stands, and its run rewrites both sessions.
    let v2 = events_harness(2);
    let stood = r.done_hi(&v1).await.expect("the old version ran");
    r.start(&v2).await;
    assert_eq!(r.done_hi(&v2).await, Some(stood));
    r.replay(&runner(&v2)).await;
    assert_eq!(r.titles("a").await, ["v2:first", "v2:second"]);
    assert_eq!(r.titles("b").await, ["v2:third"]);
    assert_eq!(r.events().await.len(), 3, "each event once");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_version_bump_replays_only_records_of_the_streams_its_changed_normalizers_read() {
    fn other_stream() -> StreamName {
        "test-replay.other".parse().expect("a valid stream")
    }
    let harness = |version| -> Arc<dyn Harness> {
        Arc::new(Extended::new(
            version,
            || {
                vec![Box::new(SessionEnds::new(
                    "test-replay.other".parse().expect("a valid id"),
                    other_stream(),
                ))]
            },
            Vec::new,
        ))
    };
    let r = Replaying::new("bump-streams").await;
    let v1 = harness(1);
    r.insert(&["a:1:first", "-:1:quota"]).await;
    r.insert_on(
        &other_stream(),
        &[(r.tenant, "b:1:second"), (r.tenant, "-:2:quota")],
    )
    .await;
    r.normalize(&v1).await;

    let v2 = harness(2);
    r.start(&v2).await;
    r.replay(&runner(&v2)).await;
    assert_eq!(r.titles("a").await, ["v2:first"]);
    let [run] = r
        .stores
        .postgres
        .read_newest_replays(None, 1)
        .await
        .expect("reads the run")
        .try_into()
        .expect("one run");
    assert_eq!(
        (run.steps_done, run.steps_total),
        (2, Some(2)),
        "session a and the block of the events stream's record of no session"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_claude_forks_copied_request_survives_an_upgrade_and_a_late_original() {
    let fixture = Replaying::new("copied-request").await;
    let harness: Arc<dyn Harness> = Arc::new(scry_harness_claude_code::ClaudeCode::default());
    let stream: StreamName = "claude-code.transcript".parse().expect("a valid stream");
    let mut reply = serde_json::json!({
        "type": "assistant", "timestamp": "2026-01-02T03:04:05Z", "sessionId": "fork",
        "uuid": "answer", "requestId": "request", "requestSessionId": "original",
        "message": {
            "model": "claude-opus-5-5", "role": "assistant", "stop_reason": "end_turn",
            "content": [{"type": "text", "text": "Done."}],
            "usage": {"input_tokens": 8, "output_tokens": 5}
        }
    });
    let client = client_on(&fixture.database);
    let calls = || async {
        client
            .query(
                "SELECT lower(hex(session_id)), input_uncached, output FROM core_llm_call \
                 WHERE tenant_id = {tenant:UUID} ORDER BY ALL",
            )
            .param("tenant", fixture.tenant.to_string())
            .fetch_all::<(String, Option<u64>, Option<u64>)>()
            .await
            .expect("reads all calls")
    };
    let owner = Owner::Harness(&harness.def().kind);
    let session = |name: &str| SessionId::derive(owner, &[&name.parse().expect("a valid session")]);
    let id = ExtId::from(&harness.def().kind);
    let mut versions = running_normalizers(&harness.normalizers());
    let transcript = versions
        .iter_mut()
        .find(|v| v.normalizer.as_str() == "claude-code.conversation.transcript")
        .expect("the transcript reader");
    transcript.version = 17;
    store_scan_versions(&fixture.stores.postgres, &id, &versions).await;
    // The old reader charged the copied request to the fork before seeing the original.
    fixture
        .insert_on(&stream, &[(fixture.tenant, &reply.to_string())])
        .await;
    // The copy is the fork's only surviving record. Reindexing moves its entire block
    // to the requester, leaving nothing indexed under the old owner.
    client
        .query(
            "INSERT INTO core_session_block \
             SELECT {tenant:UUID}, 'claude-code', unhex({fork:String}), 'raw_otel_logs', \
             {stream:String}, _block_number, 1, 2, Timestamp FROM raw_otel_logs",
        )
        .param("tenant", fixture.tenant.to_string())
        .param("fork", session("fork").to_string())
        .param("stream", stream.as_str())
        .execute()
        .await
        .expect("seeds the old session index");
    let call = scry_schema::LlmCallId::derive(owner, &[&"request".parse().expect("a request")]);
    client
        .query(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, \
            request_id, input_uncached, output) VALUES ({tenant:UUID}, unhex({call:String}), \
            '2026-01-02 03:04:05', {stream:String}, unhex({fork:String}), 'request', 8, 5)",
        )
        .param("tenant", fixture.tenant.to_string())
        .param("call", call.to_string())
        .param("stream", stream.as_str())
        .param("fork", session("fork").to_string())
        .execute()
        .await
        .expect("seeds the old call");
    assert_eq!(
        calls().await,
        [(session("fork").to_string(), Some(8), Some(5))]
    );

    fixture.start(&harness).await;
    let runner = runner(&harness);
    fixture.replay(&runner).await;
    let expected = [(session("original").to_string(), Some(8), Some(5))];
    assert_eq!(calls().await, expected);

    reply["sessionId"] = serde_json::json!("original");
    reply["requestSessionId"] = serde_json::Value::Null;
    fixture
        .insert_on(&stream, &[(fixture.tenant, &reply.to_string())])
        .await;
    fixture.normalize(&harness).await;
    assert_eq!(calls().await, expected);
    fixture.start_owner(&id).await;
    fixture.replay(&runner).await;
    assert_eq!(calls().await, expected);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn claude_fork_child_replay_preserves_launch_usage_until_parent_replay() {
    use serde_json::json;

    let fixture = Replaying::new("fork-replay").await;
    let harness: Arc<dyn Harness> = Arc::new(scry_harness_claude_code::ClaudeCode::default());
    let owner = Owner::Harness(&harness.def().kind);
    let native = |id: &str| -> NativeId { id.parse().expect("a valid id") };
    let child = SessionId::derive(owner, &[&native("child")]);
    let parent = SessionId::derive(owner, &[&native("parent")]);
    let call = scry_schema::LlmCallId::derive(owner, &[&native("req_launch")]);
    let mut launch = json!({
        "type": "assistant", "timestamp": "2026-01-02T03:04:05Z", "sessionId": "parent",
        "uuid": "launch", "parentUuid": null, "requestId": "req_launch",
        "message": {
            "model": "claude-opus-5-5", "role": "assistant", "stop_reason": "tool_use",
            "content": [{"type": "tool_use", "name": "Agent", "id": "tool_1", "input": {}}],
            "usage": {"input_tokens": 8, "output_tokens": 5}
        }
    });
    let original = launch.to_string();
    launch["uuid"] = json!("inherited");
    launch["agentId"] = json!("child");
    launch["isSidechain"] = json!(true);
    let stream = "claude-code.transcript".parse().expect("a valid stream");
    fixture
        .insert_on(&stream, &[(fixture.tenant, &launch.to_string())])
        .await;
    fixture
        .insert_on(&stream, &[(fixture.tenant, &original)])
        .await;

    // The old scan saw both lines, but the child's copy won the shared request id.
    let client = client_on(&fixture.database);
    client
        .query(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, \
                request_id, input_uncached, output) VALUES ({tenant:UUID}, unhex({call:String}), \
                '2026-01-02 03:04:05', {stream:String}, unhex({child:String}), 'req_launch', 8, 5)",
        )
        .param("tenant", fixture.tenant.to_string())
        .param("call", call.to_string())
        .param("stream", stream.as_str())
        .param("child", child.to_string())
        .execute()
        .await
        .expect("seeds the child-owned call");
    let logs = head(&fixture.stores.clickhouse, LOGS).await;
    let hi = logs.block_max.expect("the launch records");
    plan_cursor(&fixture.stores.postgres, logs_scan(&harness), logs.uuid, hi)
        .await
        .finish()
        .await
        .expect("finishes the old scan")
        .release()
        .await
        .expect("releases the cursor");

    let runner = runner(&harness);
    let replay = async |session_id| {
        fixture
            .stores
            .postgres
            .start_replay(&ReplayTrigger::Session {
                tenant_id: TenantId::from_uuid(fixture.tenant),
                harness: harness.def().kind.clone(),
                session_id,
            })
            .await
            .expect("starts a session replay");
        fixture.replay(&runner).await;
    };
    let calls = || async {
        client
            .query(
                "SELECT lower(hex(session_id)), lower(hex(event_id)), input_uncached, output \
                 FROM core_llm_call WHERE tenant_id = {tenant:UUID} ORDER BY ALL",
            )
            .param("tenant", fixture.tenant.to_string())
            .fetch_all::<(String, String, Option<u64>, Option<u64>)>()
            .await
            .expect("reads all billable calls")
    };
    let expected = |session: SessionId| (session.to_string(), call.to_string(), Some(8), Some(5));
    assert_eq!(calls().await, [expected(child)]);

    replay(child).await;
    assert_eq!(calls().await.len(), 0);
    let evidence: String = client
        .query(
            "SELECT attributes['claude-code.fork_usage'] FROM core_message \
             WHERE tenant_id = {tenant:UUID} AND session_id = unhex({child:String}) \
               AND is_injected AND llm_call_id IS NULL",
        )
        .param("tenant", fixture.tenant.to_string())
        .param("child", child.to_string())
        .fetch_one()
        .await
        .expect("the child retained its injected launch");
    let usage: serde_json::Value = serde_json::from_str(&evidence).expect("fork usage is JSON");
    assert_eq!(usage["call_id"], call.to_string());
    assert_eq!(usage["tokens"]["input_uncached"], 8);
    assert_eq!(usage["tokens"]["output"], 5);

    replay(parent).await;
    assert_eq!(calls().await, [expected(parent)]);
}

// A connector's first start and its version bump each start a run that replays its history, as
// a harness's do, its rows of a session and of none alike, while its scan keeps its position: each
// of its records counts once, under the running version, and a run of the connector alone keeps
// it so.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_connector_version_bump_replays_its_history_counting_each_record_once() {
    let r = Replaying::new("connector-bump").await;
    let connector = |version| -> Box<dyn Connector> { Box::new(EventsConnector::new(version)) };
    let scan = CursorKey::Scan {
        owner: EventsConnector::ext_id(),
        table: RawTable::Logs,
    };
    let counts = || async {
        let mut counts = r.counts_by_normalizer().await;
        counts.retain(|(normalizer, ..)| normalizer == "test-connector.events");
        counts
    };
    r.insert_on(
        &EventsConnector::stream(),
        &[(r.tenant, "a:1:first"), (r.tenant, "-:q:sample")],
    )
    .await;

    // A first start, with no stored versions, creates the scan at the head and replays the
    // records before it.
    let runs = r.start_owners(&[], &[connector(1)]).await;
    assert_eq!(
        runs.len(),
        1,
        "a first start replays the connector's history"
    );
    let head = r
        .scan_done_hi(scan.clone())
        .await
        .expect("the start created the scan");
    r.normalize_connector(&*connector(1)).await;
    r.replay(&Runner::new(&[], &[connector(1)], &replay_config()))
        .await;
    assert_eq!(r.titles("a").await, ["v1:first"]);
    assert_eq!(
        counts().await,
        [("test-connector.events".to_owned(), 1, 2, 0)]
    );

    // A record past the scan moves the raw head, so a scan recreated at the head would stand
    // past it.
    r.insert_on(&EventsConnector::stream(), &[(r.tenant, "b:1:between")])
        .await;

    // A bump keeps the scan where it stands, its run rewrites both rows, and the scan maps the
    // record past it.
    let runs = r.start_owners(&[], &[connector(2)]).await;
    assert_eq!(runs.len(), 1, "a bump replays the connector's history");
    assert_eq!(r.scan_done_hi(scan).await, Some(head));
    let runner = Runner::new(&[], &[connector(2)], &replay_config());
    r.normalize_connector(&*connector(2)).await;
    r.replay(&runner).await;
    assert_eq!(r.titles("a").await, ["v2:first"]);
    assert_eq!(r.titles("b").await, ["v2:between"]);
    assert_eq!(r.accounts().await, ["v2:sample"]);
    assert_eq!(
        counts().await,
        [("test-connector.events".to_owned(), 2, 3, 0)]
    );

    // A later record, then a run of the connector alone.
    r.insert_on(&EventsConnector::stream(), &[(r.tenant, "a:2:second")])
        .await;
    r.normalize_connector(&*connector(2)).await;
    r.start_owner(&EventsConnector::ext_id()).await;
    r.replay(&runner).await;
    assert_eq!(r.titles("a").await, ["v2:first", "v2:second"]);
    assert_eq!(r.titles("b").await, ["v2:between"]);
    assert_eq!(
        counts().await,
        [("test-connector.events".to_owned(), 2, 4, 0)]
    );
}

// A connector's step that fails after swapping its rows and before swapping its counts counts each
// record once on its retry, under the running version, as the first try would have.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_connector_step_retried_after_its_count_swap_failed_counts_each_record_once() {
    let r = Replaying::new("connector-count-retry").await;
    let connector = |version| -> Box<dyn Connector> { Box::new(EventsConnector::new(version)) };
    r.insert_on(
        &EventsConnector::stream(),
        &[
            (r.tenant, "a:1:x"),
            (r.tenant, "a:1:again"),
            (r.tenant, "b:1:y"),
        ],
    )
    .await;
    r.start_owners(&[], &[connector(1)]).await;
    r.replay(&Runner::new(&[], &[connector(1)], &replay_config()))
        .await;
    assert_eq!(
        r.mapped_and_duplicate_of("test-connector.events").await,
        (2, 1)
    );

    r.start_owners(&[], &[connector(2)]).await;
    let client = client_on(&r.database);
    client
        .query(
            "ALTER TABLE core_pipeline_range ADD CONSTRAINT refuse CHECK normalizer_version != 2",
        )
        .execute()
        .await
        .expect("adds the constraint");
    let runner = Runner::new(&[], &[connector(2)], &replay_config());
    loop {
        match runner.pass(&r.stores).await {
            Ok(Progress::Advanced) => {}
            Ok(Progress::Idle | Progress::Behind(_)) => panic!("the count swap fails"),
            Err(error) => {
                assert!(
                    matches!(error, replay::ReplayError::SwapCounts(_)),
                    "{error:?}"
                );
                break;
            }
        }
    }
    assert_eq!(r.titles("a").await, ["v2:x"], "the rows swapped first");

    client
        .query("ALTER TABLE core_pipeline_range DROP CONSTRAINT refuse")
        .execute()
        .await
        .expect("drops the constraint");
    r.replay(&runner).await;
    assert_eq!(r.titles("a").await, ["v2:x"]);
    assert_eq!(r.titles("b").await, ["v2:y"]);
    let mut counts = r.counts_by_normalizer().await;
    counts.retain(|(normalizer, ..)| normalizer == "test-connector.events");
    assert_eq!(counts, [("test-connector.events".to_owned(), 2, 2, 0)]);
    assert_eq!(
        r.mapped_and_duplicate_of("test-connector.events").await,
        (2, 1)
    );
}

/// Stores a historic edge and queues a new live generation, returning the historic one.
async fn seed_live_link(
    stores: &Stores,
    tenant: TenantId,
    reader: &LinkConsumer,
    unit: Unit,
    kind: scry_schema::EdgeKind,
) -> u64 {
    let pg = &stores.postgres;
    let entries = [Enqueue {
        tenant_id: tenant,
        unit,
        seen_at: link::now(),
        ended: false,
    }];
    let enqueue = async || {
        pg.enqueue(reader.id(), reader.version(), CursorPass::Live, &entries)
            .await
            .expect("queues");
    };
    enqueue().await;
    let [entry] =
        <[_; 1]>::try_from(queue(pg, reader.id(), reader.version()).await).expect("one unit");
    let generation = entry.generation();
    let edge = Link::Edge {
        kind,
        child: EventId::from_bytes([2; 16]),
        parent: EventId::from_bytes([3; 16]),
    };
    let inserted = stores
        .clickhouse
        .insert_links(entry.settle(&[]), &[edge])
        .await
        .expect("links");
    pg.dequeue(inserted).await.expect("dequeues");
    enqueue().await;
    generation
}

/// Leaves the swapped step unfinished until a fresh runner retries it.
async fn fail_connector_completion(r: &Replaying, runner: &Runner) {
    let pg = &r.stores.postgres;
    execute_as_owner(
        pg,
        "ALTER TABLE replay_steps ADD CONSTRAINT refuse_done CHECK (state <> 'done') NOT VALID",
    )
    .await;
    let error = runner
        .pass(&r.stores)
        .await
        .expect_err("completion fails after the swap");
    assert!(
        matches!(error, replay::ReplayError::FinishStep(_)),
        "{error:?}"
    );
    execute_as_owner(pg, "ALTER TABLE replay_steps DROP CONSTRAINT refuse_done").await;
}

#[tokio::test]
#[ignore = "needs the services"]
async fn t3_replay_keeps_live_session_and_turn_links_until_their_inputs_settle() {
    use scry_connector_t3code::{STATE, T3Code};
    use scry_schema::EdgeKind;

    let r = Replaying::new("t3-replay").await;
    let tenant = TenantId::from_uuid(r.tenant);
    let session = SessionId::derive(
        Owner::Harness(&HarnessKind::Codex),
        &[&"child".parse().expect("native id")],
    );
    let turn = TurnId::from_bytes([1; 16]);
    let origin = RowOrigin {
        tenant_id: tenant,
        harness: HarnessKind::Codex,
        ts: later(),
    };
    let trace = "00000000000000000000000000000001".parse().expect("a trace");
    r.write_foreign([
        origin.session(session, None),
        codex_trace_row(&origin, 2, &trace, Some((session, turn))),
    ])
    .await;
    let thread = r#"{
        "sequence":1,
        "thread":{"id":"c","title":"Child","runtime_mode":"auto","interaction_mode":"default",
                  "created_at":"2026-01-02T03:04:05Z","updated_at":"2026-01-02T03:04:05Z",
                  "creation_source":"mcp","relationship_to_parent":"subagent"},
        "provider_threads":[{"id":"one","driver":"codex","native_id":"child"}],
        "parent":{"id":"p","provider_threads":[{"id":"two","driver":"codex","native_id":"parent"}]},
        "pull_requests":[]
    }"#;
    r.insert_on(&STATE.parse().expect("a stream"), &[(r.tenant, thread)])
        .await;
    r.normalize_connector(&T3Code).await;
    let harnesses: [Arc<dyn Harness>; 1] = [Arc::new(scry_harness_codex::Codex::default())];
    let connectors: [Box<dyn Connector>; 1] = [Box::new(T3Code)];
    let counters = crate::counter::Counters::default();
    let consumers = crate::link_consumers(&harnesses, &connectors, &r.live, &counters);
    let consumer = |id: &str| {
        consumers
            .iter()
            .find(|c| c.id().as_str() == id)
            .expect("registered")
    };
    let pg = &r.stores.postgres;
    let config = ServerConfig {
        idle: Duration::from_secs(600),
        ..replay_config()
    };

    // A previous batch has an edge. The incomplete rows now in the store alone would
    // replace it with an empty header if replay forced the pending generation to settle.
    let mut pending = Vec::new();
    for (reader, unit, kind) in [
        (
            consumer("codex.tools.waits"),
            Unit::Session(session),
            EdgeKind::EndOf,
        ),
        (
            consumer(scry_schema::CODEX_SPAN_LINKER),
            Unit::Turn { session, turn },
            EdgeKind::SpanOf,
        ),
    ] {
        let generation = seed_live_link(&r.stores, tenant, reader, unit, kind).await;
        let queued = queue(pg, reader.id(), reader.version()).await;
        assert_eq!(queued.len(), 1);
        assert!(!queued[0].ended());
        pending.push((reader, queued, unit, generation));
    }
    r.start_owner(T3Code.id()).await;
    let make_runner = || Runner::new(&harnesses, &connectors, &config);
    fail_connector_completion(&r, &make_runner()).await;
    r.replay(&make_runner()).await;
    for (reader, queued, unit, generation) in pending {
        assert_eq!(queue(pg, reader.id(), reader.version()).await, queued);
        reader.settle(&r.stores, &config).await.expect("settles");
        assert_eq!(queue(pg, reader.id(), reader.version()).await, queued);
        assert_eq!(r.generations(reader.id(), unit.id()).await, [generation]);
    }
    let delegate = consumer("t3code.delegate");
    for queued in [
        queue(pg, delegate.id(), delegate.version()).await,
        call_lines_queue(pg).await,
        session_facts_queue(pg).await,
        session_steps_queue(pg).await,
    ] {
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].unit(), Unit::Session(session));
        assert!(queued[0].ended());
    }
    delegate.settle(&r.stores, &config).await.expect("settles");
    let edges: Vec<String> = client_on(&r.database)
        .query(
            "SELECT kind FROM core_link WHERE tenant_id = {tenant:UUID} \
             AND kind != 'batch' ORDER BY kind",
        )
        .param("tenant", r.tenant.to_string())
        .fetch_all()
        .await
        .expect("reads edges");
    assert_eq!(edges, ["delegate", "end_of", "span_of"]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_connector_replay_refreshes_stored_session_facts() {
    let r = Replaying::new("connector-refresh").await;
    let tenant = TenantId::from_uuid(r.tenant);
    let session = EventsHarness::session("a");
    let origin = RowOrigin {
        tenant_id: tenant,
        harness: EventsHarness::kind(),
        ts: later(),
    };
    r.write_foreign([origin.session(session, None)]).await;
    let other = RowOrigin {
        tenant_id: TenantId::from_uuid(Uuid::from_u128(random())),
        harness: EventsHarness::kind(),
        ts: later(),
    };
    r.write_foreign([other.session(session, None)]).await;
    r.insert_on(&EventsConnector::stream(), &[(r.tenant, "a:1:first")])
        .await;
    r.insert_on(
        &EventsConnector::stream(),
        &[(*other.tenant_id.as_uuid(), "a:1:other")],
    )
    .await;
    r.normalize_connector(&EventsConnector::new(1)).await;
    store_session_facts_on(&r.stores, tenant, &[&session.to_string()]).await;
    store_session_facts_on(&r.stores, other.tenant_id, &[&session.to_string()]).await;
    let title = || async {
        r.read_stored_titles(tenant)
            .await
            .remove(&session)
            .expect("visible stored title")
    };
    assert_eq!(title().await, "v1:first");

    r.start_owner(&EventsConnector::ext_id()).await;
    r.replay(&Runner::new(
        &[],
        &[Box::new(EventsConnector::new(2))],
        &replay_config(),
    ))
    .await;
    assert_eq!(r.titles("a").await, ["v2:first"]);
    settle_facts_after_inputs(&r.stores, &[], &[Box::new(EventsConnector::new(2))]).await;
    assert_eq!(
        title().await,
        "v2:first",
        "a connector replay refreshes visible derived state"
    );
    let other_title = r
        .read_stored_titles(other.tenant_id)
        .await
        .remove(&session)
        .expect("other tenant title");
    assert_eq!(
        other_title, "v2:other",
        "identical session ids stay scoped to their tenant"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_connector_refresh_survives_a_failed_completion_after_removing_a_sessions_last_row() {
    let r = Replaying::new("connector-refresh-retry").await;
    let tenant = TenantId::from_uuid(r.tenant);
    let session = EventsHarness::session("a");
    let origin = RowOrigin {
        tenant_id: tenant,
        harness: EventsHarness::kind(),
        ts: later(),
    };
    let purged = EventsHarness::session("b");
    r.write_foreign([origin.session(session, None), origin.session(purged, None)])
        .await;
    r.insert_on(
        &EventsConnector::stream(),
        &[(r.tenant, "a:1:gone"), (r.tenant, "b:1:gone")],
    )
    .await;
    r.normalize_connector(&EventsConnector::new(1)).await;
    store_session_facts_on(
        &r.stores,
        tenant,
        &[&session.to_string(), &purged.to_string()],
    )
    .await;
    let title = || async {
        r.read_stored_titles(tenant)
            .await
            .remove(&session)
            .expect("visible stored title")
    };
    assert_eq!(title().await, "v1:gone");
    r.start_owner(&EventsConnector::ext_id()).await;
    let harness = events_harness(2);
    let make_runner = || {
        Runner::new(
            std::slice::from_ref(&harness),
            &[Box::new(EventsConnector::new(2))],
            &replay_config(),
        )
    };
    fail_connector_completion(&r, &make_runner()).await;
    assert_eq!(r.titles("a").await, Vec::<String>::new());
    let facts = Arc::new(LinkConsumer::session_facts());
    facts
        .settle(&r.stores, &settle_at_once())
        .await
        .expect("holds the unfinished session");
    assert_eq!(
        title().await,
        "v1:gone",
        "refresh cannot read a partially swapped step"
    );
    // Discard the first try's enqueues. The retry sees no title rows on either side
    // of its swap, but both owners still need an empty successor for the old input.
    let readers: [LinkerId; 2] = ["test-replay.events", "test-connector.sessions"]
        .map(|id| id.parse().expect("a linker id"));
    for reader in &readers {
        r.stores
            .postgres
            .dequeue_units(tenant, reader, &[session.into()])
            .await
            .expect("removes the first enqueue");
    }
    r.stores
        .postgres
        .start_session_purge(tenant, &EventsHarness::kind(), purged, "local")
        .await
        .expect("purges the second session between tries");
    // A new runner has none of the first try's in-memory sessions or staging state.
    r.replay(&make_runner()).await;
    for reader in &readers {
        let queued = queue(&r.stores.postgres, reader, 1).await;
        assert_eq!(queued.len(), 1, "{reader}");
        assert_eq!(queued[0].unit(), Unit::Session(session));
        assert!(queued[0].ended());
    }
    settle_facts_after_inputs(
        &r.stores,
        std::slice::from_ref(&harness),
        &[Box::new(EventsConnector::new(2))],
    )
    .await;
    assert_eq!(
        title().await,
        "",
        "retry refreshes the session whose row the first try removed"
    );
    assert!(!r.read_stored_titles(tenant).await.contains_key(&purged));
    for linker in EventsConnector::new(2).linkers() {
        let consumer = Arc::new(LinkConsumer::Linker {
            linker: Arc::from(linker),
            owner: EventsConnector::ext_id(),
        });
        consumer
            .settle(&r.stores, &settle_at_once())
            .await
            .expect("settles refresh work");
        assert!(
            r.generations(consumer.id(), purged.into()).await.is_empty(),
            "a purge regains no empty header"
        );
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_connector_refreshes_old_and_new_sessions_and_empty_link_headers() {
    let r = Replaying::new("connector-move").await;
    let tenant = TenantId::from_uuid(r.tenant);
    let origin = RowOrigin {
        tenant_id: tenant,
        harness: EventsHarness::kind(),
        ts: later(),
    };
    let (a, b) = (EventsHarness::session("a"), EventsHarness::session("b"));
    r.write_foreign([origin.session(a, None), origin.session(b, None)])
        .await;
    r.insert_on(&EventsConnector::stream(), &[(r.tenant, "a:t.1:first")])
        .await;
    let old = EventsConnector::new(1).in_session(b);
    r.normalize_connector(&old).await;
    let linkers: Vec<EventsLinking> = {
        let mut linking = Vec::new();
        // Each consumer owns its connector id.
        for linker in old.linkers() {
            let consumer = Arc::new(LinkConsumer::Linker {
                linker: Arc::from(linker),
                owner: old.id().clone(),
            });
            let cursors = LinkCursor::for_consumer(&consumer).collect();
            linking.push(EventsLinking { consumer, cursors });
        }
        linking
    };
    let consumers: Vec<_> = linkers
        .iter()
        .map(|linking| Arc::clone(&linking.consumer))
        .collect();
    let mut running: Vec<_> = linkers
        .iter()
        .flat_map(|linking| linking.cursors.iter().map(|cursor| cursor.key().clone()))
        .collect();
    running.push(CursorKey::Scan {
        owner: old.id().clone(),
        table: RawTable::Logs,
    });
    link::prepare(&r.stores, &consumers, &running)
        .await
        .expect("opens connector linkers");
    for linker in &linkers {
        linker.link(&r.stores).await;
    }
    store_session_facts_on(&r.stores, tenant, &[&a.to_string(), &b.to_string()]).await;
    let before = r.read_stored_titles(tenant).await;
    assert_eq!(before.get(&b).map(String::as_str), Some("v1:first"));
    let session_linker: LinkerId = "test-connector.sessions".parse().expect("a valid id");
    let old_headers = newest_headers(&client_on(&r.database), &session_linker, tenant).await;
    assert_eq!(old_headers.len(), 1);
    assert_eq!(old_headers[0].0, b.to_string());
    let turn_linker: LinkerId = "test-connector.turns".parse().expect("a valid id");
    let turn = EventsHarness::turn("a", "t");
    let old_turn_headers = r.generations(&turn_linker, turn.into()).await;
    assert_eq!(old_turn_headers.len(), 1);
    r.start_owner(&EventsConnector::ext_id()).await;
    r.replay(&Runner::new(
        &[],
        &[Box::new(EventsConnector::new(2))],
        &replay_config(),
    ))
    .await;
    for linker in &linkers {
        linker
            .consumer
            .settle(&r.stores, &settle_at_once())
            .await
            .expect("relinks mapped sessions");
    }
    settle_facts_after_inputs(&r.stores, &[], &[Box::new(EventsConnector::new(2))]).await;
    let after = r.read_stored_titles(tenant).await;
    assert_eq!(after.get(&a).map(String::as_str), Some("v2:first"));
    assert_eq!(after.get(&b).map(String::as_str), Some(""));
    let headers = newest_headers(&client_on(&r.database), &session_linker, tenant).await;
    assert_eq!(
        headers.len(),
        2,
        "the old session gets an empty successor header"
    );
    assert!(
        headers
            .iter()
            .find(|(session, _)| *session == b.to_string())
            .expect("old session header")
            .1
            > old_headers[0].1
    );
    let turn_headers = r.generations(&turn_linker, turn.into()).await;
    assert_eq!(turn_headers.len(), 1, "the old turn batch was replaced");
    assert!(turn_headers[0] > old_turn_headers[0]);
    assert_eq!(r.titles("b").await, Vec::<String>::new());
}

// A connector's bump keeps a saved plan of its old version, whose first try landed rows that its
// rerun leaves in place, so the bump's run lists the plan's blocks too and replaces those rows once
// the rerun ends.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_connector_version_bump_replaces_the_rows_a_saved_plan_of_its_old_version_landed() {
    let r = Replaying::new("connector-bump-saved-plan").await;
    let connector = |version| -> Box<dyn Connector> { Box::new(EventsConnector::new(version)) };
    r.insert_on(&EventsConnector::stream(), &[(r.tenant, "a:1:first")])
        .await;
    r.start_owners(&[], &[connector(1)]).await;
    r.normalize_connector(&*connector(1)).await;
    r.replay(&Runner::new(&[], &[connector(1)], &replay_config()))
        .await;

    // The old version's pass over a later record lands its row and fails, keeping its plan.
    r.insert_on(&EventsConnector::stream(), &[(r.tenant, "a:2:second")])
        .await;
    r.fail_connector_after_one_chunk(&*connector(1)).await;
    assert_eq!(r.titles("a").await, ["v1:first", "v1:second"]);

    // The bump's run lists while the plan is saved, and its steps wait for the plan's rerun.
    let runs = r.start_owners(&[], &[connector(2)]).await;
    assert_eq!(runs.len(), 1, "a bump replays the connector's history");
    let runner = Runner::new(&[], &[connector(2)], &replay_config());
    r.replay(&runner).await;
    r.normalize_connector(&*connector(2)).await;
    r.replay(&runner).await;
    assert_eq!(r.titles("a").await, ["v2:first", "v2:second"]);
    assert_eq!(
        r.counts_by_normalizer().await,
        [("test-connector.events".to_owned(), 2, 2, 0)]
    );
    assert_eq!(
        r.mapped_and_duplicate_of("test-connector.events").await,
        (2, 0)
    );
}

// A connector's run lists its steps from its raw tables, not a session index, and its stall says
// so.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_connector_run_whose_listing_fails_records_the_failed_read_as_its_stall() {
    let r = Replaying::new("connector-list-fails").await;
    r.insert_on(&EventsConnector::stream(), &[(r.tenant, "a:1:first")])
        .await;
    r.normalize_connector(&EventsConnector::new(1)).await;
    client_on(&r.database)
        .query("RENAME TABLE raw_otel_logs TO raw_otel_logs_away")
        .execute()
        .await
        .expect("moves the raw table away");

    r.start_owner(&EventsConnector::ext_id()).await;
    let runner = Runner::new(&[], &[Box::new(EventsConnector::new(1))], &replay_config());
    r.replay(&runner).await;
    let lag = lag_of(&r.stores, r.tenant).await;
    let reason = lag["replays"][0]["stall"]["reason"]
        .as_str()
        .expect("the failed listing's reason");
    assert!(
        reason.starts_with("cannot read the run's steps: "),
        "{reason}"
    );
}

// A first start finds raw records and no scan: it creates the scan at the raw table's head, so
// the scan maps the records after it and the start's run the records before, each once.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_first_start_maps_history_through_its_run_and_new_records_through_its_scan_once() {
    let r = Replaying::new("first-start").await;
    let v1 = events_harness(1);
    r.insert(&["a:1:x"]).await;
    r.start(&v1).await;
    r.insert(&["a:2:y"]).await;
    r.normalize(&v1).await;
    assert_eq!(
        r.titles("a").await,
        ["v1:y"],
        "the scan maps from the head on"
    );

    r.replay(&runner(&v1)).await;
    assert_eq!(r.titles("a").await, ["v1:x", "v1:y"]);
    assert_eq!(r.events().await.len(), 2, "each event once");
    assert_eq!(r.range_counts().await, [(2, 0)]);
    assert!(
        begin_one(&r.stores.postgres).await.is_none(),
        "the run is done"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_first_start_maps_history_once_the_runner_has_indexed_it_from_raw() {
    let r = Replaying::new("index-rebuild").await;
    r.insert(&["a:1:first", "b:1:second"]).await;

    // The first start creates the scan at the table's head, so it indexes none of the records;
    // the run lists them once the runner has rebuilt the index, and records it whole.
    let v1 = events_harness(1);
    r.start(&v1).await;
    r.replay(&runner(&v1)).await;
    assert_eq!(r.titles("a").await, ["v1:first"]);
    assert_eq!(r.titles("b").await, ["v1:second"]);
    let whole = r
        .stores
        .postgres
        .read_whole_indexes(&EventsHarness::kind(), SESSION_INDEX_VERSION)
        .await
        .expect("reads the whole indexes");
    assert_eq!(whole, BTreeSet::from([EventsHarness::indexed_stream()]));
}

// A start without a harness retires its scan, which then skips the records that arrive, so it
// must retire the harness's recorded index versions too: the runner rebuilds its index once the
// harness is back.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_harness_started_again_after_a_start_without_it_maps_and_purges_what_it_skipped() {
    let r = Replaying::new("index-retire").await;
    let v1 = events_harness(1);
    r.insert(&["a:1:first"]).await;
    r.start(&v1).await;
    r.replay(&runner(&v1)).await;
    assert_eq!(r.titles("a").await, ["v1:first"]);

    // A start without the harness, then a record of its stream that nothing scans.
    let postgres = &r.stores.postgres;
    postgres
        .retire_stale(&[], &[])
        .await
        .expect("retires the cursors");
    retire_stale_index_versions(postgres, &[])
        .await
        .expect("retires the index versions");
    r.insert(&["b:1:second"]).await;

    // Back, the harness's scan starts at the head, past the record; the run maps it, and a purge
    // of its session finds and deletes it.
    r.start(&v1).await;
    r.replay(&runner(&v1)).await;
    assert_eq!(r.titles("b").await, ["v1:second"]);
    postgres
        .start_session_purge(
            TenantId::from_uuid(r.tenant),
            &EventsHarness::kind(),
            EventsHarness::session("b"),
            "local",
        )
        .await
        .expect("starts the purge");
    r.replay(&runner(&v1)).await;
    let raw: u64 = client_on(&r.database)
        .query("SELECT count() FROM raw_otel_logs WHERE startsWith(Body, 'b:')")
        .fetch_one()
        .await
        .expect("counts the raw records");
    assert_eq!(raw, 0);
}

// A stream recorded whole isn't read again, so a record no scan indexed stays out of the index.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_stream_recorded_whole_is_not_rebuilt() {
    let r = Replaying::new("index-whole").await;
    r.insert(&["a:1:first"]).await;
    let v1 = events_harness(1);
    r.start(&v1).await;
    r.stores
        .postgres
        .record_index_version(&EventsHarness::indexed_stream(), SESSION_INDEX_VERSION)
        .await
        .expect("records the stream whole");
    r.replay(&runner(&v1)).await;
    let indexed: u64 = client_on(&r.database)
        .query("SELECT count() FROM core_session_block")
        .fetch_one()
        .await
        .expect("counts the index rows");
    assert_eq!(indexed, 0);
}

// The rebuild's progress lives in the process, so a failed pass costs the next one only the
// blocks it hadn't indexed.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_rebuild_that_fails_partway_goes_on_after_the_last_block_it_indexed() {
    let r = Replaying::new("index-rebuild-retry").await;
    r.insert(&["a:1:first"]).await;
    let first = block_max(&r.stores.clickhouse, LOGS).await;
    r.insert(&["b:1:second"]).await;
    let second = block_max(&r.stores.clickhouse, LOGS).await;

    // The index refuses the second block's row, so the rebuild, a block a read, fails after
    // indexing the first, and says which stream it was rebuilding.
    let client = client_on(&r.database);
    client
        .query(&format!(
            "ALTER TABLE core_session_block ADD CONSTRAINT refuse CHECK block != {second}"
        ))
        .execute()
        .await
        .expect("adds the constraint");
    let v1 = events_harness(1);
    r.start(&v1).await;
    let runner = Runner::new(
        &[Arc::clone(&v1)],
        &[],
        &ServerConfig {
            pass_blocks_max: NonZeroU64::MIN,
            ..replay_config()
        },
    );
    let error = runner.pass(&r.stores).await.expect_err("the rebuild fails");
    assert!(
        matches!(
            &error,
            replay::ReplayError::RebuildIndex { stream, source }
                if *stream == EventsHarness::indexed_stream()
                    && matches!(**source, replay::ReplayError::InsertSessionBlocks(_))
        ),
        "{error:?}"
    );

    // The next pass reads on from the second block: the first is indexed once.
    client
        .query("ALTER TABLE core_session_block DROP CONSTRAINT refuse")
        .execute()
        .await
        .expect("drops the constraint");
    r.replay(&runner).await;
    assert_eq!(r.titles("a").await, ["v1:first"]);
    assert_eq!(r.titles("b").await, ["v1:second"]);
    let mut ranges: Vec<String> = query_log(
        &client,
        OwnQueries::InDatabase(&r.database),
        "arrayElement(splitByChar(':', Settings['insert_deduplication_token']), -2)",
        "type = 'QueryFinish' AND startsWith(Settings['insert_deduplication_token'], 'rebuild:')",
    )
    .await
    .fetch_all()
    .await
    .expect("reads the query log");
    ranges.sort_unstable();
    assert_eq!(
        ranges,
        [format!("{first}-{first}"), format!("{second}-{second}")]
    );
}

// A step's queries don't grow with the blocks its session spans, which on a real install are
// thousands of small ones.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_spread_over_many_blocks_replays_in_one_read_of_its_blocks() {
    let r = Replaying::new("spread").await;
    let v1 = events_harness(1);
    let blocks = 40;
    for n in 0..blocks {
        r.insert(&[&format!("a:{n}:first"), &format!("b:{n}:second")])
            .await;
    }
    r.normalize(&v1).await;

    // A session to a step, so each step's reads show.
    let v2 = events_harness(2);
    r.start(&v2).await;
    let one_at_a_time = ServerConfig {
        replay_batch_sessions: NonZeroU32::MIN,
        ..replay_config()
    };
    r.replay(&Runner::new(&[Arc::clone(&v2)], &[], &one_at_a_time))
        .await;
    assert_eq!(r.titles("a").await, vec!["v2:first"; blocks]);
    assert_eq!(r.titles("b").await, vec!["v2:second"; blocks]);

    // One read of listed blocks per session, however many blocks it spans.
    let reads: u64 = query_log(
        &client_on(&r.database),
        OwnQueries::InDatabase(&r.database),
        "count()",
        "type = 'QueryFinish' AND query LIKE 'SELECT _block_number AS block%' \
         AND query LIKE '%_block_number IN%'",
    )
    .await
    .fetch_one()
    .await
    .expect("reads the query log");
    assert_eq!(reads, 2);
}

// A step's cost is mostly per query, not per row, so a run replays its sessions in batches: one
// read of their listed blocks, and one delete per table they touch.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_version_bump_replays_its_sessions_in_one_batch_with_one_delete_per_table() {
    let r = Replaying::new("batch").await;
    let v1 = events_harness(1);
    r.insert(&["a:1:first", "b:1:second"]).await;
    r.insert(&["c:1:third", "a:2:fourth"]).await;
    r.normalize(&v1).await;

    let v2 = events_harness(2);
    r.start(&v2).await;
    r.replay(&runner(&v2)).await;
    assert_eq!(r.titles("a").await, ["v2:first", "v2:fourth"]);
    assert_eq!(r.titles("b").await, ["v2:second"]);
    assert_eq!(r.titles("c").await, ["v2:third"]);

    let client = client_on(&r.database);
    let reads: u64 = query_log(
        &client,
        OwnQueries::InDatabase(&r.database),
        "count()",
        "type = 'QueryFinish' AND query LIKE 'SELECT _block_number AS block%' \
         AND query LIKE '%_block_number IN%'",
    )
    .await
    .fetch_one()
    .await
    .expect("reads the query log");
    assert_eq!(reads, 1);
    let (deletes, tables): (u64, u64) = query_log(
        &client,
        OwnQueries::InDatabase(&r.database),
        "count(), uniqExact(extract(query, '^DELETE FROM (\\\\w+)'))",
        "type = 'QueryFinish' AND query_kind = 'Delete'",
    )
    .await
    .fetch_one()
    .await
    .expect("reads the query log");
    assert!(tables > 0);
    assert_eq!(deletes, tables, "one delete per table");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_listed_read_over_its_budget_is_halved_and_every_record_still_arrives_in_block_order() {
    let r = Replaying::new("halved").await;
    // Six blocks of one record of about 10 kB each: a read of two fits 25 kB, of four doesn't.
    for n in 0..6 {
        r.insert(&[&format!("{n}:{}", "x".repeat(10_000))]).await;
    }
    let blocks: Vec<u64> = client_on(&r.database)
        .query("SELECT DISTINCT _block_number FROM raw_otel_logs ORDER BY 1")
        .fetch_all()
        .await
        .expect("reads the blocks");
    assert_eq!(blocks.len(), 6);

    let runner = runner(&events_harness(1));
    let streams = [EventsHarness::stream()];
    let tenant = TenantId::from_uuid(r.tenant);
    let keep = |record: &RawRecord| record.tenant_id == tenant;
    let mut fitting = ListedReads::new(RawTable::Logs, &streams, &blocks, 4, usize::MAX);
    for record_count in [4, 2] {
        let read = fitting.next(&runner, &r.stores, &keep).await;
        let read = read.expect("reads").expect("blocks are left");
        assert_eq!(read.records.len(), record_count);
    }
    // Two blocks after them hold no record, so no read takes them once the times are known.
    let last = blocks[5];
    let listed = [blocks.as_slice(), &[last + 1, last + 2]].concat();
    let mut reads = ListedReads::new(RawTable::Logs, &streams, &listed, 4, 25_000);
    let (mut read_count, mut read_blocks) = (0, Vec::new());
    while let Some(read) = reads.next(&runner, &r.stores, &keep).await.expect("reads") {
        read_count += 1;
        read_blocks.extend(read.records.iter().map(|record| record.block));
    }
    // The first four blocks' read is halved, and the later reads take two blocks each.
    assert_eq!(read_blocks, blocks);
    assert_eq!(read_count, 3);
    // Reads that fit read no times; the halving reads them once, and they bound each later read.
    let (time_reads, bounded_reads): (u64, u64) = query_log(
        &client_on(&r.database),
        OwnQueries::InDatabase(&r.database),
        "countIf(query LIKE '%GROUP BY _block_number'), \
         countIf(query LIKE '%Timestamp % fromUnixTimestamp64Nano(%')",
        "type = 'QueryFinish' AND query LIKE '%FROM raw_otel_logs%'",
    )
    .await
    .fetch_one()
    .await
    .expect("reads the query log");
    assert_eq!((time_reads, bounded_reads), (1, 3));
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_range_read_over_its_budget_is_halved_and_every_record_still_arrives_in_block_order() {
    let r = Replaying::new("range-halved").await;
    // Six blocks of one record of about 10 kB each: a read of two fits 25 kB, of four doesn't.
    for n in 0..6 {
        r.insert(&[&format!("{n}:{}", "x".repeat(10_000))]).await;
    }
    let blocks: Vec<u64> = client_on(&r.database)
        .query("SELECT DISTINCT _block_number FROM raw_otel_logs ORDER BY 1")
        .fetch_all()
        .await
        .expect("reads the blocks");
    let (Some(&first), Some(&last)) = (blocks.first(), blocks.last()) else {
        panic!("six blocks");
    };
    assert_eq!(last - first, 5, "one block per insert");

    let streams = [EventsHarness::stream()];
    let mut reads = RangeReads::new(
        RawTable::Logs,
        &streams,
        first - 1,
        last,
        NonZeroU64::new(4).expect("non-zero"),
        25_000,
    );
    let runner = runner(&events_harness(1));
    let tenant = TenantId::from_uuid(r.tenant);
    let keep = |record: &RawRecord| record.tenant_id == tenant;
    let (mut read_count, mut read_blocks) = (0, Vec::new());
    while let Some(read) = reads
        .next(&runner, &r.stores, &keep, Permit::EachRead)
        .await
        .expect("reads")
    {
        read_count += 1;
        read_blocks.extend(read.records.iter().map(|record| record.block));
    }
    assert_eq!(read_blocks, blocks);
    assert_eq!(read_count, 3);

    // The first four blocks' read is over the budget, and the halved size holds for the later
    // reads, so ClickHouse ran four reads: a size back at four blocks after each read runs five.
    let reads: u64 = query_log(
        &client_on(&r.database),
        OwnQueries::InDatabase(&r.database),
        "count()",
        "type != 'QueryStart' AND query LIKE 'SELECT _block_number AS block%'",
    )
    .await
    .fetch_one()
    .await
    .expect("reads the query log");
    assert_eq!(reads, 4);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_replay_rewrites_that_session_alone() {
    let r = Replaying::new("one-session").await;
    let other = Uuid::from_u128(random());
    let v1 = events_harness(1);
    // Another tenant's records of a session with the same native id share the block.
    r.insert_of(&[
        (r.tenant, "a:1:x"),
        (r.tenant, "b:1:y"),
        (other, "a:1:z"),
        (other, "a:2:w"),
        (other, "c:1:v"),
    ])
    .await;
    r.normalize(&v1).await;
    // A connector's row of the session, and another tenant's row gone since.
    let connector = RowOrigin {
        tenant_id: TenantId::from_uuid(r.tenant),
        harness: "test-connector".parse().expect("a valid kind"),
        ts: later(),
    };
    r.write_foreign([CoreRow::SessionEvent(Box::new(
        scry_schema::SessionEventRow {
            header: connector.header(EventId::from_bytes(random().to_be_bytes())),
            session_id: EventsHarness::session("a"),
            turn_id: None,
            kind: "title".parse().expect("a valid kind"),
            title: Some("connector".into()),
        },
    ))])
    .await;
    client_on(&r.database)
        .query("DELETE FROM core_session_event WHERE tenant_id = {tenant:UUID} AND title = 'v1:w'")
        .with_setting("lightweight_delete_mode", "lightweight_update_force")
        .param("tenant", other.to_string())
        .execute()
        .await
        .expect("deletes");

    // The admin route finds only the caller's tenant's sessions, and starts one session's run.
    let app = app_on(Arc::clone(&r.stores), TenantId::from_uuid(r.tenant));
    let ask = |session: &str| {
        let body = serde_json::to_vec(&crate::ReplayRequest::Session {
            session_id: EventsHarness::session(session).into(),
        })
        .expect("serializes");
        Request::post("/api/v0/admin/replay")
            .header(axum::http::header::HOST, "127.0.0.1:4321")
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .expect("a valid request")
    };
    for unknown in ["c", "zzz"] {
        let answer = replay::router(Arc::clone(&app))
            .oneshot(ask(unknown))
            .await
            .expect("answers");
        assert_eq!(answer.status(), StatusCode::NOT_FOUND, "{unknown}");
    }
    let answer = replay::router(app)
        .oneshot(ask("a"))
        .await
        .expect("answers");
    assert_eq!(answer.status(), StatusCode::ACCEPTED);
    let body = axum::body::to_bytes(answer.into_body(), usize::MAX)
        .await
        .expect("reads the body");
    let started: crate::Replay = serde_json::from_slice(&body).expect("a replay");
    assert_eq!(started.steps_total, Some(1));

    // A changed normalizer replays the session, whose run is older than the version bump's.
    let v2 = events_harness(2);
    r.start(&v2).await;
    assert_eq!(
        runner(&v2).pass(&r.stores).await.expect("replays"),
        Progress::Advanced
    );
    assert_eq!(r.titles("a").await, ["connector", "v2:x"]);
    assert_eq!(r.titles("b").await, ["v1:y"], "the other session stays");
    assert_eq!(
        r.titles_of(other, "a").await,
        ["v1:z"],
        "another tenant's session stays as it was"
    );
}

// A normalize pass tells the live feed, for each session it wrote messages of, the place from
// which the session's transcript reads every one it wrote, and the held messages after it.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_pass_tells_the_live_feed_from_where_a_sessions_transcript_reads_what_it_wrote() {
    let r = Replaying::new("transcript-change").await;
    let v1 = events_harness(1);
    let session = EventsHarness::session("a");
    r.insert(&["a:m5:x", "a:m7:y"]).await;
    r.normalize(&v1).await;
    let mut events = r.live.subscribe();
    // One message between the held ones, and one after them.
    r.insert(&["a:m6:z", "a:m9:w"]).await;
    r.normalize(&v1).await;
    let starts: Vec<String> = session_changes(&mut events)
        .into_iter()
        .filter(|change| change.session_id == session)
        .filter_map(|change| match change.part {
            SessionPart::Transcript { from } => Some(from),
            SessionPart::Facts { .. } | SessionPart::Steps | SessionPart::Costs => None,
        })
        .collect();
    let [from] = starts.as_slice() else {
        panic!("one transcript change: {starts:?}");
    };

    let origin = RowOrigin {
        tenant_id: TenantId::from_uuid(r.tenant),
        harness: EventsHarness::kind(),
        ts: later(),
    };
    r.write_foreign([origin.session(session, None)]).await;
    // Content is read through the tenant's own reader.
    let app = app_reading((*r.database).clone(), TenantId::from_uuid(r.tenant)).await;
    let uri = format!("/api/v0/sessions/{session}/messages?page_token={from}");
    let (status, _, page) = send(&app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let owner = Owner::Harness(&EventsHarness::kind());
    let native = |id: &str| -> NativeId { id.parse().expect("a valid id") };
    let id = |event: &str| {
        EventId::derive_in(CoreTable::Message, owner, &[&native("a"), &native(event)]).to_string()
    };
    assert_eq!(
        page["items"]
            .as_array()
            .expect("a page of messages")
            .iter()
            .map(|message| message["id"].as_str().expect("an id"))
            .collect::<Vec<_>>(),
        [id("m6"), id("m7"), id("m9")]
    );
}

// A replay of a session tells the live feed its facts changed as it starts; the settle after it
// tells the feed it ended.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_replay_tells_the_live_feed_that_its_session_replays() {
    let r = Replaying::new("replay-change").await;
    let v1 = events_harness(1);
    r.insert(&["a:1:x", "b:1:y"]).await;
    r.normalize(&v1).await;
    r.start_session(&v1, "a").await;
    let (live, mut events) = broadcast::channel(16);
    r.replay(&runner(&v1).with_live(&live)).await;
    let changes: Vec<(TenantId, SessionId, SessionPart)> = session_changes(&mut events)
        .into_iter()
        .map(|change| (change.tenant_id, change.session_id, change.part))
        .collect();
    assert_eq!(
        changes,
        [(
            TenantId::from_uuid(r.tenant),
            EventsHarness::session("a"),
            SessionPart::Facts { tree_id: None }
        )]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn an_idle_replay_pass_needs_no_memory_for_a_batch() {
    let r = Replaying::new("idle-headroom").await;
    let runner = Runner::new(
        &[],
        &[],
        &ServerConfig {
            replay_memory_headroom_mib: u64::MAX,
            ..ServerConfig::default()
        },
    );
    let progress = tokio::time::timeout(Duration::from_secs(10), runner.pass(&r.stores))
        .await
        .expect("an empty queue never waits for memory")
        .expect("the idle pass succeeds");
    assert_eq!(progress, Progress::Idle);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_replay_begins_no_step_while_clickhouse_lacks_its_memory_headroom() {
    let r = Replaying::new("headroom").await;
    let v1 = events_harness(1);
    r.insert(&["a:1:first"]).await;
    r.normalize(&v1).await;
    let v2 = events_harness(2);
    r.start(&v2).await;

    // No server has this much memory free, so the runner waits before it begins the step.
    let starved = Runner::new(
        &[Arc::clone(&v2)],
        &[],
        &ServerConfig {
            replay_memory_headroom_mib: u64::MAX,
            poll: Duration::from_millis(10),
            ..ServerConfig::default()
        },
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(500), starved.pass(&r.stores))
            .await
            .is_err(),
        "the runner waits for memory"
    );
    assert_eq!(r.titles("a").await, ["v1:first"]);

    r.replay(&runner(&v2)).await;
    assert_eq!(r.titles("a").await, ["v2:first"]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_replay_begins_no_batch_while_clickhouse_lacks_its_disk_headroom() {
    let r = Replaying::new("disk-headroom").await;
    let v1 = events_harness(1);
    r.insert(&["a:1:first", "b:1:second"]).await;
    r.normalize(&v1).await;
    let v2 = events_harness(2);
    // A version bump's run and a session's, so one pass advances one run and not the other.
    r.start(&v2).await;
    r.start_session(&v2, "b").await;
    let runner = |disk_headroom_mib| {
        Runner::new(
            &[Arc::clone(&v2)],
            &[],
            &ServerConfig {
                replay_disk_headroom_mib: disk_headroom_mib,
                ..replay_config()
            },
        )
    };

    let app = app_on(Arc::clone(&r.stores), TenantId::from_uuid(r.tenant));
    let stalls = async || {
        let (status, _, answer) = send(&app, "GET", "/api/v0/pipeline/replays", None).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let runs = answer["items"].as_array().expect("a list").clone();
        assert_eq!(runs.len(), 2, "{answer}");
        runs.into_iter()
            .map(|run| run["stall"].clone())
            .collect::<Vec<_>>()
    };

    let is_import_waiting = async || {
        let (status, _, body) = send(&app, "GET", "/api/v0/pipeline/history-import", None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["is_waiting_for_disk"].clone()
    };

    // No disk has this much free, so each pass begins no batch, and both runs show why.
    let short = runner(u64::MAX);
    for _ in 0..2 {
        assert_eq!(short.pass(&r.stores).await.expect("passes"), Progress::Idle);
    }
    assert_eq!(r.titles("a").await, ["v1:first"]);
    assert_eq!(is_import_waiting().await, true);
    for paused in stalls().await {
        assert_eq!(paused["kind"], "low_disk", "{paused}");
        let reason = paused["reason"].as_str().expect("a reason");
        assert!(
            reason.ends_with(&format!(
                "under the {} MiB a replay keeps free",
                u64::MAX >> 20
            )),
            "{reason}"
        );
    }

    // Unlike 0, 1 MiB passes only on the free space the disk read returns. Its first pass
    // advances one run, and clears the other's stall too.
    let roomy = runner(1);
    assert_eq!(
        roomy.pass(&r.stores).await.expect("passes"),
        Progress::Advanced
    );
    assert_eq!(
        stalls().await,
        [serde_json::Value::Null, serde_json::Value::Null]
    );
    assert_eq!(is_import_waiting().await, false);
    r.replay(&roomy).await;
    assert_eq!(r.titles("a").await, ["v2:first"]);
    assert_eq!(r.titles("b").await, ["v2:second"]);
}

/// Whether a task spawned on the runtime runs within 10 s, waited for on std's clock, since a held
/// worker also stops the runtime's timers. Called beside the runtime's workers, on the thread
/// that started it.
fn can_run_a_task() -> bool {
    let (ran, has_run) = std::sync::mpsc::channel();
    tokio::spawn(async move { ran.send(()) });
    has_run.recv_timeout(Duration::from_secs(10)).is_ok()
}

// One worker, which a replay indexing or mapping on it would hold, so no other task could run.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
#[ignore = "needs the services"]
async fn a_replay_indexes_and_maps_its_records_off_the_only_runtime_worker() {
    let r = Arc::new(Replaying::new("replay-one-worker").await);
    let v1 = events_harness(1);
    r.insert(&["a:1:first"]).await;
    r.normalize(&v1).await;
    let v2 = Extended::new(2, Vec::new, Vec::new);
    let (ids_park, map_park) = (Arc::clone(&v2.ids_park), Arc::clone(&v2.map_park));
    let v2: Arc<dyn Harness> = Arc::new(v2);
    r.start(&v2).await;

    // The pass runs on the worker: its first `ids` call is the session index's rebuild, which
    // no index version recorded yet starts, and its first map is the batch's.
    let (ids_parked, ids_release) = ids_park.arm();
    let (map_parked, map_release) = map_park.arm();
    let (replaying, harness) = (Arc::clone(&r), Arc::clone(&v2));
    let pass = tokio::spawn(async move { runner(&harness).pass(&replaying.stores).await });
    ids_parked.await.expect("the replay indexes");
    let is_free_while_indexing = can_run_a_task();
    ids_release.send(()).expect("the index waits");
    map_parked.await.expect("the replay maps");
    let is_free_while_mapping = can_run_a_task();
    map_release.send(()).expect("the map waits");
    assert!(
        is_free_while_indexing,
        "a task ran on the worker while the replay indexed"
    );
    assert!(
        is_free_while_mapping,
        "a task ran on the worker while the replay mapped"
    );

    assert_eq!(
        pass.await.expect("the pass runs").expect("replays"),
        Progress::Advanced
    );
    assert_eq!(r.titles("a").await, ["v2:first"]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_run_whose_steps_cant_be_listed_holds_back_no_other_runs_replay() {
    let r = Replaying::new("unlisted").await;
    let v1 = events_harness(1);
    r.insert(&["a:1:first"]).await;
    r.normalize(&v1).await;
    // The runner rebuilds the session index once, before any run.
    let v2 = events_harness(2);
    let runner = runner(&v2);
    r.replay(&runner).await;
    // The version bump's run lists its steps from the session index; the session's run lists
    // its one step at once.
    r.start(&v2).await;
    r.start_session(&v2, "a").await;

    // From here on the session index can't list a run's steps.
    client_on(&r.database)
        .query("ALTER TABLE core_session_block RENAME COLUMN stream TO renamed")
        .execute()
        .await
        .expect("renames");
    assert_eq!(
        runner.pass(&r.stores).await.expect("replays"),
        Progress::Advanced
    );
    assert_eq!(r.titles("a").await, ["v2:first"]);
}

/// A tenant resolver whose store never answers.
struct Unresolved;

#[scry_pipeline::async_trait]
impl scry_platform::TenantResolver for Unresolved {
    async fn resolve(
        &self,
        _principal: scry_platform::Principal,
    ) -> Result<TenantId, scry_platform::ResolveTenantError> {
        Err(scry_platform::ResolveTenantError::new(
            "the tenant store is down",
        ))
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_replay_of_every_session_starts_without_resolving_a_tenant() {
    let r = Replaying::new("all-untenanted").await;
    let mut app = app_on(Arc::clone(&r.stores), TenantId::from_uuid(r.tenant));
    Arc::get_mut(&mut app).expect("one owner").tenants = Arc::new(Unresolved);
    let request = Request::post("/api/v0/admin/replay")
        .header(axum::http::header::HOST, "127.0.0.1:4321")
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"scope":"all"}"#))
        .expect("a valid request");
    let answer = replay::router(app).oneshot(request).await.expect("answers");
    assert_eq!(answer.status(), StatusCode::ACCEPTED);
}

// The admin route starts a run of a harness or a connector the server runs, listed later, and
// finds no other.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_replay_of_one_owner_starts_only_for_a_harness_or_connector_the_server_runs() {
    let r = Replaying::new("owner-route").await;
    let runner = Runner::new(
        &[events_harness(1)],
        &[Box::new(EventsConnector::new(1))],
        &replay_config(),
    );
    let mut app = app_on(Arc::clone(&r.stores), TenantId::from_uuid(r.tenant));
    Arc::get_mut(&mut app).expect("one owner").owners = runner.owners();
    for (owner, expected) in [
        ("nosuch", StatusCode::NOT_FOUND),
        ("test-replay", StatusCode::ACCEPTED),
        ("test-connector", StatusCode::ACCEPTED),
    ] {
        let body = serde_json::json!({ "scope": "owner", "owner": owner }).to_string();
        let request = Request::post("/api/v0/admin/replay")
            .header(header::HOST, "127.0.0.1:4321")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .expect("a valid request");
        let answer = replay::router(Arc::clone(&app))
            .oneshot(request)
            .await
            .expect("answers");
        assert_eq!(answer.status(), expected, "{owner}");
        let bytes = axum::body::to_bytes(answer.into_body(), usize::MAX)
            .await
            .expect("reads the body");
        let answer: serde_json::Value = serde_json::from_slice(&bytes).expect("JSON");
        if expected == StatusCode::ACCEPTED {
            assert_eq!(answer["steps_total"], serde_json::Value::Null, "{owner}");
        }
    }
    let owners: Vec<String> = r
        .stores
        .postgres
        .read_unlisted_replays()
        .await
        .expect("reads the runs")
        .into_iter()
        .filter_map(|run| run.owner.map(|owner| owner.as_str().to_owned()))
        .collect();
    assert_eq!(owners, ["test-replay", "test-connector"]);
}

// The deterministic form of the next test: the session is marked before the live passes run.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_live_pass_leaves_a_marked_sessions_rows_to_its_replay() {
    let r = Replaying::new("marked").await;
    let v1 = events_harness(1);
    r.insert(&["a:1:old1", "a:2:old2", "b:1:old3"]).await;
    r.normalize(&v1).await;

    // While the session is marked, live passes write its new events and later records of its
    // stored ones nowhere, and still advance.
    r.start_session(&v1, "a").await;
    begin_one(&r.stores.postgres).await.expect("a step");
    r.insert(&["a:3:new", "a:1:late", "b:2:new"]).await;
    r.normalize(&v1).await;
    assert_eq!(r.titles("a").await, ["v1:old1", "v1:old2"]);
    assert_eq!(r.titles("b").await, ["v1:new", "v1:old3"]);
    assert_eq!(
        r.done_hi(&v1).await,
        Some(block_max(&r.stores.clickhouse, LOGS).await)
    );

    // The replay writes them, each event once from its first record.
    r.replay(&runner(&v1)).await;
    assert_eq!(r.titles("a").await, ["v1:new", "v1:old1", "v1:old2"]);
}

// A run's listing and each batch of sessions it replays, with the time of each of the batch's
// phases, are debug events of the progress target.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_replay_logs_its_listing_and_each_batch_with_its_phase_times_on_the_progress_target() {
    let r = Replaying::new("progress").await;
    let v1 = events_harness(1);
    r.insert(&["a:1:x"]).await;
    r.normalize(&v1).await;
    r.stores
        .postgres
        .start_replay(&ReplayTrigger::All)
        .await
        .expect("starts the run");

    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_env_filter(tracing_subscriber::EnvFilter::new(format!(
            "{}=debug",
            replay::REPLAY_PROGRESS
        )))
        .with_writer(move || writer.clone())
        .finish();
    let traced = tracing::subscriber::set_default(subscriber);
    r.replay(&runner(&v1)).await;
    drop(traced);

    let logged =
        String::from_utf8(captured.0.lock().expect("no writer panicked").clone()).expect("text");
    let line_count = |message: &str| logged.lines().filter(|line| line.contains(message)).count();
    assert_eq!(line_count("replay listed"), 1, "{logged}");
    assert_eq!(line_count("sessions replayed"), 1, "{logged}");
    for phase in [
        "prepare",
        "mark_wait",
        "stage",
        "lock_wait",
        "tail_stage",
        "swap",
        "relink",
    ] {
        assert!(logged.contains(&format!(" {phase}=")), "{phase}: {logged}");
    }
}

// While a session is marked, live passes leave its counts to the replay, as they leave its rows,
// and count those of another session and of records that name none, each in a block of its own;
// the replay counts each of its records once, a re-send as a duplicate, as a fresh pass would,
// whether it was sent before the mark or during it, and a second replay at the same version keeps
// those counts; later live passes count their own.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_replay_counts_its_sessions_records_once_and_live_passes_count_the_rest() {
    let r = Replaying::new("counts").await;
    let v1 = events_harness(1);
    r.insert(&["a:1:x", "a:2:y"]).await;
    r.normalize(&v1).await;
    assert_eq!(r.range_counts().await, [(2, 0)]);

    r.start_session(&v1, "a").await;
    begin_one(&r.stores.postgres).await.expect("a step");
    r.insert(&["a:3:z", "a:1:again"]).await;
    r.insert(&["b:4:w"]).await;
    r.insert(&["-:5:v"]).await;
    r.normalize(&v1).await;
    r.insert(&["a:3:again"]).await;
    r.normalize(&v1).await;
    assert_eq!(r.range_counts().await, [(2, 0), (1, 0), (1, 0)]);

    r.replay(&runner(&v1)).await;
    assert_eq!(r.titles("a").await, ["v1:x", "v1:y", "v1:z"]);
    assert_eq!(r.range_counts().await, [(3, 2), (1, 0), (1, 0)]);
    r.start_session(&v1, "a").await;
    r.replay(&runner(&v1)).await;
    assert_eq!(r.range_counts().await, [(3, 2), (1, 0), (1, 0)]);

    r.insert(&["a:2:again"]).await;
    r.normalize(&v1).await;
    assert_eq!(r.range_counts().await, [(3, 2), (1, 0), (1, 0), (0, 1)]);
}

// Both records end session a, each with a field of its own, the later one past the session
// index, in a later group of the replay's step: it writes a new extra-field row, but its end row
// is stored, so the replay counts it as a duplicate, as a live pass does.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_replay_counts_a_record_that_repeats_a_stored_fact_with_a_new_extra_field_as_a_duplicate()
{
    let r = Replaying::new("extra-field-repeat").await;
    let v1 = events_harness(1);
    let insert = |body: &'static str, field: &'static str| {
        client_on(&r.database)
            .query(
                "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes, LogAttributes, Body) \
                 VALUES (toDateTime64('2026-01-02 03:04:05', 9), \
                   map('scry.tenant_id', {tenant:String}, 'scry.stream', {stream:String}), \
                   map({field:String}, 'x'), {body:String})",
            )
            .param("tenant", r.tenant.to_string())
            .param("stream", EventsHarness::stream().as_str())
            .param("field", field)
            .param("body", body)
            .execute()
    };
    insert("a:end:x", "first").await.expect("inserts a log");
    r.normalize(&v1).await;

    // The later end arrives once the step began, so only the replay writes it.
    r.start_session(&v1, "a").await;
    begin_one(&r.stores.postgres).await.expect("a step");
    insert("a:end:y", "second").await.expect("inserts a log");
    r.normalize(&v1).await;

    r.replay(&runner(&v1)).await;
    assert_eq!(r.ends("a").await, ["v1:x"]);
    assert_eq!(r.range_counts().await, [(1, 1)]);
    let stored: Vec<String> = client_on(&r.database)
        .query(
            "SELECT path FROM core_content_extra_fields WHERE tenant_id = {tenant:UUID} \
             ORDER BY path",
        )
        .param("tenant", r.tenant.to_string())
        .fetch_all()
        .await
        .expect("reads core_content_extra_fields");
    assert_eq!(stored, ["first", "second"]);
}

// A live pass that saved its plan of the session's new record and failed reruns the plan once the
// mark is gone, reading the marks afresh; the replay waits for it, so the record counts once.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_replay_waits_for_a_saved_plan_and_counts_its_records_once() {
    let r = Replaying::new("counts-plan").await;
    let v1 = events_harness(1);
    r.insert(&["a:1:x"]).await;
    r.normalize(&v1).await;

    r.start_session(&v1, "a").await;
    begin_one(&r.stores.postgres).await.expect("a step");
    r.insert(&["a:2:y"]).await;
    r.save_plan(&v1).await;
    r.replay(&runner(&v1)).await;
    assert_eq!(r.titles("a").await, ["v1:x"], "the step waits");

    // The live pass finishes its plan, then the step goes on.
    r.normalize(&v1).await;
    r.replay(&runner(&v1)).await;
    assert_eq!(r.titles("a").await, ["v1:x", "v1:y"]);
    assert_eq!(r.range_counts().await, [(2, 0)]);
    assert!(
        begin_one(&r.stores.postgres).await.is_none(),
        "the step is done"
    );
}

// A record counts once, under the newest version that counted it, even when a bump moves its
// kind's counting to another normalizer, as Claude Code's `tools.transcript` 6 did: after the
// bump's replay the counts equal a fresh catch-up's, those of records naming no session too.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_replay_counts_each_record_once_under_the_normalizer_that_counts_it_now() {
    let records = ["a:1:x", "a:note1:y", "b:2:z", "-:3:q", "-:note4:w"];
    let events = "test-replay.events".to_owned();
    let notes = "test-replay.notes".to_owned();
    let v1: Arc<dyn Harness> = Arc::new(EventsHarness::new(1).with_notes(1));
    let v2: Arc<dyn Harness> = Arc::new(EventsHarness::new(1).with_notes(2));
    let fresh = Replaying::new("counts-fresh").await;
    fresh.insert(&records).await;
    fresh.normalize(&v2).await;
    let counted_now = [(events.clone(), 1, 3, 0), (notes, 2, 2, 0)];
    assert_eq!(fresh.counts_by_normalizer().await, counted_now);

    let r = Replaying::new("counts-moved").await;
    r.insert(&records).await;
    r.normalize(&v1).await;
    assert_eq!(r.counts_by_normalizer().await, [(events, 1, 3, 2)]);
    r.start(&v2).await;
    r.replay(&runner(&v2)).await;
    assert_eq!(r.counts_by_normalizer().await, counted_now);
}

// The live passes and the replay run on their own tasks, so their steps interleave.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the services"]
async fn a_session_written_during_its_replay_loses_and_doubles_no_row() {
    let r = Arc::new(Replaying::new("live-session").await);
    let v1 = events_harness(1);
    let first: Vec<String> = (1..=40).map(|n| format!("a:{n}:old{n}")).collect();
    r.insert(&first.iter().map(String::as_str).collect::<Vec<_>>())
        .await;
    r.normalize(&v1).await;

    // While the session replays, its harness keeps writing: new events, and later records of
    // events already stored, whose first records' rows must win.
    let v2 = events_harness(2);
    r.start(&v2).await;
    let (writing, replaying) = (Arc::clone(&r), Arc::clone(&r));
    let (writer_harness, replay_harness) = (Arc::clone(&v2), Arc::clone(&v2));
    let writer = tokio::spawn(async move {
        for batch in 0..10 {
            let bodies: Vec<String> = (1..=8)
                .map(|n| format!("a:{}:new{batch}", 40 + batch * 8 + n))
                .chain([format!("a:{}:late", batch + 1)])
                .collect();
            writing
                .insert(&bodies.iter().map(String::as_str).collect::<Vec<_>>())
                .await;
            writing.normalize(&writer_harness).await;
        }
    });
    let replayer = tokio::spawn(async move {
        replaying.replay(&runner(&replay_harness)).await;
    });
    tokio::time::timeout(Duration::from_secs(120), async {
        writer.await.expect("the writer ends");
        replayer.await.expect("the replay ends");
    })
    .await
    .expect("both end within the timeout");
    r.normalize(&v2).await;
    r.replay(&runner(&v2)).await;

    // Every event once, from its first record, in the new version.
    let mut expected: Vec<String> = (1..=40)
        .map(|n| format!("v2:old{n}"))
        .chain((0..10).flat_map(|batch| (1..=8).map(move |_| format!("v2:new{batch}"))))
        .collect();
    expected.sort();
    assert_eq!(r.titles("a").await, expected);
}

/// `titles` of [`large`] values, each cut to its version and the value [`large`] padded.
fn title_prefixes(titles: Vec<String>) -> Vec<String> {
    titles
        .into_iter()
        .map(|title| title.chars().take(5).collect())
        .collect()
}

// Each row is about 450 kB, so `s`'s rows fill the first chunk and `b`'s the second.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_plan_rerun_after_its_session_was_marked_keeps_each_chunks_token() {
    let r = Replaying::new("rerun-marked").await;
    let v1 = events_harness(1);
    r.insert(&[
        &format!("s:1:{}", large("s1")),
        &format!("s:2:{}", large("s2")),
        &format!("b:1:{}", large("b1")),
        &format!("b:2:{}", large("b2")),
    ])
    .await;

    // The first try lands `s`'s chunk and fails; then `s` is marked, and the rerun leaves its
    // rows out of their chunk without moving `b`'s rows into it.
    r.fail_after_one_chunk(&v1, &BTreeSet::new()).await;
    r.start_session(&v1, "s").await;
    begin_one(&r.stores.postgres).await.expect("a step");
    r.normalize(&v1).await;
    assert_eq!(title_prefixes(r.titles("b").await), ["v1:b1", "v1:b2"]);

    r.replay(&runner(&v1)).await;
    assert_eq!(title_prefixes(r.titles("s").await), ["v1:s1", "v1:s2"]);
    assert_eq!(r.events().await.len(), 4, "each event once");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_replay_waiting_for_a_plan_keeps_the_rows_its_first_try_landed_until_its_swap() {
    let r = Replaying::new("rerun-landed").await;
    let v1 = events_harness(1);
    r.insert(&[
        &format!("s:1:{}", large("s1")),
        &format!("s:2:{}", large("s2")),
        &format!("b:1:{}", large("b1")),
        &format!("b:2:{}", large("b2")),
    ])
    .await;

    // The first try lands `s`'s chunk and fails; `s`'s replay waits for the rerun, which writes
    // nothing of `s`, so `s` keeps the rows the first try landed until the replay swaps them.
    r.fail_after_one_chunk(&v1, &BTreeSet::new()).await;
    r.start_session(&v1, "s").await;
    r.replay(&runner(&v1)).await;
    r.normalize(&v1).await;
    assert_eq!(title_prefixes(r.titles("s").await), ["v1:s1", "v1:s2"]);
    r.replay(&runner(&v1)).await;
    assert_eq!(title_prefixes(r.titles("s").await), ["v1:s1", "v1:s2"]);
    assert_eq!(title_prefixes(r.titles("b").await), ["v1:b1", "v1:b2"]);
    assert_eq!(r.events().await.len(), 4, "each event once");
    assert!(
        begin_one(&r.stores.postgres).await.is_none(),
        "the step is done"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_replay_marked_before_a_plans_failed_try_maps_the_plans_blocks() {
    let r = Replaying::new("rerun-unmarked").await;
    let v1 = events_harness(1);
    r.insert(&[
        &format!("s:1:{}", large("s1")),
        &format!("s:2:{}", large("s2")),
        &format!("b:1:{}", large("b1")),
        &format!("b:2:{}", large("b2")),
    ])
    .await;

    // The first try runs while `s` is marked and fails; `s`'s replay waits for the rerun, which
    // still leaves `s`'s rows out, then maps the plan's blocks itself.
    r.start_session(&v1, "s").await;
    begin_one(&r.stores.postgres).await.expect("a step");
    let replaying = BTreeSet::from([(TenantId::from_uuid(r.tenant), EventsHarness::session("s"))]);
    r.fail_after_one_chunk(&v1, &replaying).await;
    r.replay(&runner(&v1)).await;
    r.normalize(&v1).await;
    r.replay(&runner(&v1)).await;
    assert_eq!(title_prefixes(r.titles("s").await), ["v1:s1", "v1:s2"]);
    assert_eq!(title_prefixes(r.titles("b").await), ["v1:b1", "v1:b2"]);
    assert_eq!(r.events().await.len(), 4, "each event once");
    assert!(
        begin_one(&r.stores.postgres).await.is_none(),
        "the step is done"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_version_bump_rewrites_the_rows_the_old_versions_stopped_pass_landed() {
    let r = Replaying::new("bump-plan").await;
    let v1 = events_harness(1);
    r.insert(&[
        &format!("s:1:{}", large("s1")),
        &format!("s:2:{}", large("s2")),
        &format!("b:1:{}", large("b1")),
        &format!("b:2:{}", large("b2")),
    ])
    .await;

    // The old version's pass indexes the plan's blocks, lands `s`'s chunk and stops with its plan
    // saved. The run lists `s` from the index; its steps then wait for the scan to finish the
    // plan, which leaves their sessions to them.
    r.fail_after_one_chunk(&v1, &BTreeSet::new()).await;
    let v2 = events_harness(2);
    r.start(&v2).await;
    let runner = runner(&v2);
    r.replay(&runner).await;
    r.normalize(&v2).await;
    r.replay(&runner).await;
    assert_eq!(title_prefixes(r.titles("s").await), ["v2:s1", "v2:s2"]);
    assert_eq!(title_prefixes(r.titles("b").await), ["v2:b1", "v2:b2"]);
    assert_eq!(r.events().await.len(), 4, "each event once");
}

// A scan pass indexes its range before any core insert, so a run started after a try that failed
// partway lists a session whose only rows that try landed, though the stream is already whole.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_version_bump_rewrites_a_session_whose_only_rows_a_failed_scan_pass_landed() {
    let r = Replaying::new("bump-failed-pass").await;
    let v1 = events_harness(1);
    r.insert(&["b:1:y"]).await;
    r.start(&v1).await;
    r.replay(&runner(&v1)).await;
    let whole = r
        .stores
        .postgres
        .read_whole_indexes(&EventsHarness::kind(), SESSION_INDEX_VERSION)
        .await
        .expect("reads the whole indexes");
    assert_eq!(whole, BTreeSet::from([EventsHarness::indexed_stream()]));

    // `core_session_end` takes `a`'s end before `core_session_event` refuses its event, so the
    // pass fails with its plan saved and the end landed.
    r.insert(&["a:1:x", "a:end:done"]).await;
    let client = client_on(&r.database);
    client
        .query("ALTER TABLE core_session_event ADD CONSTRAINT refuse CHECK title != 'v1:x'")
        .execute()
        .await
        .expect("adds the constraint");
    let scans = Scan::for_harness(&v1, &r.live, blocks(8));
    let [scan] = scans.as_slice() else {
        panic!("one scan");
    };
    let error = scan
        .pass(&r.stores, &r.heads)
        .await
        .expect_err("the event's insert fails");
    assert!(
        matches!(
            error,
            PassError::InsertCore {
                table: CoreTable::SessionEvent,
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(r.ends("a").await, ["v1:done"]);
    client
        .query("ALTER TABLE core_session_event DROP CONSTRAINT refuse")
        .execute()
        .await
        .expect("drops the constraint");

    let v2 = events_harness(2);
    r.start(&v2).await;
    let runner = runner(&v2);
    r.replay(&runner).await;
    r.normalize(&v2).await;
    r.replay(&runner).await;
    assert_eq!(r.ends("a").await, ["v2:done"]);
    assert_eq!(r.titles("a").await, ["v2:x"]);
    assert_eq!(r.titles("b").await, ["v2:y"]);
}

// The scan's cursor has no version, so the new version's rerun of the old one's plan counts under
// the old pass's ids: it finds the old counts and writes none, and the run's swaps replace them.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_version_bump_counts_once_under_the_new_version_the_records_a_stopped_pass_counted() {
    let r = Replaying::new("bump-plan-counts").await;
    let v1 = events_harness(1);
    let events = "test-replay.events".to_owned();
    r.insert(&["s:1:s1", "s:2:s2", "b:1:b1", "-:3:q3"]).await;

    // The old version's pass lands its index rows, rows and counts and stops with its plan saved.
    r.stop_before_finish(&v1).await;
    assert_eq!(r.counts_by_normalizer().await, [(events.clone(), 1, 4, 0)]);
    let v2 = events_harness(2);
    r.start(&v2).await;
    let runner = runner(&v2);
    r.replay(&runner).await;
    r.normalize(&v2).await;
    assert_eq!(
        r.counts_by_normalizer().await,
        [(events.clone(), 1, 4, 0)],
        "the rerun writes no count of its own"
    );
    r.replay(&runner).await;
    assert_eq!(r.titles("s").await, ["v2:s1", "v2:s2"]);
    assert_eq!(r.titles("b").await, ["v2:b1"]);
    assert_eq!(r.accounts().await, ["v2:q3"]);
    assert_eq!(r.counts_by_normalizer().await, [(events, 2, 4, 0)]);
    let duplicate_count: u64 = r
        .range_counts()
        .await
        .into_iter()
        .map(|(_, duplicate)| duplicate)
        .sum();
    assert_eq!(duplicate_count, 0, "no record counts as a repeat of itself");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn records_that_name_no_session_replay_once_every_normalizer_has_passed_them() {
    let r = Replaying::new("sessionless").await;
    let v1 = events_harness(1);
    r.insert(&["-:1:q1", "a:1:x"]).await;
    let first = block_max(&r.stores.clickhouse, LOGS).await;
    r.insert(&["-:2:q2"]).await;
    r.normalize(&v1).await;
    // Another stream's quota sample with no session, from the first block.
    let connector = RowOrigin {
        tenant_id: TenantId::from_uuid(r.tenant),
        harness: "test-connector".parse().expect("a valid kind"),
        ts: later(),
    };
    let mut header = connector.header(EventId::from_bytes(random().to_be_bytes()));
    header.raw_ref.block = first;
    r.write_foreign([CoreRow::QuotaSample(Box::new(
        scry_schema::QuotaSampleRow {
            header,
            harness: connector.harness.clone(),
            session_id: None,
            account: Some("connector".into()),
            window: "five_hour".parse().expect("a valid window"),
            window_minutes: None,
            used_basis_points: None,
            resets_at: None,
            fetched_at: later(),
            source: scry_schema::QuotaSource::UsageRequest,
            claude_code_extra_usage_used_cents: None,
            claude_code_extra_usage_is_enabled: None,
            claude_code_extra_usage_disabled_reason: None,
            claude_code_extra_usage_is_spend_limit_reached: None,
            claude_code_extra_usage_is_user_disabled: None,
            claude_code_extra_usage_monthly_limit_cents: None,
            claude_code_extra_usage_currency: None,
            codex_is_ordinary_usage_allowed: None,
            codex_has_credits: None,
            codex_plan_type: None,
        },
    ))])
    .await;
    // The runner's rebuild of the index reads a block the scan hasn't reached.
    r.insert(&["-:3:q3"]).await;

    // The new version's group of those blocks reaches one its normalizer hasn't, so it waits
    // for the live pass, and then rewrites every block of the group.
    let v2 = events_harness(2);
    r.start(&v2).await;
    let runner = runner(&v2);
    r.replay(&runner).await;
    assert_eq!(r.titles("a").await, ["v2:x"]);
    assert_eq!(r.accounts().await, ["connector", "v1:q1", "v1:q2"]);
    let lag = lag_of(&r.stores, r.tenant).await;
    assert_eq!(lag["replays"][0]["stall"]["kind"], "waiting", "{lag}");
    r.normalize(&v2).await;
    assert_eq!(r.accounts().await, ["connector", "v1:q1", "v1:q2", "v2:q3"]);
    r.replay(&runner).await;
    assert_eq!(r.accounts().await, ["connector", "v2:q1", "v2:q2", "v2:q3"]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_step_that_waits_for_a_normalizer_holds_no_later_step() {
    let r = Replaying::new("held").await;
    let v1 = events_harness(1);
    r.insert(&["-:1:q1", "a:1:x"]).await;
    r.normalize(&v1).await;
    // The runner's rebuild of the index reads a block the scan hasn't reached.
    r.insert(&["-:2:q2"]).await;

    // The version bump's group of records with no session waits for its normalizer, and a
    // session's run, started once it waits, goes first.
    let v2 = events_harness(2);
    r.start(&v2).await;
    let runner = runner(&v2);
    r.replay(&runner).await;
    r.start_session(&v2, "a").await;
    assert_eq!(
        runner.pass(&r.stores).await.expect("replays"),
        Progress::Advanced,
        "the session's run replays behind the held step"
    );
    assert_eq!(r.accounts().await, ["v1:q1"]);
}

// A step that fails on every try, here one of a harness this server no longer runs, holds back
// no other run: it waits behind every other step, its session unmarked for live passes, while
// its run shows why it fails.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_step_that_fails_every_try_holds_back_no_other_run() {
    let r = Replaying::new("failing").await;
    let v1 = events_harness(1);
    r.insert(&["a:1:first"]).await;
    r.normalize(&v1).await;
    let postgres = &r.stores.postgres;
    let codex: HarnessKind = "codex".parse().expect("a valid kind");
    let gone = postgres
        .start_replay(&ReplayTrigger::All)
        .await
        .expect("starts");
    let step = ReplayStep::Session {
        tenant_id: TenantId::from_uuid(r.tenant),
        harness: codex.clone(),
        session_id: EventsHarness::session("a"),
    };
    postgres
        .list_steps(gone.replay, &[step])
        .await
        .expect("lists");
    r.start_session(&v1, "a").await;

    let runner = runner(&v1);
    let error = runner
        .pass(&r.stores)
        .await
        .expect_err("this server runs no codex harness");
    assert!(
        matches!(error, replay::ReplayError::UnknownOwner(_)),
        "{error:?}"
    );
    assert_eq!(
        postgres
            .read_replaying_sessions(&codex)
            .await
            .expect("reads the marks"),
        BTreeSet::new()
    );
    assert_eq!(
        runner.pass(&r.stores).await.expect("replays"),
        Progress::Advanced,
        "the session's run replays behind the failed step"
    );
    let runs = lag_of(&r.stores, r.tenant).await["replays"].clone();
    assert_eq!(runs.as_array().map(Vec::len), Some(1), "{runs}");
    assert_eq!(runs[0]["stall"]["kind"], "failing", "{runs}");
    assert_eq!(
        runs[0]["stall"]["reason"], "harness or connector codex doesn't run on this server",
        "{runs}"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_replay_relinks_that_session_at_a_newer_generation() {
    let r = Replaying::new("relink").await;
    let v1 = events_harness(1);
    let linker: LinkerId = "test-replay.events".parse().expect("a valid id");
    let linking = EventsLinking::open(
        &r.stores,
        Arc::new(EmptyBatchLinker::sessions(linker.clone())),
    )
    .await;
    let link = async || linking.link(&r.stores).await;
    let generations =
        |session: &str| r.generations(&linker, EventsHarness::session(session).into());

    r.insert(&["a:1:x", "b:1:y", "c:1:gone"]).await;
    r.normalize(&v1).await;
    link().await;
    let (a, b, c) = (
        generations("a").await,
        generations("b").await,
        generations("c").await,
    );
    assert_eq!((a.len(), b.len(), c.len()), (1, 1, 1));

    // The replayed session keeps its link batch, and one newer link batch supersedes it.
    r.start_session(&v1, "a").await;
    r.replay(&runner(&v1)).await;
    assert_eq!(generations("a").await, a);
    link().await;
    let relinked = generations("a").await;
    assert_eq!(relinked.len(), 2, "{relinked:?}");
    assert!(relinked[1] > a[0], "{relinked:?} after {a:?}");
    assert_eq!(
        generations("b").await,
        b,
        "the other session stays linked as it was"
    );

    // A fix that stops writing every row of a session leaves it no unit to link: its link batch
    // goes, and no settle links it again. The version bump replays every session in one replay
    // batch, whose sessions with rows each relink once, at a newer generation.
    let v2 = events_harness(2);
    r.start(&v2).await;
    r.replay(&runner(&v2)).await;
    linking
        .consumer
        .settle(&r.stores, &ServerConfig::default())
        .await
        .expect("settles");
    assert_eq!(r.titles("c").await, Vec::<String>::new());
    assert!(generations("c").await.is_empty(), "after {c:?}");
    for (session, linked) in [("a", &relinked), ("b", &b)] {
        let bumped = generations(session).await;
        assert_eq!(bumped.len(), linked.len() + 1, "{session}: {bumped:?}");
        assert!(
            bumped.starts_with(linked) && bumped.last() > linked.last(),
            "{session}: {bumped:?} after {linked:?}"
        );
    }
}

/// Settles every linker of `harnesses` and `connectors`, then the call lines, then the session
/// facts, in the order their loops store a replayed session: its facts wait while its call lines
/// or a relinked linker entry are due.
pub(crate) async fn settle_facts_after_inputs(
    stores: &Arc<Stores>,
    harnesses: &[Arc<dyn Harness>],
    connectors: &[Box<dyn Connector>],
) {
    let consumers = crate::link_consumers(
        harnesses,
        connectors,
        &broadcast::channel(1).0,
        &crate::counter::Counters::default(),
    );
    let linkers = consumers
        .into_iter()
        .filter(|consumer| matches!(**consumer, LinkConsumer::Linker { .. }));
    let core = [LinkConsumer::call_lines(), LinkConsumer::session_facts()].map(Arc::new);
    for consumer in linkers.chain(core) {
        consumer
            .settle(stores, &settle_at_once())
            .await
            .expect("settles");
    }
}

// A Claude Code subagent's calls have their OTel rows in the root's session, so a replay that
// removes such a row, of a run that doesn't list the subagent's session, still settles it again.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_replay_queues_the_derived_rows_of_the_sessions_related_to_it() {
    let r = Replaying::new("replay-related").await;
    let v1 = events_harness(1);
    r.insert(&["root:1:x", "agent:1:y", "alone:1:z"]).await;
    r.normalize(&v1).await;
    let tenant = TenantId::from_uuid(r.tenant);
    let [root, agent] = ["root", "agent"].map(EventsHarness::session);
    client_on(&r.database)
        .query(&format!(
            "INSERT INTO core_session (tenant_id, event_id, ts, stream, root_session_id) \
             VALUES ('{tenant}', unhex('{agent}'), now64(9), 'test-connector', unhex('{root}'))"
        ))
        .execute()
        .await
        .expect("writes the agent's session");

    r.start_session(&v1, "root").await;
    r.replay(&runner(&v1)).await;
    let queued: Vec<Unit> = session_steps_queue(&r.stores.postgres)
        .await
        .into_iter()
        .filter(|entry| entry.tenant_id() == tenant)
        .map(|entry| entry.unit())
        .collect();
    assert_eq!(queued, [Unit::Session(agent)]);
}

// A fix that stops writing every row of a session leaves no new block or linker batch to queue
// it, so the replay queues it for the derived tables, and the next settle stores its facts
// deleted: it leaves its tree.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_replay_that_leaves_a_session_no_rows_stores_its_facts_deleted() {
    let r = Replaying::new("replay-facts").await;
    let v1 = events_harness(1);
    r.insert(&["c:1:gone"]).await;
    r.normalize(&v1).await;
    let session = EventsHarness::session("c");
    r.write_session_fact_titled(session, 0, "").await;

    let v2 = events_harness(2);
    r.start(&v2).await;
    r.start_session(&v2, "c").await;
    r.replay(&runner(&v2)).await;
    let tenant = TenantId::from_uuid(r.tenant);
    let queued: Vec<(Unit, bool)> = session_facts_queue(&r.stores.postgres)
        .await
        .into_iter()
        .filter(|entry| entry.tenant_id() == tenant)
        .map(|entry| (entry.unit(), entry.ended()))
        .collect();
    assert_eq!(queued, [(Unit::Session(session), true)]);

    // The replay queues the call lines too, and the facts wait for them to store first.
    for consumer in [LinkConsumer::call_lines(), LinkConsumer::session_facts()] {
        Arc::new(consumer)
            .settle(&r.stores, &settle_at_once())
            .await
            .expect("settles");
    }
    let live: u64 = client_on(&r.database)
        .query("SELECT count() FROM core_session_fact FINAL WHERE tenant_id = {tenant:UUID}")
        .param("tenant", r.tenant.to_string())
        .fetch_one()
        .await
        .expect("counts");
    assert_eq!(live, 0, "absent once stored deleted");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_replay_relinks_its_own_turns_alone() {
    let r = Replaying::new("relink-turns").await;
    let v1: Arc<dyn Harness> = Arc::new(with_turns(1));
    let linker = turn_linker_id();
    let linking =
        EventsLinking::open(&r.stores, Arc::new(EmptyBatchLinker::turns(linker.clone()))).await;
    let generations = |session: &str, turn: &str| {
        r.generations(&linker, EventsHarness::turn(session, turn).into())
    };

    r.insert(&["a:t1.1:x", "a:t2.1:gone", "b:t3.1:y"]).await;
    // `a`'s and `b`'s spans share a trace, as the turns of one `codex exec` run do.
    let trace: TraceId = "0af7651916cd43dd8448eb211c80319c"
        .parse()
        .expect("a valid id");
    r.write_foreign([
        foreign_span(&r, "a", "t1", &trace),
        foreign_span(&r, "b", "t3", &trace),
    ])
    .await;
    r.normalize(&v1).await;
    linking.link(&r.stores).await;
    let (t1, t2, t3) = (
        generations("a", "t1").await,
        generations("a", "t2").await,
        generations("b", "t3").await,
    );
    assert_eq!((t1.len(), t2.len(), t3.len()), (1, 1, 1));

    // Each of the replayed session's turns relinks once, at a newer generation that supersedes
    // the link batch it kept; the other session's turn keeps its link batch alone.
    r.start_session(&v1, "a").await;
    r.replay(&runner(&v1)).await;
    linking.link(&r.stores).await;
    for (turn, linked) in [("t1", &t1), ("t2", &t2)] {
        let relinked = generations("a", turn).await;
        assert_eq!(relinked.len(), 2, "{turn}: {relinked:?}");
        assert!(
            relinked[1] > linked[0],
            "{turn}: {relinked:?} after {linked:?}"
        );
    }
    assert_eq!(
        generations("b", "t3").await,
        t3,
        "the other session's turn stays linked as it was"
    );

    // A fix that stops writing every row of a turn takes the turn's link batches with them. The
    // version bump replays both sessions in one replay batch, which queues each other turn under
    // its own session, so a settle alone relinks it once, at a newer generation.
    let (t1, t3) = (generations("a", "t1").await, generations("b", "t3").await);
    let v2: Arc<dyn Harness> = Arc::new(with_turns(2));
    r.start(&v2).await;
    r.replay(&runner(&v2)).await;
    linking
        .consumer
        .settle(&r.stores, &settle_at_once())
        .await
        .expect("settles");
    assert_eq!(generations("a", "t2").await, Vec::<u64>::new());
    for (session, turn, linked) in [("a", "t1", &t1), ("b", "t3", &t3)] {
        let bumped = generations(session, turn).await;
        assert_eq!(bumped.len(), linked.len() + 1, "{turn}: {bumped:?}");
        assert!(
            bumped.starts_with(linked) && bumped.last() > linked.last(),
            "{turn}: {bumped:?} after {linked:?}"
        );
    }
}

/// The lag route's answer to `tenant` over `stores`.
async fn lag_of(stores: &Arc<Stores>, tenant: Uuid) -> serde_json::Value {
    lag_from(app_on(Arc::clone(stores), TenantId::from_uuid(tenant))).await
}

/// The lag route's answer from `app`.
async fn lag_from(app: Arc<App>) -> serde_json::Value {
    let request = Request::get("/api/v0/pipeline/lag")
        .body(Body::empty())
        .expect("a valid request");
    let response = router(app)
        .oneshot(request)
        .await
        .expect("the router is infallible");
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("reads the body");
    serde_json::from_slice(&body).expect("JSON")
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_links_route_reports_the_units_queued_and_relinked_apart_from_the_lag() {
    let tenant = Uuid::from_u128(random());
    let stores = Arc::new(stores().await);
    let app = app_on(Arc::clone(&stores), TenantId::from_uuid(tenant));
    let (status, _, links) = send(&app, "GET", "/api/v0/pipeline/links", None).await;
    assert_eq!(status, StatusCode::OK);

    // A tenant with no rows has relinked no unit.
    assert_eq!(links["units_relinked"], 0);
    assert!(links["units_queued"].is_u64());
    assert_eq!(lag_of(&stores, tenant).await.get("links"), None);
}

// Each session but `live` began in 2026-01; the calls of `unpriced` and `ready` are as old, and the
// call of `resumed` was just made.
#[tokio::test]
#[ignore = "needs the services"]
async fn the_history_import_route_counts_the_old_sessions_no_page_shows_in_full() {
    const OLD: &str = "'2026-01-01 00:00:00'";
    let now = server_now();
    let tenant = Uuid::from_u128(random());
    let app = app_on(Arc::new(stores().await), TenantId::from_uuid(tenant));
    let import = async || {
        let (status, _, body) = send(&app, "GET", "/api/v0/pipeline/history-import", None).await;
        assert_eq!(status, StatusCode::OK);
        body
    };
    assert_eq!(
        import().await,
        serde_json::json!({"is_importing": false, "is_waiting_for_disk": false, "sessions_ready": 0, "sessions_total": 0}),
        "an install with no session"
    );

    let insert = async |table: &str, columns: &str, rows: &[String]| {
        raw_client()
            .query(&format!(
                "INSERT INTO {table} (tenant_id, {columns}) VALUES {}",
                rows.join(", ")
            ))
            .execute()
            .await
            .expect("inserts");
    };
    let id = |name: &str| format!("toFixedString('{name}', 16)");
    let session = |name: &str, ts: &str| format!("('{tenant}', {}, {ts})", id(name));
    insert(
        "core_session",
        "event_id, ts",
        &[
            session("unstored", OLD),
            session("unpriced", OLD),
            session("resumed", OLD),
            session("callless", OLD),
            session("returned", OLD),
            session("stepless", OLD),
            session("ready", OLD),
            session("live", &now),
        ],
    )
    .await;
    // Codex's OTel facet stands in for a session row, here of one more session.
    insert(
        "core_session_billing",
        "event_id, ts, stream",
        &["unstored", "billed"]
            .map(|name| format!("('{tenant}', {}, {OLD}, 'codex.otel')", id(name))),
    )
    .await;
    let facts = |name: &str, generation: u64, calls: u64| {
        format!("('{tenant}', {}, {generation}, {calls})", id(name))
    };
    insert(
        "core_session_fact",
        "session_id, generation, llm_call_count",
        &[
            facts("unpriced", 1, 0),
            facts("resumed", 1, 0),
            facts("callless", 1, 0),
            facts("returned", 1, 0),
            facts("stepless", 1, 1),
            facts("ready", 1, 0),
            facts("ready", 2, 1),
        ],
    )
    .await;
    insert(
        "core_session_step",
        "session_id, event_id, kind",
        // `stepless` has the step of its turn, stored before its call arrived.
        &[("stepless", "turn"), ("ready", "llm_call")]
            .map(|(name, kind)| format!("('{tenant}', {}, {}, '{kind}')", id(name), id(kind))),
    )
    .await;
    // `returned` lost its row, so its newest facts are stored deleted, and has it back.
    insert(
        "core_session_fact",
        "session_id, generation, is_deleted",
        &[format!("('{tenant}', {}, 2, 1)", id("returned"))],
    )
    .await;
    let call = |name: &str, ts: &str| {
        format!(
            "('{tenant}', toFixedString(unhex('{:032x}'), 16), {ts}, {})",
            random(),
            id(name)
        )
    };
    insert(
        "core_llm_call",
        "event_id, ts, session_id",
        &[
            call("unpriced", OLD),
            call("ready", OLD),
            call("resumed", &now),
        ],
    )
    .await;

    assert_eq!(
        import().await,
        serde_json::json!({"is_importing": true, "is_waiting_for_disk": false, "sessions_ready": 3, "sessions_total": 8}),
        "`unstored`, `unpriced`, `returned`, `stepless` and `billed` aren't ready"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_lag_route_answers_a_cursor_whose_rows_cant_be_read_with_its_error() {
    let database = DedicatedDatabase::new("lag-errors");
    let stores = Arc::new(stores_on((*database).clone()).await);
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let key = scan_key();
    let _planned = plan_cursor(&stores.postgres, key.clone(), Uuid::from_u128(random()), 1).await;
    let mut app = Arc::into_inner(app_on(Arc::clone(&stores), tenant)).expect("one owner");
    app.running = Arc::from([key]);
    let app = Arc::new(app);
    assert_eq!(
        lag_from(Arc::clone(&app)).await["cursors"][0]["rows_error"],
        serde_json::Value::Null
    );

    // The cursor's table is gone: the cursor names its error, and the route still answers.
    client_on(&database)
        .query("RENAME TABLE raw_otel_logs TO raw_otel_logs_away")
        .execute()
        .await
        .expect("renames the table");
    let answer = lag_from(app).await;
    let cursor = &answer["cursors"][0];
    assert_eq!(cursor["rows"], serde_json::Value::Null, "{cursor}");
    let error = cursor["rows_error"].as_str().expect("an error");
    assert!(error.contains("raw_otel_logs"), "{error}");
    assert_eq!(answer["lag_rows"], 0);
}

// The replay runs on its own task, so the test can read the route while its map waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the services"]
async fn the_lag_route_shows_a_running_replay_and_the_callers_session_it_replays() {
    let r = Arc::new(Replaying::new("lag-replay").await);
    let v1: Arc<dyn Harness> = Arc::new(with_turns(1));
    r.insert(&["a:t1.1:x"]).await;
    r.normalize(&v1).await;
    assert_eq!(
        lag_of(&r.stores, r.tenant).await["replays"],
        serde_json::json!([])
    );

    let v2 = with_turns(2);
    let park = Arc::clone(&v2.map_park);
    let v2: Arc<dyn Harness> = Arc::new(v2);
    r.start(&v2).await;
    let listing = lag_of(&r.stores, r.tenant).await;
    let run = &listing["replays"][0];
    assert_eq!(run["trigger"], "version_bump");
    assert_eq!(run["owner"], EventsHarness::kind().as_str());
    assert_eq!(run["bumps"][0]["kind"], "changed");
    assert_eq!(
        run["bumps"][0]["from_version"], 1,
        "the version that wrote the history"
    );
    assert_eq!(run["bumps"][0]["to_version"], 2);
    assert_eq!(
        (&run["steps_done"], &run["steps_total"], &run["session_id"]),
        (
            &serde_json::json!(0),
            &serde_json::Value::Null,
            &serde_json::Value::Null
        ),
        "the run hasn't listed its steps"
    );
    let (parked, release) = park.arm();
    let (replaying, harness) = (Arc::clone(&r), Arc::clone(&v2));
    let pass = tokio::spawn(async move { runner(&harness).pass(&replaying.stores).await });
    parked.await.expect("the replay maps");
    let mine = lag_of(&r.stores, r.tenant).await;
    let run = &mine["replays"][0];
    assert_eq!(run["id"], listing["replays"][0]["id"], "one run");
    assert_eq!(
        (&run["steps_done"], &run["steps_total"], &run["session_id"]),
        (
            &serde_json::json!(0),
            &serde_json::json!(1),
            &serde_json::json!(EventsHarness::session("a").to_string())
        )
    );
    let other = lag_of(&r.stores, Uuid::from_u128(random())).await;
    assert_eq!(other["replays"][0]["session_id"], serde_json::Value::Null);

    release.send(()).expect("the map waits");
    assert_eq!(
        pass.await.expect("the pass runs").expect("replays"),
        Progress::Advanced
    );
    assert_eq!(
        lag_of(&r.stores, r.tenant).await["replays"],
        serde_json::json!([])
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_replays_route_lists_ended_and_running_runs_newest_first_a_page_at_a_time() {
    let database = DedicatedDatabase::new("replays-route");
    let stores = Arc::new(stores_on((*database).clone()).await);
    let app = app_on(
        Arc::clone(&stores),
        TenantId::from_uuid(Uuid::from_u128(random())),
    );
    let postgres = &stores.postgres;
    // A secret purge that lists no steps and ends with its rewrite, then a run still running.
    let ended = postgres
        .start_replay(&ReplayTrigger::PurgeSecret)
        .await
        .expect("starts");
    postgres.list_steps(ended.replay, &[]).await.expect("lists");
    postgres.end_purge(ended.replay).await.expect("ends");
    let running = postgres
        .start_replay(&ReplayTrigger::All)
        .await
        .expect("starts");

    let (status, _, answer) = send(&app, "GET", "/api/v0/pipeline/replays", None).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let runs: Vec<_> = answer["items"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|run| (&run["id"], &run["trigger"], run["ended_at"].is_string()))
        .collect();
    assert_eq!(
        runs,
        [
            (
                &serde_json::json!(running.key),
                &serde_json::json!("all"),
                false
            ),
            (
                &serde_json::json!(ended.key),
                &serde_json::json!("purge_secret"),
                true
            ),
        ]
    );

    assert_eq!(
        answer["next_page_token"],
        serde_json::Value::Null,
        "{answer}"
    );

    // A page with more after it names the next, which is exactly full and ends the list.
    let (status, _, newest) = send(&app, "GET", "/api/v0/pipeline/replays?limit=1", None).await;
    assert_eq!(status, StatusCode::OK, "{newest}");
    let ids = |page: &serde_json::Value| -> Vec<serde_json::Value> {
        page["items"]
            .as_array()
            .expect("a list")
            .iter()
            .map(|run| run["id"].clone())
            .collect()
    };
    assert_eq!(ids(&newest), [serde_json::json!(running.key)]);
    let token = newest["next_page_token"].as_str().expect("a next page");
    let uri = format!("/api/v0/pipeline/replays?limit=1&page_token={token}");
    let (status, _, older) = send(&app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{older}");
    assert_eq!(ids(&older), [serde_json::json!(ended.key)]);
    assert_eq!(older["next_page_token"], serde_json::Value::Null, "{older}");

    for query in ["limit=0", "limit=1001", "page_token=nope"] {
        let uri = format!("/api/v0/pipeline/replays?{query}");
        let (status, _, refusal) = send(&app, "GET", &uri, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {refusal}");
    }
}

/// What a reader saw of one session's events.
#[derive(Debug)]
struct Observation {
    /// When ClickHouse began the read, in microseconds since the epoch.
    at_micros: i64,
    /// The events' titles, sorted.
    titles: Vec<String>,
}

/// Reads the tenant's session `native`'s events over and over until `reading` is cancelled,
/// sending each read's titles on `latest`.
async fn read_until(
    r: Arc<Replaying>,
    native: &'static str,
    latest: watch::Sender<Vec<String>>,
    reading: CancellationToken,
) -> Vec<Observation> {
    let client = client_on(&r.database);
    let mut seen = Vec::new();
    while !reading.is_cancelled() {
        let (at_micros, titles): (i64, String) = client
            .query(
                "SELECT toUnixTimestamp64Micro(now64(6)), \
                   arrayStringConcat(arraySort(groupArray(assumeNotNull(title))), ' ') \
                 FROM core_session_event WHERE tenant_id = {tenant:UUID} \
                   AND session_id = toFixedString(unhex({session:String}), 16)",
            )
            .param("tenant", r.tenant.to_string())
            .param("session", EventsHarness::session(native).to_string())
            .fetch_one()
            .await
            .expect("reads the session");
        let titles: Vec<String> = titles.split_whitespace().map(str::to_owned).collect();
        // The test waits on the latest read, and checks every read.
        latest.send_replace(titles.clone());
        seen.push(Observation { at_micros, titles });
    }
    seen
}

/// A statement of a swap, as the query log holds it.
#[derive(Debug)]
struct SwapStatement {
    /// When it began, in microseconds since the epoch.
    start_micros: i64,
    /// Its first three words, such as `DELETE FROM core_session_event`.
    head: String,
}

/// Every swap statement that finished in `database`, each table's `DELETE` and its
/// `INSERT … SELECT` from staging, in the order they began.
async fn swap_statements(database: &DatabaseName) -> Vec<SwapStatement> {
    let client = client_on(database);
    let mut rows: Vec<(i64, String)> = query_log(
        &client,
        OwnQueries::InDatabase(database),
        "toUnixTimestamp64Micro(query_start_time_microseconds), \
         arrayStringConcat(arraySlice(splitByChar(' ', query), 1, 3), ' ')",
        "type = 'QueryFinish' \
         AND (startsWith(query, 'DELETE FROM core_') \
           OR startsWith(query, 'INSERT INTO core_') AND position(query, 'FROM staging_') > 0)",
    )
    .await
    .fetch_all()
    .await
    .expect("reads the query log");
    rows.sort_unstable();
    rows.into_iter()
        .map(|(start_micros, head)| SwapStatement { start_micros, head })
        .collect()
}

// The replay runs on its own task, so a reader can watch it, and the test can hold its map.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the services"]
async fn a_reader_sees_a_replayed_session_whole_and_missing_only_during_its_swap() {
    let r = Arc::new(Replaying::new("swap-read").await);
    let v1: Arc<dyn Harness> = Arc::new(with_turns(1));
    // Several blocks, so the step stages over several reads.
    let old: Vec<String> = (0..40).map(|n| format!("v1:{n:02}")).collect();
    for block in 0..4 {
        let bodies: Vec<String> = (block * 10..block * 10 + 10)
            .map(|n| format!("a:{n:02}:{n:02}"))
            .collect();
        r.insert(&bodies.iter().map(String::as_str).collect::<Vec<_>>())
            .await;
    }
    r.normalize(&v1).await;
    assert_eq!(r.titles("a").await, old);
    let new: Vec<String> = old
        .iter()
        .map(|title| title.replace("v1:", "v2:"))
        .collect();

    // While the step stages, readers keep the old session whole.
    let v2 = with_turns(2);
    let park = Arc::clone(&v2.map_park);
    let v2: Arc<dyn Harness> = Arc::new(v2);
    r.start(&v2).await;
    let (parked, release) = park.arm();
    let (replaying, harness) = (Arc::clone(&r), Arc::clone(&v2));
    let pass = tokio::spawn(async move { runner(&harness).pass(&replaying.stores).await });
    parked.await.expect("the replay maps");
    assert_eq!(
        r.titles("a").await,
        old,
        "the old rows stay while it stages"
    );

    // A reader reads the session over and over, from before the step goes on until after it
    // has read the new session.
    let reading = CancellationToken::new();
    let (latest, mut observed) = watch::channel(Vec::new());
    let reader = tokio::spawn(read_until(Arc::clone(&r), "a", latest, reading.clone()));
    observed
        .wait_for(|titles| *titles == old)
        .await
        .expect("the reader reads the old session");
    release.send(()).expect("the map waits");
    assert_eq!(
        pass.await.expect("the pass runs").expect("replays"),
        Progress::Advanced
    );
    tokio::time::timeout(
        Duration::from_secs(10),
        observed.wait_for(|titles| *titles == new),
    )
    .await
    .expect("the reader reads the new session within the deadline")
    .expect("the reader runs");
    reading.cancel();
    let seen = reader.await.expect("the reader runs");
    assert_eq!(r.titles("a").await, new);

    assert_missing_only_during_swap(&r.database, &seen, &old, &new).await;
}

/// Checks that `seen`, the reads of a session while one step swapped it, each saw `old` whole,
/// `new` whole, or none of it, and none only while `core_session_event`'s swap ran: its delete
/// and its insert back to back, with no other table's statement between them.
async fn assert_missing_only_during_swap(
    database: &DatabaseName,
    seen: &[Observation],
    old: &[String],
    new: &[String],
) {
    // The swap of `core_session_event` ran its delete and its insert back to back, with no other
    // table's statement between them. A transient failure retries both, so the swap runs from
    // the table's first delete to the insert right after its last.
    let statements = swap_statements(database).await;
    let heads: Vec<&str> = statements
        .iter()
        .map(|statement| statement.head.as_str())
        .collect();
    let (delete, insert) = (
        "DELETE FROM core_session_event",
        "INSERT INTO core_session_event",
    );
    let first_delete = heads
        .iter()
        .position(|&head| head == delete)
        .expect("the swap deleted the old rows");
    let last_delete = heads
        .iter()
        .rposition(|&head| head == delete)
        .expect("the swap deleted the old rows");
    let inserted = last_delete + 1;
    assert_eq!(heads.get(inserted), Some(&insert), "{heads:?}");
    assert!(
        heads[first_delete..inserted]
            .iter()
            .all(|&head| head == delete || head == insert),
        "{heads:?}"
    );
    // The query log ends an insert a little before its part is visible, so the swap is bounded
    // by the next table's statement, which no read may overlap while the session is missing.
    let deleted_from = statements[first_delete].start_micros;
    let swapped_by = statements
        .get(inserted + 1)
        .map_or(i64::MAX, |next| next.start_micros);

    // Each read saw the old session whole, the new one whole, or none of it, and none only while
    // that swap ran.
    for Observation { at_micros, titles } in seen {
        if titles.is_empty() {
            assert!(
                (deleted_from..swapped_by).contains(at_micros),
                "missing at {at_micros}, outside the swap {deleted_from}..{swapped_by}"
            );
        } else {
            assert!(titles == old || titles == new, "half swapped: {titles:?}");
        }
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_same_version_replay_keeps_every_row() {
    let r = Replaying::new("same-version").await;
    let v1 = events_harness(1);
    r.insert(&["a:1:first", "a:2:second", "b:1:third"]).await;
    r.normalize(&v1).await;
    let stored = r.events().await;
    let session = EventsHarness::session("a");
    let call = EventId::from_bytes(random().to_be_bytes());
    r.write_call_line(session, call, 1, 1, "").await;

    // Each run stages rows the core table holds already, which the existence check must count
    // as the step's own, and swaps in blocks identical to the last run's. Only a secret purge
    // deletes a session's stored call lines.
    for _ in 0..2 {
        r.stores
            .postgres
            .start_replay(&ReplayTrigger::All)
            .await
            .expect("starts the run");
        r.replay(&runner(&v1)).await;
        assert_eq!(r.events().await, stored);
        assert_eq!(r.call_line_count(session).await, 1);
    }
}

// A transient failure that lands part of a swap's insert, which the store retries within the
// try, isn't reproduced here: the failure below refuses a whole insert and fails the try.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_step_that_fails_mid_swap_retries_without_losing_or_doubling_rows() {
    let r = Replaying::new("swap-retry").await;
    let v1 = events_harness(1);
    // `a`'s end is in `core_session_end`, which swaps beside `core_session_event`.
    r.insert(&["a:1:x", "a:2:y", "a:end:done", "b:1:z"]).await;
    r.normalize(&v1).await;
    assert_eq!(r.ends("a").await, ["v1:done"]);

    // `core_session_event` refuses one of `a`'s new rows, so the swap of the batch of `a` and `b`
    // fails after deleting both sessions' old events. Their tables are no more than the four a
    // swap begins at once, so all begin before the failure, and it returns once the end,
    // whichever order they ran in, has swapped.
    let client = client_on(&r.database);
    client
        .query("ALTER TABLE core_session_event ADD CONSTRAINT refuse CHECK title != 'v2:x'")
        .execute()
        .await
        .expect("adds the constraint");
    let v2 = events_harness(2);
    r.start(&v2).await;
    let failing = runner(&v2);
    loop {
        match failing.pass(&r.stores).await {
            Ok(Progress::Advanced) => {}
            Ok(Progress::Idle | Progress::Behind(_)) => panic!("the swap of `a` fails"),
            Err(error) => {
                assert!(matches!(error, replay::ReplayError::Swap(_)), "{error:?}");
                break;
            }
        }
    }
    assert_eq!(
        r.ends("a").await,
        ["v2:done"],
        "swapped before the failure returned"
    );
    for session in ["a", "b"] {
        assert_eq!(
            r.titles(session).await,
            Vec::<String>::new(),
            "{session} missing until retried"
        );
    }
    assert_eq!(
        r.stores
            .postgres
            .read_replaying_sessions(&EventsHarness::kind())
            .await
            .expect("reads the marks"),
        BTreeSet::new(),
        "the failed batch's steps are all demoted"
    );

    // The run shows when it began failing and why.
    let lag = lag_of(&r.stores, r.tenant).await;
    let run = &lag["replays"][0];
    assert!(run["started_at"].is_string(), "{run}");
    assert_eq!(run["stall"]["kind"], "failing", "{run}");
    assert!(run["stall"]["since"].is_string(), "{run}");
    assert!(
        run["stall"]["reason"]
            .as_str()
            .is_some_and(|error| error.starts_with("cannot swap the step's staged rows in: ")),
        "{run}"
    );

    // Until the retry, neither session is marked, so a live pass writes their new records' rows.
    r.insert(&["a:3:w", "b:2:v"]).await;
    r.normalize(&v2).await;
    assert_eq!(r.titles("a").await, ["v2:w"]);
    assert_eq!(r.titles("b").await, ["v2:v"]);

    // The step's retry stages and swaps again, replacing the end the failed try swapped in. Its
    // end reads apart from that one, which a retry that kept the old end would leave alone.
    client
        .query("ALTER TABLE core_session_event DROP CONSTRAINT refuse")
        .execute()
        .await
        .expect("drops the constraint");
    let retrying: Arc<dyn Harness> = Arc::new(EventsHarness::new(2).with_end_note(" again"));
    r.replay(&runner(&retrying)).await;
    assert_eq!(r.ends("a").await, ["v2:done again"]);
    assert_eq!(r.titles("a").await, ["v2:w", "v2:x", "v2:y"]);
    assert_eq!(r.titles("b").await, ["v2:v", "v2:z"]);
    assert_eq!(r.events().await.len(), 5, "each event once");
    assert_eq!(
        lag_of(&r.stores, r.tenant).await["replays"],
        serde_json::json!([]),
        "the run ended"
    );
}

// The replay runs on its own task, so the test can stop it while its map waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the services"]
async fn a_replayed_session_keeps_its_links_until_its_rows_are_back_and_a_gone_turn_loses_its_batch()
 {
    let r = Arc::new(Replaying::new("relink-retry").await);
    let v1: Arc<dyn Harness> = Arc::new(with_turns(1));
    let linker = turn_linker_id();
    let linking =
        EventsLinking::open(&r.stores, Arc::new(EmptyBatchLinker::turns(linker.clone()))).await;
    r.insert(&["a:t1.1:x", "a:t2.1:gone"]).await;
    r.normalize(&v1).await;
    linking.link(&r.stores).await;
    let (kept, gone) = (
        EventsHarness::turn("a", "t1"),
        EventsHarness::turn("a", "t2"),
    );
    let linked = r.generations(&linker, kept.into()).await;
    assert_eq!(linked.len(), 1, "{linked:?}");
    assert_eq!(r.generations(&linker, gone.into()).await.len(), 1);

    // The new version stops writing `t2`. Its replay of `a` stops while it stages, as a restart
    // stops it.
    let v2 = with_turns(2);
    let park = Arc::clone(&v2.map_park);
    let v2: Arc<dyn Harness> = Arc::new(v2);
    r.start(&v2).await;
    let (parked, release) = park.arm();
    let (replaying, harness) = (Arc::clone(&r), Arc::clone(&v2));
    let first = tokio::spawn(async move { runner(&harness).pass(&replaying.stores).await });
    parked.await.expect("the replay maps");
    first.abort();
    release.send(()).expect("the map waits");
    assert!(first.await.expect_err("the try stops").is_cancelled());

    // Mid-replay, both turns keep their batches, even when both are due: a link pass leaves a
    // session to its replay.
    let due: Vec<Enqueue> = [kept, gone]
        .map(|turn| Enqueue {
            tenant_id: TenantId::from_uuid(r.tenant),
            unit: Unit::Turn {
                session: EventsHarness::session("a"),
                turn,
            },
            seen_at: later(),
            ended: true,
        })
        .into();
    r.stores
        .postgres
        .enqueue(&linker, 1, CursorPass::Live, &due)
        .await
        .expect("enqueues");
    linking.link(&r.stores).await;
    assert_eq!(r.generations(&linker, kept.into()).await, linked);
    assert_eq!(r.generations(&linker, gone.into()).await.len(), 1);

    // The retry's swap leaves no row of `t2`: its batch and its queued entry go, and `t1` links
    // again at a newer generation.
    r.replay(&runner(&v2)).await;
    assert_eq!(r.generations(&linker, gone.into()).await, Vec::<u64>::new());
    linking.link(&r.stores).await;
    let relinked = r.generations(&linker, kept.into()).await;
    assert!(
        relinked.last() > linked.last(),
        "{relinked:?} after {linked:?}"
    );
    assert_eq!(r.generations(&linker, gone.into()).await, Vec::<u64>::new());
}

// The replay runs on its own task, so the test can watch it wait while its map is held.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the services"]
async fn a_replay_rewrites_no_row_until_a_settle_entry_taken_before_its_mark_is_done() {
    let r = Arc::new(Replaying::new("settle-wait").await);
    let v1: Arc<dyn Harness> = Arc::new(with_turns(1));
    r.insert(&["a:t1.1:x"]).await;
    r.normalize(&v1).await;

    // A settle pass is linking an entry of the session, taken before the session's mark.
    let linker = v1.linkers().remove(0);
    let entry = Enqueue {
        tenant_id: TenantId::from_uuid(r.tenant),
        unit: Unit::Session(EventsHarness::session("a")),
        seen_at: link::now(),
        ended: true,
    };
    r.stores
        .postgres
        .enqueue(linker.id(), linker.version(), CursorPass::Live, &[entry])
        .await
        .expect("enqueues");
    let due = r
        .stores
        .postgres
        .due(
            linker.id(),
            linker.version(),
            later(),
            SettleRule::Idle(Duration::ZERO),
            usize::MAX,
            100,
        )
        .await
        .expect("reads the queue");
    let [entry, ..] = due.as_slice() else {
        panic!("an entry of the session");
    };
    let pass = r
        .stores
        .postgres
        .lock_settle_entries(vec![entry.clone()])
        .await
        .expect("locks")
        .expect("no replay marks the session yet");
    let v2 = with_turns(2);
    let park = Arc::clone(&v2.map_park);
    let v2: Arc<dyn Harness> = Arc::new(v2);
    r.start(&v2).await;
    let (mut parked, release) = park.arm();
    let (replaying, harness) = (Arc::clone(&r), Arc::clone(&v2));
    let replay = tokio::spawn(async move { runner(&harness).pass(&replaying.stores).await });
    wait_for_blocked_advisory_lock(&r.stores.postgres).await;
    assert!(
        parked.try_recv().is_err(),
        "the replay maps while a settle pass may still link the session"
    );

    pass.release().await.expect("releases");
    parked.await.expect("the replay maps once the pass is done");
    release.send(()).expect("the map waits");
    replay
        .await
        .expect("the replay runs")
        .expect("the replay passes");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn records_that_name_no_session_replay_at_once_for_a_normalizer_new_to_their_harness() {
    let r = Replaying::new("sessionless-wait").await;
    let v1 = events_harness(1);
    r.insert(&["-:1:q1", "a:1:x"]).await;
    r.normalize(&v1).await;

    // The new version comes with a normalizer of the same stream. It reads the table through the
    // harness's scan, which already stands past the records, so the session and the records that
    // name no session replay at once.
    let v2: Arc<dyn Harness> = Arc::new(Extended::new(
        2,
        || {
            vec![Box::new(SessionEnds::new(
                "test-replay.ends".parse().expect("a valid id"),
                EventsHarness::stream(),
            ))]
        },
        Vec::new,
    ));
    r.start(&v2).await;
    let runner = runner(&v2);
    r.replay(&runner).await;
    assert_eq!(r.titles("a").await, ["v2:x"]);
    assert_eq!(r.accounts().await, ["v2:q1"]);

    // Later passes and replays write them no more.
    r.normalize(&v2).await;
    r.replay(&runner).await;
    assert_eq!(r.accounts().await, ["v2:q1"]);
}

// The replay runs on its own task, so the test can hold the cursors while it stages.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the services"]
async fn records_that_name_no_session_swap_only_while_holding_their_harness_cursors() {
    let r = Arc::new(Replaying::new("sessionless-lock").await);
    let v1 = events_harness(1);
    r.insert(&["-:1:q1"]).await;
    r.normalize(&v1).await;

    // A live pass takes the harness's cursors while the step stages.
    let v2 = Extended::new(2, Vec::new, Vec::new);
    let park = Arc::clone(&v2.map_park);
    let v2: Arc<dyn Harness> = Arc::new(v2);
    r.start(&v2).await;
    let (parked, release) = park.arm();
    let (replaying, harness) = (Arc::clone(&r), Arc::clone(&v2));
    let pass = tokio::spawn(async move { runner(&harness).pass(&replaying.stores).await });
    parked.await.expect("the replay stages");
    let held = r
        .stores
        .postgres
        .lock_cursors(&[logs_scan(&v2)])
        .await
        .expect("locks");
    release.send(()).expect("the map waits");

    // The swap waits for them: the step's lock request blocks, and the old row stays.
    wait_for_blocked_advisory_lock(&r.stores.postgres).await;
    assert_eq!(r.accounts().await, ["v1:q1"]);
    held.release().await.expect("releases");
    assert_eq!(
        pass.await.expect("the pass runs").expect("replays"),
        Progress::Advanced
    );
    assert_eq!(r.accounts().await, ["v2:q1"]);
}

// The replay runs on its own task, so the test can hold a monitor run's lock while it swaps.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the services"]
async fn a_swap_takes_no_row_out_while_a_monitor_run_reads() {
    let r = Arc::new(Replaying::new("swap-monitor-runs").await);
    let v1 = events_harness(1);
    r.insert(&["a:1:x"]).await;
    r.normalize(&v1).await;
    let v2 = events_harness(2);
    r.start(&v2).await;

    // A monitor run reads: the swap's lock request blocks, and the session's old row stays.
    let run = r.stores.postgres.lock_monitor_run().await.expect("locks");
    let (replaying, harness) = (Arc::clone(&r), Arc::clone(&v2));
    let pass = tokio::spawn(async move { runner(&harness).pass(&replaying.stores).await });
    wait_for_blocked_advisory_lock(&r.stores.postgres).await;
    assert_eq!(r.titles("a").await, ["v1:x"]);
    run.release().await.expect("releases");
    assert_eq!(
        pass.await.expect("the pass runs").expect("replays"),
        Progress::Advanced
    );
    assert_eq!(r.titles("a").await, ["v2:x"]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_replay_marked_before_a_plans_failed_try_maps_its_session_out_of_a_shared_chunk() {
    let r = Replaying::new("rerun-shared").await;
    let v1 = events_harness(1);
    r.insert(&["s:1:s1", "b:1:b1", "s:2:s2", "b:2:b2"]).await;

    // The first try runs while `s` is marked: its one chunk lands `b`'s rows alone, under the
    // token the rerun's chunk, which holds `s`'s rows too, takes again.
    r.start_session(&v1, "s").await;
    begin_one(&r.stores.postgres).await.expect("a step");
    let replaying = BTreeSet::from([(TenantId::from_uuid(r.tenant), EventsHarness::session("s"))]);
    r.fail_after_one_chunk(&v1, &replaying).await;

    // The replay waits for the plan's rerun, whose chunk writes nothing under that token, then
    // maps the session.
    r.replay(&runner(&v1)).await;
    r.normalize(&v1).await;
    r.replay(&runner(&v1)).await;
    assert_eq!(r.titles("s").await, ["v1:s1", "v1:s2"]);
    assert_eq!(r.titles("b").await, ["v1:b1", "v1:b2"]);
    assert_eq!(r.events().await.len(), 4, "each event once");
}

// While a live pass's plan stays unfinished, a session's step waits still marked, and the runner
// takes it again before another run's step: the session keeps its rows and counts until the
// step's swap, and each record counts once.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_step_waits_for_a_saved_plan_marked_and_swaps_first_once_it_finishes() {
    let r = Replaying::new("plan-wait-marked").await;
    let v1 = events_harness(1);
    let events = "test-replay.events".to_owned();
    r.insert(&["s:1:s1", "b:1:b1"]).await;
    r.normalize(&v1).await;

    // `s` is marked when a live pass plans its new record and `b`'s, lands its one chunk without
    // `s`'s row, and fails; a run replaying `b` starts behind it.
    r.start_session(&v1, "s").await;
    begin_one(&r.stores.postgres).await.expect("a step");
    r.insert(&["s:2:s2", "b:2:b2"]).await;
    let marked = BTreeSet::from([(TenantId::from_uuid(r.tenant), EventsHarness::session("s"))]);
    r.fail_after_one_chunk(&v1, &marked).await;
    r.start_session(&v1, "b").await;

    // The step waits, still marked, and its run shows why.
    let runner = runner(&v1);
    assert_eq!(
        runner.pass(&r.stores).await.expect("replays"),
        Progress::Idle
    );
    assert_eq!(
        r.stores
            .postgres
            .read_replaying_sessions(&EventsHarness::kind())
            .await
            .expect("reads"),
        marked
    );
    let lag = lag_of(&r.stores, r.tenant).await;
    assert_eq!(lag["replays"][0]["stall"]["kind"], "waiting", "{lag}");

    // The rerun leaves `s` to the step, which swaps before `b`'s step.
    r.normalize(&v1).await;
    assert_eq!(r.titles("s").await, ["v1:s1"]);
    assert_eq!(r.counts_by_normalizer().await, [(events.clone(), 1, 3, 0)]);
    assert_eq!(
        runner.pass(&r.stores).await.expect("replays"),
        Progress::Advanced
    );
    assert_eq!(r.titles("s").await, ["v1:s1", "v1:s2"]);
    assert_eq!(r.counts_by_normalizer().await, [(events.clone(), 1, 4, 0)]);
    r.replay(&runner).await;
    assert_eq!(r.titles("b").await, ["v1:b1", "v1:b2"]);
    assert_eq!(r.counts_by_normalizer().await, [(events, 1, 4, 0)]);
}

// A pass in flight holds its saved plan under its cursor's lock, so the step waits for the lock at
// its mark, as it does for any pass, rather than for a plan a failed pass left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the services"]
async fn a_session_step_waits_out_a_pass_in_flight_without_waiting_for_its_plan() {
    let r = Arc::new(Replaying::new("plan-in-flight").await);
    let v1 = events_harness(1);
    r.insert(&["a:1:x"]).await;
    r.normalize(&v1).await;
    r.insert(&["a:2:y"]).await;
    r.start_session(&v1, "a").await;

    let Stores {
        clickhouse,
        postgres,
    } = &*r.stores;
    let uuid = head(clickhouse, LOGS).await.uuid;
    let plan = plan_cursor(
        postgres,
        logs_scan(&v1),
        uuid,
        block_max(clickhouse, LOGS).await,
    )
    .await;
    let (replaying, harness) = (Arc::clone(&r), Arc::clone(&v1));
    let pass = tokio::spawn(async move { runner(&harness).pass(&replaying.stores).await });
    tokio::time::timeout(
        Duration::from_secs(60),
        wait_for_blocked_advisory_lock(postgres),
    )
    .await
    .expect("the step waits for the pass's lock");
    plan.finish()
        .await
        .expect("finishes")
        .release()
        .await
        .expect("releases");
    assert_eq!(
        pass.await.expect("the pass runs").expect("replays"),
        Progress::Advanced
    );
    assert_eq!(r.titles("a").await, ["v1:x", "v1:y"]);
    assert_eq!(
        lag_of(&r.stores, r.tenant).await["replays"],
        serde_json::json!([])
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_step_maps_nothing_while_a_saved_plan_stays_unfinished() {
    let r = Replaying::new("plan-wait-unstaged").await;
    let v1 = Extended::new(1, Vec::new, Vec::new);
    let park = Arc::clone(&v1.map_park);
    let v1: Arc<dyn Harness> = Arc::new(v1);
    r.insert(&["a:1:x"]).await;
    r.normalize(&v1).await;
    r.start_session(&v1, "a").await;
    r.insert(&["a:2:y"]).await;
    r.save_plan(&v1).await;

    // With its release gone, the park only notes a map and lets it go on.
    let (mut mapped, release) = park.arm();
    drop(release);
    assert_eq!(
        runner(&v1).pass(&r.stores).await.expect("replays"),
        Progress::Idle
    );
    assert!(mapped.try_recv().is_err(), "the step maps nothing");
}

// The replay runs on its own task, so a live pass runs while its map waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the services"]
async fn a_plans_failed_try_between_a_replays_mark_and_its_tail_leaves_its_blocks_to_the_replay() {
    let r = Arc::new(Replaying::new("rerun-tail").await);
    let v1 = Extended::new(1, Vec::new, Vec::new);
    let park = Arc::clone(&v1.map_park);
    let v1: Arc<dyn Harness> = Arc::new(v1);
    r.insert(&["s:1:s1", "b:1:b1"]).await;
    r.normalize(&v1).await;

    // While the replay of `s` maps its records up to its mark, a live pass plans the next block,
    // lands its one chunk without `s`'s rows, and fails.
    r.start_session(&v1, "s").await;
    let (parked, release) = park.arm();
    let (replaying, harness) = (Arc::clone(&r), Arc::clone(&v1));
    let replay = tokio::spawn(async move { replaying.replay(&runner(&harness)).await });
    parked.await.expect("the replay maps");
    r.insert(&["s:2:s2", "b:2:b2"]).await;
    let marked = BTreeSet::from([(TenantId::from_uuid(r.tenant), EventsHarness::session("s"))]);
    r.fail_after_one_chunk(&v1, &marked).await;
    release.send(()).expect("the map waits");
    replay.await.expect("the replay ends");

    // The replay waits for the plan's rerun, whose chunk, under the first try's token, writes
    // nothing, then maps the session, the plan's block included.
    r.normalize(&v1).await;
    r.replay(&runner(&v1)).await;
    assert_eq!(r.titles("s").await, ["v1:s1", "v1:s2"]);
    assert_eq!(r.titles("b").await, ["v1:b1", "v1:b2"]);
    assert_eq!(r.events().await.len(), 4, "each event once");
}

/// Advances the real live cursors to their finite synthetic heads without settling units.
async fn advance_late_span_cursors(linking: &Linking) {
    for cursor in &linking.live {
        let mut idle = false;
        for _ in 0..8 {
            let progress = cursor
                .pass(&linking.stores, &fresh(), &settle_at_once())
                .await
                .expect("advances the real link cursor");
            if progress == Progress::Idle {
                idle = true;
                break;
            }
        }
        assert!(idle, "the finite synthetic cursor reached its head");
    }
}

/// The latest authoritative header of the synthetic turn: generation, count and digest.
async fn late_span_header(linking: &Linking, unit: Unit) -> (u64, u64, String) {
    client_on(linking.stores.clickhouse.database())
        .query(
            "SELECT generation, unit_version, lower(hex(unit_digest)) FROM core_link \
             WHERE tenant_id = {tenant:UUID} AND linker = {linker:String} \
             AND unit = toFixedString(unhex({unit:String}), 16) AND kind = 'batch' \
             ORDER BY linker_version DESC, generation DESC, _block_number DESC LIMIT 1",
        )
        .param("tenant", linking.origin.tenant_id.to_string())
        .param("linker", linking.linker.as_str())
        .param("unit", unit.id().to_string())
        .fetch_one()
        .await
        .expect("reads the authoritative turn header")
}

// A partial turn's empty batch must be invalidated by its later sessionless trace children.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_late_sessionless_codex_trace_child_requeues_its_turn() {
    // The live cursor decodes whole blocks before filtering by owner. Other tests
    // can insert partial calls that have no raw reference.
    let database = DedicatedDatabase::new("codex-trace-late");
    let fixture = prepare_codex_trace_turn(Arc::new(stores_on((*database).clone()).await)).await;
    let first = settle_partial_codex_trace(&fixture).await;
    let complete_digest = append_late_codex_trace_children(&fixture, &first).await;
    let CodexTraceTurn {
        linking,
        linker,
        unit,
        call_id,
    } = fixture;
    linking
        .consumer
        .settle(&linking.stores, &settle_at_once())
        .await
        .expect("settles the complete input");
    let replacement = late_span_header(&linking, unit).await;
    assert!(
        replacement.0 > first.0,
        "the new batch replaces the partial batch"
    );
    assert_eq!((replacement.1, replacement.2), (6, complete_digest));
    let stored: Vec<(String, String)> = client_on(linking.stores.clickhouse.database())
        .query(
            "SELECT lower(hex(child_event_id)), lower(hex(assumeNotNull(parent_event_id))) \
             FROM core_link WHERE tenant_id = {tenant:UUID} AND linker = {linker:String} \
             AND generation = {generation:UInt64} AND kind = 'span_of' ORDER BY child_event_id",
        )
        .param("tenant", linking.origin.tenant_id.to_string())
        .param("linker", linker.id().as_str())
        .param("generation", replacement.0)
        .fetch_all()
        .await
        .expect("reads the actual replacement edges");
    assert_eq!(
        stored,
        (10..=13)
            .map(|index| {
                let child: EventId = EventId::from_bytes([index; 16]);
                (child.to_string(), call_id.to_string())
            })
            .collect::<Vec<_>>()
    );
    assert_eq!(linking.queued().await, 0);
}

// A prompt links on the first pass after its decision, though the live session has records the
// scan hasn't read yet.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_live_codex_sessions_prompt_links_while_its_newer_records_wait() {
    let database = DedicatedDatabase::new("codex-prompt");
    let linker: Arc<dyn Linker> = scry_harness_codex::Codex::default()
        .linkers()
        .into_iter()
        .find(|linker| linker.id().as_str() == "codex.tools.waits")
        .expect("Codex registers its wait linker")
        .into();
    let linking = codex_trace_linking(Arc::new(stores_on((*database).clone()).await), &linker);
    linking.start().await;
    let tenant = linking.origin.tenant_id;
    let hook = |event: &str| {
        format!(
            r#"{{"hook_event_name":"{event}","session_id":"thread-1","turn_id":"turn-1","tool_name":"Bash","tool_input":{{"command":"make"}},"tool_use_id":"exec-1"}}"#
        )
    };
    client_on(&database)
        .query(
            "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes, LogAttributes, Body) \
             SELECT toDateTime64('2026-01-02 03:04:05', 9) + row.1, \
               map('scry.tenant_id', {tenant:String}, 'scry.stream', row.2), row.3, row.4 \
             FROM (SELECT arrayJoin([ \
               (0, 'codex.hook', map('scry.hook_id', 'hook-1'), {starts:String}), \
               (1, 'codex.hook', map('scry.hook_id', 'hook-2'), {asks:String}), \
               (2, 'codex.otel', map('event.name', 'codex.tool_decision', \
                 'event.timestamp', '2026-01-02T03:04:07Z', 'conversation.id', 'thread-1', \
                 'call_id', 'exec-1', 'tool_name', 'exec_command', 'decision', 'approved', \
                 'source', 'User'), '')]) AS row)",
        )
        .param("tenant", tenant.to_string())
        .param("starts", hook("PreToolUse"))
        .param("asks", hook("PermissionRequest"))
        .execute()
        .await
        .expect("inserts the call's records");
    let harness: Arc<dyn Harness> = Arc::new(scry_harness_codex::Codex::default());
    let scan = Scan::for_harness(&harness, &broadcast::channel(64).0, blocks(8))
        .into_iter()
        .find(|scan| *scan.key() == logs_scan(&harness))
        .expect("Codex scans logs");
    assert_eq!(
        scan.pass(&linking.stores, &fresh()).await.expect("scans"),
        Progress::Advanced
    );
    let hooks = "codex.hook".parse().expect("a stream");
    insert_logs(
        &database,
        *tenant.as_uuid(),
        &hooks,
        &[&hook("PostToolUse")],
    )
    .await;

    linking.link(&settle_at_once()).await;
    let edges: Vec<(String, String, String)> = client_on(&database)
        .query(
            "SELECT kind, lower(hex(child_event_id)), lower(hex(assumeNotNull(parent_event_id))) \
             FROM core_link WHERE tenant_id = {tenant:UUID} AND linker = {linker:String} \
             AND kind != 'batch' ORDER BY kind",
        )
        .param("tenant", tenant.to_string())
        .param("linker", linker.id().as_str())
        .fetch_all()
        .await
        .expect("reads the edges");
    let id = |table, parts: &[&str]| {
        let parts: Vec<NativeId> = parts
            .iter()
            .map(|part| part.parse().expect("a native id"))
            .collect();
        let parts: Vec<&NativeId> = parts.iter().collect();
        EventId::derive_in(table, Owner::Harness(&HarnessKind::Codex), &parts).to_string()
    };
    let prompt = id(CoreTable::Wait, &["hook-2"]);
    let end = id(CoreTable::WaitEnd, &["exec-1", "2026-01-02T03:04:07Z"]);
    let call = id(CoreTable::ToolCall, &["exec-1"]);
    assert_eq!(
        edges,
        [
            ("end_of".to_owned(), end, prompt.clone()),
            ("parent_tool_call".to_owned(), prompt, call),
        ]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn codex_tool_and_tier_links_settle_during_continuous_activity() {
    let database = DedicatedDatabase::new("codex-tool-wait-max");
    let stores = Arc::new(stores_on((*database).clone()).await);
    let config = ServerConfig {
        idle: Duration::from_mins(5),
        codex_span_wait_max: Duration::from_mins(1),
        ..ServerConfig::default()
    };
    let tenant_id = site_tenant();
    let [busy, recent, idle, ended, backfill] =
        [1, 2, 3, 4, 5].map(|n| Unit::Session(SessionId::from_bytes([n; 16])));
    let now = link::now();
    let entry = |unit, minutes| Enqueue {
        tenant_id,
        unit,
        seen_at: now - TimeDelta::minutes(minutes),
        ended: unit == ended,
    };
    for id in [
        "codex.tools.inner_commands",
        "codex.tools.waits",
        scry_schema::CODEX_TIER_LINKER,
    ] {
        let linker = scry_harness_codex::Codex::default()
            .linkers()
            .into_iter()
            .find(|linker| linker.id().as_str() == id)
            .expect("Codex registers the linker");
        let consumer = Arc::new(LinkConsumer::Linker {
            linker: linker.into(),
            owner: ExtId::from(&HarnessKind::Codex),
        });

        // Both active sessions get another row now. Only the first has waited 30 minutes.
        for (pass, entries) in [
            (CursorPass::Live, vec![entry(busy, 30), entry(recent, 29)]),
            (CursorPass::Live, vec![entry(busy, 0), entry(recent, 0)]),
            (CursorPass::Live, vec![entry(idle, 5), entry(ended, 0)]),
            (CursorPass::Backfill, vec![entry(backfill, 0)]),
        ] {
            stores
                .postgres
                .enqueue(consumer.id(), consumer.version(), pass, &entries)
                .await
                .expect("enqueues");
        }
        consumer.settle(&stores, &config).await.expect("settles");
        let queued = queue(&stores.postgres, consumer.id(), consumer.version()).await;
        assert_eq!(queued.len(), 1, "{id}");
        assert_eq!(queued[0].unit(), recent, "{id}");
    }
}

// A turn whose trace keeps receiving spans relinks once it has waited the longest wait, however
// fresh its newest sighting. Its own database, so no other test's turns settle with it.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_turn_whose_trace_keeps_receiving_spans_relinks_by_its_longest_wait() {
    let database = DedicatedDatabase::new("codex-trace-wait-max");
    let linker = codex_span_linker();
    let linking = codex_trace_linking(Arc::new(stores_on((*database).clone()).await), &linker);
    linking.start().await;
    let trace: TraceId = "00000000000000000000000000000001".parse().expect("a trace");
    let waiting = (SessionId::from_bytes([1; 16]), TurnId::from_bytes([11; 16]));
    let busy = (SessionId::from_bytes([2; 16]), TurnId::from_bytes([12; 16]));
    let [waiting_turn, busy_turn] =
        [waiting, busy].map(|(session, turn)| Unit::Turn { session, turn });

    // The waiting turn was first queued 20 minutes ago; a span of each turn in their shared trace
    // arrives now, so the waiting turn's newest sighting is fresh.
    let first_queued = Enqueue {
        tenant_id: linking.origin.tenant_id,
        unit: waiting_turn,
        seen_at: crate::link::now() - chrono::TimeDelta::minutes(20),
        ended: false,
    };
    linking
        .stores
        .postgres
        .enqueue(
            linker.id(),
            linker.version(),
            CursorPass::Live,
            &[first_queued],
        )
        .await
        .expect("enqueues");
    linking
        .write(vec![
            codex_trace_row(&linking.origin, 10, &trace, Some(waiting)),
            codex_trace_row(&linking.origin, 11, &trace, Some(busy)),
        ])
        .await;
    advance_late_span_cursors(&linking).await;

    let config = |wait_max| ServerConfig {
        idle: Duration::from_mins(10),
        codex_span_wait_max: wait_max,
        ..ServerConfig::default()
    };
    for (wait_max, expected) in [
        (Duration::from_hours(1), vec![waiting_turn, busy_turn]),
        (Duration::from_mins(15), vec![busy_turn]),
    ] {
        linking
            .consumer
            .settle(&linking.stores, &config(wait_max))
            .await
            .expect("settles");
        let queued: Vec<Unit> = queue(&linking.stores.postgres, linker.id(), linker.version())
            .await
            .into_iter()
            .map(|entry| entry.unit())
            .collect();
        assert_eq!(queued, expected, "with a longest wait of {wait_max:?}");
    }
}

/// One synthetic turn, with the actual rule and stores used by both arrival phases.
struct CodexTraceTurn {
    linking: Linking,
    linker: Arc<dyn Linker>,
    unit: Unit,
    call_id: EventId,
}

/// The original native call, end and two turn-bearing seeds, before settlement.
async fn prepare_codex_trace_turn(stores: Arc<Stores>) -> CodexTraceTurn {
    let linker = codex_span_linker();
    let linking = codex_trace_linking(stores, &linker);
    linking.start().await;
    let session = SessionId::from_bytes([1; 16]);
    let turn = TurnId::from_bytes([2; 16]);
    let unit = Unit::Turn { session, turn };
    let call_id = EventId::from_bytes([3; 16]);
    let rows = partial_codex_trace_rows(&linking, session, turn, call_id);
    linking.write(rows).await;
    CodexTraceTurn {
        linking,
        linker,
        unit,
        call_id,
    }
}

/// The unchanged native records and turn-bearing span seeds.
fn partial_codex_trace_rows(
    linking: &Linking,
    session: SessionId,
    turn: TurnId,
    call_id: EventId,
) -> Vec<CoreRow> {
    use scry_schema::{CodexSpanKind, StepStatus, TokenBuckets, TokenCheck, TurnEndRow};
    let mut call = linking.origin.llm_call(
        call_id,
        session,
        None,
        TokenBuckets {
            output: Some(7),
            ..TokenBuckets::default()
        },
    );
    let CoreRow::LlmCall(row) = &mut call else {
        unreachable!("the constructor returns a call");
    };
    row.step.turn_id = Some(turn);
    row.source_offset = Some(1);
    let end = CoreRow::TurnEnd(Box::new(TurnEndRow {
        header: linking.origin.header(EventId::from_bytes([4; 16])),
        session_id: session,
        turn_id: Some(turn),
        end_time: linking.origin.ts,
        status: StepStatus::Ok,
        claude_code_fast_mode_state: None,
        codex_ttft_ms: None,
    }));
    let span = |index, kind, parent, session_id, turn_id, check| {
        late_codex_span(
            &linking.origin,
            index,
            kind,
            parent,
            session_id,
            turn_id,
            check,
        )
    };
    vec![
        call,
        end,
        span(
            10,
            CodexSpanKind::TryRunSamplingRequest,
            None,
            None,
            Some(turn),
            TokenCheck::default(),
        ),
        span(
            11,
            CodexSpanKind::Sampling,
            Some(10),
            Some(session),
            Some(turn),
            TokenCheck::default(),
        ),
    ]
}

/// A span with the original identities, timing, parent and optional native coordinates.
fn late_codex_span(
    origin: &RowOrigin,
    index: u8,
    kind: scry_schema::CodexSpanKind,
    parent: Option<u8>,
    session_id: Option<SessionId>,
    turn_id: Option<TurnId>,
    check: scry_schema::TokenCheck,
) -> CoreRow {
    use scry_schema::{CodexLlmCallSpanRow, SpanId};
    let mut header = origin.header(EventId::from_bytes([index; 16]));
    header.stream = "codex.otel".parse().expect("a valid stream");
    CoreRow::CodexLlmCallSpan(Box::new(CodexLlmCallSpanRow {
        header,
        session_id,
        turn_id,
        kind,
        trace_id: "00000000000000000000000000000001".parse().expect("a trace"),
        span_id: format!("{index:016x}").parse::<SpanId>().expect("a span"),
        parent_span_id: parent.map(|id| format!("{id:016x}").parse().expect("a span")),
        start_time: origin.ts + TimeDelta::seconds(i64::from(index)),
        end_time: origin.ts + TimeDelta::seconds(i64::from(index) + 1),
        check,
    }))
}

/// Runs and checks the original partial settlement before the children arrive.
async fn settle_partial_codex_trace(fixture: &CodexTraceTurn) -> (u64, u64, String) {
    use scry_schema::UnitDigest;
    let CodexTraceTurn {
        linking,
        linker,
        unit,
        call_id: _,
    } = fixture;
    let unit = *unit;
    advance_late_span_cursors(linking).await;
    assert_eq!(linking.queued().await, 1, "the seed rows queue this turn");
    linking
        .consumer
        .settle(&linking.stores, &settle_at_once())
        .await
        .expect("settles the partial input");
    assert_eq!(linking.queued().await, 0, "the first batch is settled");
    let partial = linking
        .stores
        .clickhouse
        .read_unit(linking.origin.tenant_id, unit, linker.reads())
        .await
        .expect("reads the partial stored input");
    assert_eq!(partial.len(), 4);
    assert_eq!(
        linker.link(&LinkInput {
            unit,
            rows: &partial,
            related: &[],
            raw: scry_pipeline::RawLines::Read(&[]),
        }),
        [] as [Link; 0]
    );
    let first = late_span_header(linking, unit).await;
    assert_eq!(
        (first.1, first.2.clone()),
        (4, UnitDigest::of(&partial).to_string())
    );
    let empty: u64 = client_on(linking.stores.clickhouse.database())
        .query(
            "SELECT count() FROM core_link WHERE tenant_id = {tenant:UUID} \
             AND linker = {linker:String} AND generation = {generation:UInt64} AND kind != 'batch'",
        )
        .param("tenant", linking.origin.tenant_id.to_string())
        .param("linker", linker.id().as_str())
        .param("generation", first.0)
        .fetch_one()
        .await
        .expect("reads the initial batch entries");
    assert_eq!(empty, 0, "the actual consumer published an empty batch");
    first
}

/// Publishes the unchanged late children and requires their dependent turn to be queued.
async fn append_late_codex_trace_children(
    fixture: &CodexTraceTurn,
    first: &(u64, u64, String),
) -> String {
    use scry_schema::{CodexSpanKind, EdgeKind, TokenCheck, UnitDigest};
    let CodexTraceTurn {
        linking,
        linker,
        unit,
        call_id,
    } = fixture;
    let unit = *unit;
    let call_id = *call_id;
    let span = |index, kind, parent, session_id, turn_id, check| {
        late_codex_span(
            &linking.origin,
            index,
            kind,
            parent,
            session_id,
            turn_id,
            check,
        )
    };
    linking
        .write(vec![
            span(
                12,
                CodexSpanKind::ReceivingStream,
                Some(10),
                None,
                None,
                TokenCheck::default(),
            ),
            span(
                13,
                CodexSpanKind::HandleResponsesUsage,
                Some(12),
                None,
                None,
                TokenCheck {
                    output: Some(7),
                    ..TokenCheck::default()
                },
            ),
        ])
        .await;
    let complete = linking
        .stores
        .clickhouse
        .read_unit(linking.origin.tenant_id, unit, linker.reads())
        .await
        .expect("reads all connected trace children");
    assert_eq!(complete.len(), 6);
    let expected: Vec<Link> = (10..=13)
        .map(|index| Link::Edge {
            kind: EdgeKind::SpanOf,
            child: EventId::from_bytes([index; 16]),
            parent: call_id,
        })
        .collect();
    let actual = linker.link(&LinkInput {
        unit,
        rows: &complete,
        related: &[],
        raw: scry_pipeline::RawLines::Read(&[]),
    });
    assert_eq!(
        actual, expected,
        "the complete stored input associates through actual SpanOf"
    );
    let complete_digest = UnitDigest::of(&complete).to_string();
    assert_ne!(complete_digest, first.2);
    advance_late_span_cursors(linking).await;
    let queued: Vec<Unit> = queue(&linking.stores.postgres, linker.id(), linker.version())
        .await
        .into_iter()
        .map(|entry| entry.unit())
        .collect();
    let _before_settle = late_span_header(linking, unit).await;
    assert_eq!(
        queued,
        [unit],
        "late sessionless trace children must requeue their dependent turn"
    );
    complete_digest
}

/// The actual Codex span rule supplied through the harness's public interface.
fn codex_span_linker() -> Arc<dyn Linker> {
    scry_harness_codex::Codex::default()
        .linkers()
        .into_iter()
        .find(|linker| linker.id().as_str() == scry_schema::CODEX_SPAN_LINKER)
        .expect("Codex registers its span rule")
        .into()
}

/// A real Codex consumer on isolated stores, before its cursors are opened.
fn codex_trace_linking(stores: Arc<Stores>, linker: &Arc<dyn Linker>) -> Linking {
    let consumer = Arc::new(LinkConsumer::Linker {
        linker: Arc::clone(linker),
        owner: ExtId::from(&HarnessKind::Codex),
    });
    Linking {
        stores,
        origin: RowOrigin {
            tenant_id: TenantId::from_uuid(Uuid::from_u128(random())),
            harness: HarnessKind::Codex,
            ts: later(),
        },
        linker: linker.id().clone(),
        live: LinkCursor::for_consumer(&consumer)
            .filter(|cursor| cursor.key().pass() == CursorPass::Live)
            .collect(),
        consumer,
    }
}

/// A canonical sampling seed, or a sessionless receiving child, in one synthetic trace.
fn codex_trace_row(
    origin: &RowOrigin,
    index: u8,
    trace: &TraceId,
    coordinates: Option<(SessionId, TurnId)>,
) -> CoreRow {
    let mut header = origin.header(EventId::from_bytes([index; 16]));
    header.stream = format!("{}.otel", origin.harness)
        .parse()
        .expect("a stream");
    CoreRow::CodexLlmCallSpan(Box::new(scry_schema::CodexLlmCallSpanRow {
        header,
        session_id: coordinates.map(|(session, _)| session),
        turn_id: coordinates.map(|(_, turn)| turn),
        kind: if coordinates.is_some() {
            scry_schema::CodexSpanKind::Sampling
        } else {
            scry_schema::CodexSpanKind::ReceivingStream
        },
        trace_id: trace.clone(),
        span_id: format!("{index:016x}").parse().expect("a span"),
        parent_span_id: Some("000000000000000a".parse().expect("a span")),
        start_time: origin.ts,
        end_time: origin.ts + TimeDelta::seconds(1),
        check: scry_schema::TokenCheck::default(),
    }))
}

#[tokio::test]
#[ignore = "needs the services"]
async fn codex_trace_invalidation_queues_only_actual_owned_turns_in_the_tenant() {
    let database = DedicatedDatabase::new("codex-trace-turns");
    let linking = codex_trace_linking(
        Arc::new(stores_on((*database).clone()).await),
        &codex_span_linker(),
    );
    linking.start().await;
    let shared: TraceId = "00000000000000000000000000000001".parse().expect("a trace");
    let unrelated: TraceId = "00000000000000000000000000000002".parse().expect("a trace");
    let unknown: TraceId = "00000000000000000000000000000003".parse().expect("a trace");
    let coordinates = |index| {
        (
            SessionId::from_bytes([index; 16]),
            TurnId::from_bytes([index + 10; 16]),
        )
    };
    let first = coordinates(1);
    let second = coordinates(2);
    let other_tenant = RowOrigin {
        tenant_id: TenantId::from_uuid(Uuid::from_u128(random())),
        harness: HarnessKind::Codex,
        ts: later(),
    };
    let foreign = RowOrigin {
        tenant_id: linking.origin.tenant_id,
        harness: "other-harness".parse().expect("a harness"),
        ts: later(),
    };
    let mut turn_without_session =
        codex_trace_row(&linking.origin, 15, &shared, Some(coordinates(6)));
    let CoreRow::CodexLlmCallSpan(span) = &mut turn_without_session else {
        unreachable!("a span constructor")
    };
    span.session_id = None;
    linking
        .write(vec![
            codex_trace_row(&linking.origin, 10, &shared, Some(first)),
            codex_trace_row(&linking.origin, 11, &shared, Some(second)),
            codex_trace_row(&other_tenant, 12, &shared, Some(coordinates(3))),
            codex_trace_row(&linking.origin, 13, &unrelated, Some(coordinates(4))),
            codex_trace_row(&foreign, 14, &shared, Some(coordinates(5))),
            turn_without_session,
        ])
        .await;
    linking.link(&settle_at_once()).await;
    assert_eq!(linking.queued().await, 0);

    // Foreign and unknown arrivals must not guess a known owned turn.
    check_unowned_and_unknown_codex_spans(&linking, &foreign, &shared, &unknown).await;

    // Native coordinates must also invalidate the other turn sharing this trace.
    check_native_codex_trace_arrival(&linking, &shared, first, second).await;

    // Duplicate and sessionless arrivals must retain the same complete set of actual pairs.
    linking
        .write(vec![
            codex_trace_row(&linking.origin, 22, &shared, Some(first)),
            codex_trace_row(&linking.origin, 23, &shared, None),
        ])
        .await;
    advance_late_span_cursors(&linking).await;
    let expected: BTreeSet<Unit> = [first, second]
        .into_iter()
        .map(|(session, turn)| Unit::Turn { session, turn })
        .collect();
    let queued = linking.fetch_queued_entries().await;
    assert_eq!(
        queued.len(),
        2,
        "duplicate traces queue each actual pair once"
    );
    assert!(
        queued
            .iter()
            .all(|entry| entry.tenant_id() == linking.origin.tenant_id)
    );
    assert_eq!(
        queued.iter().map(QueueEntry::unit).collect::<BTreeSet<_>>(),
        expected
    );
    let read = linking
        .stores
        .clickhouse
        .read_codex_trace_turns(
            linking.origin.tenant_id,
            &ExtId::from(&HarnessKind::Codex),
            [&shared, &shared],
        )
        .await
        .expect("reads deduplicated actual pairs");
    assert_eq!(
        read.into_iter().collect::<BTreeSet<_>>(),
        expected,
        "no other tenant, owner, trace, partial pair or Cartesian pairing"
    );
    linking
        .consumer
        .settle(&linking.stores, &settle_at_once())
        .await
        .expect("settles both actual turns");
    assert_eq!(linking.queued().await, 0);

    // A later native seed must include its already-stored child.
    let (session, turn) = coordinates(7);
    check_codex_child_before_seed(&linking, &unknown, session, turn).await;
}

/// An owned native-only arrival must discover the other actual turn in its shared trace.
async fn check_native_codex_trace_arrival(
    linking: &Linking,
    shared: &TraceId,
    first: (SessionId, TurnId),
    second: (SessionId, TurnId),
) {
    linking
        .write(vec![codex_trace_row(
            &linking.origin,
            25,
            shared,
            Some(first),
        )])
        .await;
    advance_late_span_cursors(linking).await;
    let expected: BTreeSet<Unit> = [first, second]
        .into_iter()
        .map(|(session, turn)| Unit::Turn { session, turn })
        .collect();
    let queued = linking.fetch_queued_entries().await;
    assert_eq!(
        queued.len(),
        2,
        "native-only arrivals invalidate both actual turns"
    );
    assert!(
        queued
            .iter()
            .all(|entry| entry.tenant_id() == linking.origin.tenant_id)
    );
    assert_eq!(
        queued.iter().map(QueueEntry::unit).collect::<BTreeSet<_>>(),
        expected
    );
    linking
        .consumer
        .settle(&linking.stores, &settle_at_once())
        .await
        .expect("settles the native-only arrival");
    assert_eq!(
        linking.queued().await,
        0,
        "the native-only phase is settled before mixed arrivals"
    );
}

/// Neither an unowned arrival nor a trace without known native coordinates guesses a unit.
async fn check_unowned_and_unknown_codex_spans(
    linking: &Linking,
    foreign: &RowOrigin,
    shared: &TraceId,
    unknown: &TraceId,
) {
    linking
        .write(vec![codex_trace_row(foreign, 20, shared, None)])
        .await;
    advance_late_span_cursors(linking).await;
    assert_eq!(
        linking.queued().await,
        0,
        "an unowned arriving span invalidates nothing"
    );
    linking
        .write(vec![codex_trace_row(&linking.origin, 21, unknown, None)])
        .await;
    advance_late_span_cursors(linking).await;
    assert_eq!(
        linking.queued().await,
        0,
        "an unknown trace guesses no turn"
    );
}

/// A later native seed discovers the already-stored child through the unchanged unit reader.
async fn check_codex_child_before_seed(
    linking: &Linking,
    unknown: &TraceId,
    session: SessionId,
    turn: TurnId,
) {
    linking
        .write(vec![codex_trace_row(
            &linking.origin,
            24,
            unknown,
            Some((session, turn)),
        )])
        .await;
    advance_late_span_cursors(linking).await;
    let queued = linking.fetch_queued_entries().await;
    assert_eq!(queued.len(), 1);
    assert_eq!(
        queued[0].unit(),
        Unit::Turn { session, turn },
        "the later native seed queues its turn normally"
    );
    let rows = linking
        .stores
        .clickhouse
        .read_unit(
            linking.origin.tenant_id,
            Unit::Turn { session, turn },
            &[CoreTable::CodexLlmCallSpan],
        )
        .await
        .expect("reads the earlier child with its later seed");
    assert_eq!(rows.len(), 2);
}

/// Simulates version 1 by omitting the trace invalidation introduced at version 2.
struct CodexSpanVersionOne(Arc<dyn Linker>);

impl Linker for CodexSpanVersionOne {
    fn id(&self) -> &LinkerId {
        self.0.id()
    }
    fn version(&self) -> u32 {
        1
    }
    fn unit(&self) -> UnitKind {
        self.0.unit()
    }
    fn reads(&self) -> &[CoreTable] {
        self.0.reads()
    }
    fn related(&self) -> Related {
        Related::Nothing
    }
    fn link(&self, input: &LinkInput<'_>) -> Vec<Link> {
        self.0.link(input)
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn codex_trace_invalidation_backfill_replaces_a_stranded_version_one_batch() {
    let database = DedicatedDatabase::new("codex-trace-version");
    let stores = Arc::new(stores_on((*database).clone()).await);
    let current = codex_span_linker();
    assert_eq!(current.version(), 4);
    let old_rule: Arc<dyn Linker> = Arc::new(CodexSpanVersionOne(Arc::clone(&current)));
    let old = codex_trace_linking(Arc::clone(&stores), &old_rule);
    old.start().await;
    let trace: TraceId = "00000000000000000000000000000001".parse().expect("a trace");
    let session = SessionId::from_bytes([1; 16]);
    let turn = TurnId::from_bytes([2; 16]);
    let unit = Unit::Turn { session, turn };
    // Version one first settles an empty batch from only its turn-bearing seeds.
    settle_version_one_codex_seeds(&old, &trace, session, turn).await;
    let client = client_on(&database);
    let header_sql = "SELECT linker_version, generation, unit_version, lower(hex(unit_digest)) FROM core_link WHERE tenant_id = {tenant:UUID} AND linker = 'codex.span' AND unit = toFixedString(unhex({unit:String}), 16) AND kind = 'batch' ORDER BY linker_version DESC, generation DESC, _block_number DESC LIMIT 1";
    let header = || {
        client
            .query(header_sql)
            .param("tenant", old.origin.tenant_id.to_string())
            .param("unit", turn.to_string())
    };
    let first: (u32, u64, u64, String) = header().fetch_one().await.expect("reads version one");
    assert_eq!((first.0, first.2), (1, 2));
    // Sessionless children leave version one's partial batch stranded.
    let mut usage = codex_trace_row(&old.origin, 13, &trace, None);
    let CoreRow::CodexLlmCallSpan(span) = &mut usage else {
        unreachable!("a span constructor")
    };
    span.kind = scry_schema::CodexSpanKind::HandleResponsesUsage;
    span.parent_span_id = Some("000000000000000c".parse().expect("the receiving span"));
    old.write(vec![codex_trace_row(&old.origin, 12, &trace, None), usage])
        .await;
    advance_late_span_cursors(&old).await;
    assert_eq!(
        old.queued().await,
        0,
        "version one strands the partial batch"
    );
    assert_eq!(
        header()
            .fetch_one::<(u32, u64, u64, String)>()
            .await
            .expect("reads the stranded header"),
        first
    );

    // New-version startup keeps old links visible until backfill publishes a replacement.
    let mut new = codex_trace_linking(Arc::clone(&stores), &current);
    new.origin.tenant_id = old.origin.tenant_id;
    new.start().await;
    assert_eq!(
        header()
            .fetch_one::<(u32, u64, u64, String)>()
            .await
            .expect("reads the visible old batch"),
        first,
        "startup preserves older links until replacement"
    );
    advance_late_span_cursors(&new).await;
    assert_eq!(
        new.queued().await,
        0,
        "the new live cursors start at the current head"
    );
    // The version-keyed historical cursors must revisit the stranded input.
    advance_codex_span_backfill(&new, &stores).await;
    assert_eq!(
        new.queued().await,
        1,
        "the current backfill finds the stranded turn"
    );
    new.consumer
        .settle(&stores, &settle_at_once())
        .await
        .expect("settles the current backfill");
    let complete = stores
        .clickhouse
        .read_unit(old.origin.tenant_id, unit, &[CoreTable::CodexLlmCallSpan])
        .await
        .expect("reads the complete canonical trace");
    assert_eq!(complete.len(), 4);
    let replacement: (u32, u64, u64, String) =
        header().fetch_one().await.expect("reads the replacement");
    assert_eq!(
        (replacement.0, replacement.2, replacement.3.clone()),
        (
            current.version(),
            4,
            scry_schema::UnitDigest::of(&complete).to_string()
        )
    );
    assert!(replacement.1 > first.1);
    let marks: u64 = client
        .query("SELECT count() FROM core_link WHERE tenant_id = {tenant:UUID} AND linker = 'codex.span' AND linker_version = {version:UInt32} AND generation = {generation:UInt64} AND kind = 'flagged_span'")
        .param("tenant", old.origin.tenant_id.to_string())
        .param("version", current.version())
        .param("generation", replacement.1)
        .fetch_one()
        .await
        .expect("reads the complete try's mark");
    assert_eq!(
        marks, 1,
        "a complete usage try with no call is flagged by actual SpanOf"
    );
    assert_eq!(new.queued().await, 0);
}

/// Advances the version-keyed historical cursors over the same finite synthetic heads.
async fn advance_codex_span_backfill(new: &Linking, stores: &Stores) {
    for cursor in LinkCursor::for_consumer(&new.consumer)
        .filter(|cursor| cursor.key().pass() == CursorPass::Backfill)
    {
        for _ in 0..8 {
            if cursor
                .pass(stores, &fresh(), &settle_at_once())
                .await
                .expect("advances the current backfill")
                == Progress::Idle
            {
                break;
            }
        }
    }
}

/// Settles version one's original partial trace through its actual consumer.
async fn settle_version_one_codex_seeds(
    old: &Linking,
    trace: &TraceId,
    session: SessionId,
    turn: TurnId,
) {
    let mut root = codex_trace_row(&old.origin, 10, trace, Some((session, turn)));
    let CoreRow::CodexLlmCallSpan(span) = &mut root else {
        unreachable!("a span constructor")
    };
    span.kind = scry_schema::CodexSpanKind::TryRunSamplingRequest;
    span.session_id = None;
    span.parent_span_id = None;
    old.write(vec![
        root,
        codex_trace_row(&old.origin, 11, trace, Some((session, turn))),
    ])
    .await;
    old.link(&settle_at_once()).await;
    assert_eq!(old.queued().await, 0);
}

/// A linking loop of the Claude Code harness's run-hash linker alone on `stores`, its cursors
/// opened, writing rows of `tenant`.
async fn run_hash_linking_on(stores: Arc<Stores>, tenant: TenantId) -> Linking {
    let linker: Arc<dyn Linker> = scry_harness_claude_code::ClaudeCode::default()
        .linkers()
        .into_iter()
        .find(|linker| linker.id().as_str() == scry_schema::CLAUDE_CODE_RUN_HASH_LINKER)
        .expect("the Claude Code harness registers its run-hash linker")
        .into();
    let consumer = Arc::new(LinkConsumer::Linker {
        linker: Arc::clone(&linker),
        owner: ExtId::from(&HarnessKind::ClaudeCode),
    });
    let linking = Linking {
        stores,
        origin: RowOrigin {
            tenant_id: tenant,
            harness: HarnessKind::ClaudeCode,
            ts: later(),
        },
        linker: linker.id().clone(),
        live: LinkCursor::for_consumer(&consumer)
            .filter(|cursor| cursor.key().pass() == CursorPass::Live)
            .collect(),
        consumer,
    };
    linking.start().await;
    linking
}

/// Each of `lines`' byte offset in its file: each starts where the one before ends, after its
/// newline.
fn line_offsets<'l>(lines: impl IntoIterator<Item = &'l str>) -> Vec<u64> {
    lines
        .into_iter()
        .scan(0, |next, line| {
            let offset = *next;
            *next += u64::try_from(line.len()).expect("a short line") + 1;
            Some(offset)
        })
        .collect()
}

/// The message row of a transcript line at `offset` in `session`'s file: of `role`, in `turn`,
/// under `header` and `native_id`.
pub(crate) fn transcript_message(
    header: scry_schema::RowHeader,
    session: SessionId,
    turn: Option<TurnId>,
    role: scry_schema::MessageRole,
    native_id: &str,
    offset: u64,
) -> scry_schema::MessageRow {
    scry_schema::MessageRow {
        header,
        session_id: session,
        turn_id: turn,
        native_id: native_id.parse().expect("a valid native id"),
        parent_event_id: None,
        role,
        is_injected: None,
        claude_code_is_sidechain: None,
        claude_code_is_api_error: None,
        claude_code_agent_id: None,
        source_offset: Some(offset),
        llm_call_id: None,
        withheld: None,
    }
}

/// Deletes the message row `id` of `linking`'s tenant in `database`, so its line keeps only its
/// raw record.
async fn delete_message_row(linking: &Linking, database: &DatabaseName, id: EventId) {
    client_on(database)
        .query(
            "DELETE FROM core_message WHERE tenant_id = {tenant:UUID} \
             AND event_id = toFixedString(unhex({id:String}), 16)",
        )
        .param("tenant", linking.origin.tenant_id.to_string())
        .param("id", id.to_string())
        .execute()
        .await
        .expect("deletes the line's message row");
}

/// One transcript line a test writes.
struct TranscriptLine {
    /// The line's text.
    body: String,
    /// Its message's role.
    role: scry_schema::MessageRole,
    /// Its message's turn.
    turn: TurnId,
}

/// Writes one transcript file of session 1 in `database` ([`write_file`]).
async fn write_transcript(
    linking: &Linking,
    database: &DatabaseName,
    lines: &[TranscriptLine],
) -> Vec<EventId> {
    write_file(
        linking,
        database,
        SessionId::from_bytes([1; 16]),
        10,
        lines,
        in_read_order,
    )
    .await
}

/// Each line read a second after the one before, as the agent reads a file in order.
fn in_read_order(index: usize) -> i64 {
    i64::try_from(index).expect("a small index")
}

/// [`in_read_order`], but the third line read 100 seconds before the first, as after a clock set
/// back mid-file.
fn third_read_stepped_back(index: usize) -> i64 {
    if index == 2 {
        -100
    } else {
        in_read_order(index)
    }
}

/// Writes the transcript file of `session` in `database`: each of `lines` in the raw table, as
/// the agent sends a file line, at its byte offset and read `read_second(index)` seconds after a
/// fixed time, and a message row of its role and turn whose `raw_ref` names it, with ids from
/// `first_id` up. Returns the messages' `event_id`s, in line order.
async fn write_file(
    linking: &Linking,
    database: &DatabaseName,
    session: SessionId,
    first_id: u8,
    lines: &[TranscriptLine],
    read_second: fn(usize) -> i64,
) -> Vec<EventId> {
    let path = format!("/transcripts/{session}.jsonl");
    let path_of = |_| path.clone();
    write_renamed_file(
        linking,
        database,
        session,
        first_id,
        lines,
        read_second,
        &path_of,
    )
    .await
}

/// [`write_file`], each line under the path `path_of(index)`, as the agent sends the lines of a
/// file renamed while it was written: a renamed file keeps its offsets.
async fn write_renamed_file(
    linking: &Linking,
    database: &DatabaseName,
    session: SessionId,
    first_id: u8,
    lines: &[TranscriptLine],
    read_second: fn(usize) -> i64,
    path_of: &(dyn Fn(usize) -> String + Sync),
) -> Vec<EventId> {
    let tenant = linking.origin.tenant_id;
    let stream: StreamName = "claude-code.transcript".parse().expect("a valid stream");
    let paths: Vec<String> = (0..lines.len()).map(path_of).collect();
    let client = client_on(database);
    let offsets = line_offsets(lines.iter().map(|line| line.body.as_str()));
    // One insert a line, so each lands in a block of its own, as lines the agent sends over time.
    for (index, TranscriptLine { body, .. }) in lines.iter().enumerate() {
        client
            .query(
                "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes, LogAttributes, Body) \
                 SELECT toDateTime64('2026-01-02 03:04:05', 9) + toIntervalSecond({second:Int64}), \
                   map('scry.tenant_id', {tenant:String}, 'scry.stream', {stream:String}), \
                   map('scry.file', {file:String}, 'scry.offset', {offset:String}), {body:String}",
            )
            .param("second", read_second(index))
            .param("tenant", tenant.to_string())
            .param("stream", stream.as_str())
            .param("file", &paths[index])
            .param("offset", offsets[index].to_string())
            .param("body", body)
            .execute()
            .await
            .expect("inserts a line of the file");
    }
    let positions: Vec<(u64, u64)> = client
        .query(
            "SELECT _block_number, _block_offset FROM raw_otel_logs \
             WHERE tenant_id = {tenant:UUID} AND LogAttributes['scry.file'] IN {files:Array(String)} \
             ORDER BY toUInt64(LogAttributes['scry.offset'])",
        )
        .param("tenant", tenant.to_string())
        .param("files", &paths)
        .fetch_all()
        .await
        .expect("reads the lines' positions");
    assert_eq!(positions.len(), lines.len());

    let ids: Vec<EventId> = (first_id..)
        .take(lines.len())
        .map(|byte| EventId::from_bytes([byte; 16]))
        .collect();
    let messages = (0..)
        .zip(lines.iter().zip(positions))
        .map(
            |(index, (TranscriptLine { role, turn, .. }, (block, offset)))| {
                let mut header = linking.origin.header(ids[index]);
                header.raw_ref = RawRef {
                    table: RawTable::Logs,
                    block,
                    offset,
                };
                CoreRow::Message(Box::new(transcript_message(
                    header,
                    session,
                    Some(*turn),
                    *role,
                    &format!("line-{first_id}-{index}"),
                    offsets[index],
                )))
            },
        )
        .collect();
    linking.write(messages).await;
    ids
}

// A settled Claude Code turn's run hashes land in `core_link`, read from its lines' raw records:
// the second turn's prompt continues the user run its previous turn ended on, past a notice, so
// the loop reads those messages before it and their lines too.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_settled_turns_run_hashes_land_in_core_link() {
    use scry_schema::MessageRole::{Assistant, System, User};

    // A database of its own: the loop's cursor reads every message row of the table, and other
    // tests insert some with no raw line.
    let database = DedicatedDatabase::new("run-hash");
    let linking = run_hash_linking_on(
        Arc::new(stores_on((*database).clone()).await),
        TenantId::from_uuid(Uuid::from_u128(random())),
    )
    .await;
    let (first, second) = (TurnId::from_bytes([2; 16]), TurnId::from_bytes([3; 16]));
    let tool_use = r#"{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"ls"}}"#;
    let tool_result = r#"[{"type":"tool_result","tool_use_id":"toolu_1","content":"ok"}]"#;
    let lines = [
        TranscriptLine {
            body: r#"{"type":"user","uuid":"u-1","message":{"role":"user","content":"List the files."}}"#
                .to_owned(),
            role: User,
            turn: first,
        },
        TranscriptLine {
            body: format!(
                r#"{{"type":"assistant","uuid":"a-1","message":{{"id":"msg_1","role":"assistant","content":[{tool_use}]}}}}"#
            ),
            role: Assistant,
            turn: first,
        },
        TranscriptLine {
            body: format!(
                r#"{{"type":"user","uuid":"u-2","message":{{"role":"user","content":{tool_result}}}}}"#
            ),
            role: User,
            turn: first,
        },
        TranscriptLine {
            body: r#"{"type":"system","subtype":"informational","uuid":"n-1","content":"Git Bash wasn't found."}"#
                .to_owned(),
            role: System,
            turn: first,
        },
        TranscriptLine {
            body: r#"{"type":"user","uuid":"u-3","message":{"role":"user","content":"Now count them."}}"#
                .to_owned(),
            role: User,
            turn: second,
        },
        TranscriptLine {
            body: r#"{"type":"assistant","uuid":"a-2","message":{"id":"msg_2","role":"assistant","content":[{"type":"text","text":"Two."}]}}"#
                .to_owned(),
            role: Assistant,
            turn: second,
        },
    ];
    let ids = write_transcript(&linking, &database, &lines).await;
    linking.link(&settle_at_once()).await;
    assert_eq!(linking.queued().await, 0, "both turns settle");

    // Claude Code's run hashes of the lines, by line: the notice gets none.
    let stored = run_hashes(&linking, &database).await;
    let expected = [
        (
            0,
            "62e5312077f4c64760d3c7afd3b26ace3677b69ec00b4f685b568be79f085e9e",
        ),
        (
            1,
            "4c7ecb204f8d053a946aed7bccfe98389f11c499c52067ecfcea2978cb085ab7",
        ),
        (
            2,
            "f81e7fa93f18d4eab2bca9a9dd2dc95a15aeb7b6c33de2930e5e07df32b0c919",
        ),
        // The tool result's run, continued by the prompt.
        (
            4,
            "053dcfe7d16da820b2b9b2ced51000f8d83b325548a5ae4ba0481a2414ce002c",
        ),
        (
            5,
            "520a3352f420ef2ad34820415823d0d145320c4c7597658f5e5c0a7f8b4c07ea",
        ),
    ]
    .map(|(line, hash)| (ids[line].to_string(), hash.to_owned()));
    assert_eq!(stored, expected);
}

// A transcript renamed twice while a turn was written, as when its project's folder moves: the
// agent tracks the file by inode, so its lines keep their offsets under each new path. The second
// turn's lines span three paths, the middle one holding none of its first or last records, and a
// line that writes no message sits on each side of the middle path. Each turn links, and gets the
// hashes and run starts of the same lines under one path.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_turn_of_a_file_renamed_mid_turn_links_as_under_one_path() {
    use scry_schema::MessageRole::{Assistant, System, User};

    let (first, second) = (TurnId::from_bytes([2; 16]), TurnId::from_bytes([3; 16]));
    let line = |body: &str, role, turn| TranscriptLine {
        body: body.to_owned(),
        role,
        turn,
    };
    let lines = [
        line(
            r#"{"type":"user","uuid":"u-1","message":{"role":"user","content":"Go."}}"#,
            User,
            first,
        ),
        line(
            r#"{"type":"assistant","uuid":"a-1","message":{"id":"msg_1","role":"assistant","content":[{"type":"text","text":"On it."}]}}"#,
            Assistant,
            first,
        ),
        line(
            r#"{"type":"system","subtype":"informational","uuid":"n-0","content":"Moved."}"#,
            System,
            first,
        ),
        line(
            r#"{"type":"system","subtype":"informational","uuid":"n-1","content":"A notice."}"#,
            System,
            first,
        ),
        line(
            r#"{"type":"user","uuid":"u-3","message":{"role":"user","content":"Now count them."}}"#,
            User,
            second,
        ),
        line(
            r#"{"type":"user","uuid":"u-x","message":{"role":"user","content":"Wait."}}"#,
            User,
            second,
        ),
        line(
            r#"{"type":"user","uuid":"u-4","message":{"role":"user","content":"And list them."}}"#,
            User,
            second,
        ),
        line(
            r#"{"type":"assistant","uuid":"a-2","message":{"id":"msg_2","role":"assistant","content":[{"type":"text","text":"Two."}]}}"#,
            Assistant,
            second,
        ),
    ];
    // The lines with no message, the first and the last under the middle path: a missed notice
    // breaks the range's bytes, and a missed prompt the run hashes of the prompt after it.
    let unrowed = [2, 5];
    let one_path: fn(usize) -> String = |_| "/old/transcript.jsonl".to_owned();
    let renamed: fn(usize) -> String = |index| match index {
        0..=1 => "/old/transcript.jsonl".to_owned(),
        2..=5 => "/moved/transcript.jsonl".to_owned(),
        _ => "/moved-again/transcript.jsonl".to_owned(),
    };

    let mut linked = Vec::new();
    for path_of in [one_path, renamed] {
        let database = DedicatedDatabase::new("run-hash-renamed");
        let linking = run_hash_linking_on(
            Arc::new(stores_on((*database).clone()).await),
            TenantId::from_uuid(Uuid::from_u128(random())),
        )
        .await;
        let ids = write_renamed_file(
            &linking,
            &database,
            SessionId::from_bytes([1; 16]),
            10,
            &lines,
            in_read_order,
            &path_of,
        )
        .await;
        for line in unrowed {
            delete_message_row(&linking, &database, ids[line]).await;
        }
        linking.enqueue(&settle_at_once()).await;
        let entries = queue(&linking.stores.postgres, &linking.linker, 1).await;
        assert_eq!(entries.len(), 2, "both turns are queued");
        for entry in entries {
            LinkConsumer::link_unit(
                &*run_hash_linker(&linking),
                &linking.stores,
                entry,
                ReadBounds::LOOP,
            )
            .await
            .expect("the turn links");
        }
        linked.push((
            run_hashes(&linking, &database).await,
            run_hash_batch(&linking, &database, first).await,
            run_hash_batch(&linking, &database, second).await,
        ));
    }
    let [under_one_path, under_three] = <[_; 2]>::try_from(linked).expect("two runs");
    // The prompt after the line with no message continues its run, so it gets no hash.
    assert_eq!(under_one_path.0.len(), 4, "a hash on lines 0, 1, 4 and 7");
    assert_eq!(under_three, under_one_path);
}

/// The newest batch's links of `turn`'s unit for the run-hash linker, as (`kind`, child).
async fn run_hash_batch(
    linking: &Linking,
    database: &DatabaseName,
    turn: TurnId,
) -> Vec<(String, String)> {
    client_on(database)
        .query(
            "SELECT kind, lower(hex(child_event_id)) AS child FROM core_link \
             WHERE tenant_id = {tenant:UUID} AND linker = {linker:String} \
               AND unit = toFixedString(unhex({unit:String}), 16) AND kind != 'batch' \
               AND (generation, _block_number) = (SELECT max((generation, _block_number)) \
                 FROM core_link WHERE tenant_id = {tenant:UUID} AND linker = {linker:String} \
                   AND unit = toFixedString(unhex({unit:String}), 16) AND kind = 'batch') \
             ORDER BY kind, child",
        )
        .param("tenant", linking.origin.tenant_id.to_string())
        .param("linker", linking.linker.as_str())
        .param("unit", turn.to_string())
        .fetch_all()
        .await
        .expect("reads the batch's links")
}

/// The run-hash linker `linking` links with.
fn run_hash_linker(linking: &Linking) -> Arc<dyn Linker> {
    let LinkConsumer::Linker { linker, .. } = &*linking.consumer else {
        unreachable!("a linker's consumer");
    };
    Arc::clone(linker)
}

/// Two turns of session 1: the second's context holds the first's assistant line, a user line
/// and a notice.
fn two_turns() -> [TranscriptLine; 6] {
    use scry_schema::MessageRole::{Assistant, System, User};

    let (first, second) = (TurnId::from_bytes([2; 16]), TurnId::from_bytes([3; 16]));
    let line = |body: &str, role, turn| TranscriptLine {
        body: body.to_owned(),
        role,
        turn,
    };
    [
        line(
            r#"{"type":"user","uuid":"u-1","message":{"role":"user","content":"Go."}}"#,
            User,
            first,
        ),
        line(
            r#"{"type":"assistant","uuid":"a-1","message":{"id":"msg_1","role":"assistant","content":[{"type":"text","text":"On it."}]}}"#,
            Assistant,
            first,
        ),
        line(
            r#"{"type":"user","uuid":"u-2","message":{"role":"user","content":"More."}}"#,
            User,
            first,
        ),
        line(
            r#"{"type":"system","subtype":"informational","uuid":"n-1","content":"A notice."}"#,
            System,
            first,
        ),
        line(
            r#"{"type":"user","uuid":"u-3","message":{"role":"user","content":"Now count them."}}"#,
            User,
            second,
        ),
        line(
            r#"{"type":"assistant","uuid":"a-2","message":{"id":"msg_2","role":"assistant","content":[{"type":"text","text":"Two."}]}}"#,
            Assistant,
            second,
        ),
    ]
}

/// [`two_turns`] written for a tenant of its own ([`two_written_turns`]).
struct WrittenTurns {
    /// The tenant's run-hash linking.
    linking: Linking,
    /// The messages' ids, in line order.
    ids: Vec<EventId>,
    /// The second turn's queued entry.
    entry: QueueEntry,
}

/// A run-hash linking of a tenant of its own on `database`, with [`two_turns`] written, each line
/// read `read_second(index)` seconds after a fixed time.
async fn two_written_turns(
    database: &DedicatedDatabase,
    read_second: fn(usize) -> i64,
) -> WrittenTurns {
    let linking = run_hash_linking_on(
        Arc::new(stores_on((**database).clone()).await),
        TenantId::from_uuid(Uuid::from_u128(random())),
    )
    .await;
    let ids = write_file(
        &linking,
        database,
        SessionId::from_bytes([1; 16]),
        10,
        &two_turns(),
        read_second,
    )
    .await;
    linking.enqueue(&settle_at_once()).await;
    let unit = Unit::Turn {
        session: SessionId::from_bytes([1; 16]),
        turn: TurnId::from_bytes([3; 16]),
    };
    let entry = queue(&linking.stores.postgres, &linking.linker, 1)
        .await
        .into_iter()
        .find(|entry| entry.unit() == unit)
        .expect("the second turn is queued");
    WrittenTurns {
        linking,
        ids,
        entry,
    }
}

// A turn whose context passes its cap, or whose lines pass their bytes, gets a `run_hash_bound`
// mark on each line that would have had a hash and no hash at all.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_turn_past_the_read_bounds_is_marked_and_gets_no_hash() {
    let database = DedicatedDatabase::new("run-hash-bound");
    let second = TurnId::from_bytes([3; 16]);
    // Its context's three messages pass a cap of two; its lines span blocks, so a byte cap of one
    // counts.
    let cases = [
        (
            ReadBounds {
                messages_max: 2,
                ..ReadBounds::LOOP
            },
            "run_hash_bound",
        ),
        (
            ReadBounds {
                raw_bytes_max: 1,
                ..ReadBounds::LOOP
            },
            "run_hash_bound",
        ),
        (ReadBounds::LOOP, "run_hash"),
    ];
    for (bounds, kind) in cases {
        let WrittenTurns {
            linking,
            ids,
            entry,
        } = two_written_turns(&database, in_read_order).await;
        LinkConsumer::link_unit(&*run_hash_linker(&linking), &linking.stores, entry, bounds)
            .await
            .expect("links the turn");
        let links: Vec<(String, String)> = run_hash_batch(&linking, &database, second)
            .await
            .into_iter()
            .filter(|(link, _)| link != "run_start")
            .collect();
        let expected = [&ids[4], &ids[5]].map(|id| (kind.to_owned(), id.to_string()));
        let mut expected = expected.to_vec();
        expected.sort();
        assert_eq!(links, expected, "{bounds:?}");
    }
}

// A linker that names no raw stream still learns that its context passed its cap: its raw lines
// read as over bound, never as an empty read beside an empty context.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_linker_without_raw_lines_gets_an_over_cap_context_as_over_bound() {
    /// A turn linker that reads the messages since the last assistant line and no raw line, and
    /// records whether its raw lines read as over bound.
    struct ContextOnly {
        id: LinkerId,
        over_bound: std::sync::Mutex<Option<bool>>,
    }
    impl Linker for ContextOnly {
        fn id(&self) -> &LinkerId {
            &self.id
        }
        fn version(&self) -> u32 {
            1
        }
        fn unit(&self) -> UnitKind {
            UnitKind::Turn
        }
        fn reads(&self) -> &[CoreTable] {
            &[CoreTable::Message]
        }
        fn related(&self) -> Related {
            Related::MessagesSinceLastAssistant
        }
        fn link(&self, input: &LinkInput<'_>) -> Vec<Link> {
            *self.over_bound.lock().expect("an unpoisoned lock") =
                Some(matches!(input.raw, RawLines::OverBound));
            Vec::new()
        }
    }

    let database = DedicatedDatabase::new("context-only");
    let WrittenTurns { linking, entry, .. } = two_written_turns(&database, in_read_order).await;
    let linker = ContextOnly {
        id: "test.context-only".parse().expect("a valid linker id"),
        over_bound: std::sync::Mutex::new(None),
    };
    let bounds = ReadBounds {
        messages_max: 2,
        ..ReadBounds::LOOP
    };
    LinkConsumer::link_unit(&linker, &linking.stores, entry, bounds)
        .await
        .expect("links the turn");
    assert_eq!(
        *linker.over_bound.lock().expect("an unpoisoned lock"),
        Some(true)
    );
}

// Linking a turn in every session is a turn linker's choice: a session linker that answers yes
// reads its session's rows and queues its own session as one that answers no, though its Codex
// trace's spans name another session.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_linkers_answer_on_linking_turns_in_every_session_changes_nothing() {
    /// A session linker of a Codex trace's spans that records the sessions its rows name.
    struct EverySessionAnswer {
        id: LinkerId,
        answer: bool,
        row_sessions: std::sync::Mutex<BTreeSet<SessionId>>,
    }
    impl Linker for EverySessionAnswer {
        fn id(&self) -> &LinkerId {
            &self.id
        }
        fn version(&self) -> u32 {
            1
        }
        fn unit(&self) -> UnitKind {
            UnitKind::Session
        }
        fn reads(&self) -> &[CoreTable] {
            &[CoreTable::CodexLlmCallSpan]
        }
        fn related(&self) -> Related {
            Related::Nothing
        }
        fn links_turn_in_every_session(&self) -> bool {
            self.answer
        }
        fn link(&self, input: &LinkInput<'_>) -> Vec<Link> {
            *self.row_sessions.lock().expect("an unpoisoned lock") =
                input.rows.iter().filter_map(CoreRow::session_id).collect();
            Vec::new()
        }
    }

    let database = DedicatedDatabase::new("every-session-answer");
    let stores = Arc::new(stores_on((*database).clone()).await);
    let trace: TraceId = "00000000000000000000000000000002".parse().expect("a trace");
    let (own, other) = (
        SessionId::from_bytes([1; 16]),
        SessionId::from_bytes([2; 16]),
    );
    let turn = TurnId::from_bytes([3; 16]);
    for answer in [false, true] {
        let linker = EverySessionAnswer {
            id: format!("test.t{}", hex()).parse().expect("valid id"),
            answer,
            row_sessions: std::sync::Mutex::new(BTreeSet::new()),
        };
        let linking = codex_trace_linking(Arc::clone(&stores), &codex_span_linker());
        let tenant = linking.origin.tenant_id;
        linking
            .write(vec![
                codex_trace_row(&linking.origin, 1, &trace, Some((own, turn))),
                codex_trace_row(&linking.origin, 2, &trace, Some((other, turn))),
            ])
            .await;
        let unit = Unit::Session(own);
        let entry = Enqueue {
            tenant_id: tenant,
            unit,
            seen_at: crate::link::now(),
            ended: false,
        };
        stores
            .postgres
            .enqueue(&linker.id, 1, CursorPass::Live, &[entry])
            .await
            .expect("enqueues");
        let entry = queue(&stores.postgres, &linker.id, 1)
            .await
            .into_iter()
            .find(|entry| entry.tenant_id() == tenant && entry.unit() == unit)
            .expect("the session is queued");
        LinkConsumer::link_unit(&linker, &stores, entry, ReadBounds::LOOP)
            .await
            .expect("links the session");
        assert_eq!(
            *linker.row_sessions.lock().expect("an unpoisoned lock"),
            BTreeSet::from([own, other]),
            "answering {answer}, it reads its trace's spans in both sessions"
        );
        assert_eq!(
            queued_steps(&stores.postgres, tenant).await,
            [unit],
            "answering {answer}, it queues only its own session"
        );
    }
}

// A message of a turn whose `raw_ref` names a line the raw table doesn't hold fails its unit,
// rather than link around the gap.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_turn_with_a_missing_raw_line_fails() {
    let database = DedicatedDatabase::new("run-hash-missing");
    let WrittenTurns { linking, entry, .. } = two_written_turns(&database, in_read_order).await;
    let mut header = linking.origin.header(EventId::from_bytes([90; 16]));
    let missing = RawRef {
        table: RawTable::Logs,
        block: 1 << 40,
        offset: 0,
    };
    header.raw_ref = missing;
    linking
        .write(vec![CoreRow::Message(Box::new(transcript_message(
            header,
            SessionId::from_bytes([1; 16]),
            Some(TurnId::from_bytes([3; 16])),
            scry_schema::MessageRole::User,
            "line-missing",
            550,
        )))])
        .await;
    let failed = LinkConsumer::link_unit(
        &*run_hash_linker(&linking),
        &linking.stores,
        entry,
        ReadBounds::LOOP,
    )
    .await;
    assert!(
        matches!(failed, Err(LinkUnitError::MissingRawLine { raw_ref }) if raw_ref == missing),
        "{failed:?}"
    );
}

// A line captured twice whose message row names the later record links as if it named the first.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_turn_whose_row_names_a_later_copy_of_its_line_links() {
    let database = DedicatedDatabase::new("run-hash-later-copy");
    let WrittenTurns {
        linking,
        ids,
        entry,
    } = two_written_turns(&database, in_read_order).await;
    let turn = TurnId::from_bytes([3; 16]);
    let lines = two_turns();
    let prompt = &lines[4];
    let client = client_on(&database);
    client
        .query(
            "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes, LogAttributes, Body) \
             SELECT Timestamp + toIntervalSecond(10), ResourceAttributes, LogAttributes, Body \
             FROM raw_otel_logs WHERE Body = {body:String}",
        )
        .param("body", &prompt.body)
        .execute()
        .await
        .expect("captures the line again");
    let (block, offset) = client
        .query(
            "SELECT _block_number, _block_offset FROM raw_otel_logs WHERE Body = {body:String} \
             ORDER BY _block_number DESC LIMIT 1",
        )
        .param("body", &prompt.body)
        .fetch_one::<(u64, u64)>()
        .await
        .expect("reads the copy's position");
    delete_message_row(&linking, &database, ids[4]).await;
    let mut header = linking.origin.header(ids[4]);
    header.raw_ref = RawRef {
        table: RawTable::Logs,
        block,
        offset,
    };
    let at = line_offsets(lines.iter().map(|line| line.body.as_str()))[4];
    linking
        .write(vec![CoreRow::Message(Box::new(transcript_message(
            header,
            SessionId::from_bytes([1; 16]),
            Some(turn),
            prompt.role,
            "line-again",
            at,
        )))])
        .await;
    LinkConsumer::link_unit(
        &*run_hash_linker(&linking),
        &linking.stores,
        entry,
        ReadBounds::LOOP,
    )
    .await
    .expect("links the turn");
    let hashed: Vec<String> = run_hash_batch(&linking, &database, turn)
        .await
        .into_iter()
        .filter_map(|(kind, child)| (kind == "run_hash").then_some(child))
        .collect();
    assert_eq!(hashed, [ids[4].to_string(), ids[5].to_string()]);
}

// A read time that steps back mid-file, as a clock set back does, leaves a line outside its
// range's read-time window, which takes its read times from the range's end records, its first
// own message's and its session row's alone. Whether the line keeps its message row or only its
// raw line, which only the window's check of the range's bytes sees, the loop reads the range
// again by its blocks alone and marks why, and the run hashes are those of the file read in order.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_read_time_stepping_back_mid_file_costs_a_read_never_a_line() {
    for keeps_row in [false, true] {
        let mut runs = Vec::new();
        for (name, read_second) in [
            ("in-order", in_read_order as fn(usize) -> i64),
            ("stepped-back", third_read_stepped_back),
        ] {
            let row = if keeps_row { "row" } else { "no-row" };
            let database = DedicatedDatabase::new(&format!("run-hash-{name}-{row}"));
            let linking = run_hash_linking_on(
                Arc::new(stores_on((*database).clone()).await),
                TenantId::from_uuid(Uuid::from_u128(random())),
            )
            .await;
            let ids = write_file(
                &linking,
                &database,
                SessionId::from_bytes([1; 16]),
                10,
                &two_turns(),
                read_second,
            )
            .await;
            // The first turn's second user line, the stepped one, which no end record is.
            if !keeps_row {
                delete_message_row(&linking, &database, ids[2]).await;
            }
            linking.link(&settle_at_once()).await;
            assert_eq!(linking.queued().await, 0, "both turns settle");
            let second = run_hash_batch(&linking, &database, TurnId::from_bytes([3; 16])).await;
            runs.push((ids, run_hashes(&linking, &database).await, second));
        }
        let [
            (ids, in_order_hashes, in_order),
            (_, stepped_hashes, stepped),
        ] = <[_; 2]>::try_from(runs).expect("two runs");
        assert_eq!(
            stepped_hashes, in_order_hashes,
            "the stepped line's run is whole, keeps_row {keeps_row}"
        );
        assert!(
            in_order
                .iter()
                .all(|(kind, _)| !kind.starts_with("raw_lines_")),
            "{in_order:?}"
        );
        let mark = ("raw_lines_not_contiguous".to_owned(), ids[4].to_string());
        let mut expected = in_order;
        expected.push(mark);
        expected.sort();
        assert_eq!(stepped, expected, "keeps_row {keeps_row}");
    }
}

// A window that fails its check costs a second read, never the bound: the range read again by
// its blocks alone gets the whole raw-byte budget, not what the window's read left of it.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_failed_window_leaves_the_second_read_the_whole_budget() {
    let database = DedicatedDatabase::new("run-hash-budget");
    let second = TurnId::from_bytes([3; 16]);
    // A budget of the range's bytes reads it; one byte less is over the bound.
    let read: fn(&[EventId]) -> Vec<(&str, EventId)> = |ids| {
        vec![
            ("raw_lines_not_contiguous", ids[4]),
            ("run_hash", ids[5]),
            ("run_start", ids[5]),
        ]
    };
    let over_bound: fn(&[EventId]) -> Vec<(&str, EventId)> =
        |ids| vec![("run_hash_bound", ids[4]), ("run_hash_bound", ids[5])];
    for (bytes_short, links) in [(0, read), (1, over_bound)] {
        let WrittenTurns {
            linking,
            ids,
            entry,
        } = two_written_turns(&database, third_read_stepped_back).await;
        // The stepped line keeps only its raw line, so only the window's check sees it missing.
        delete_message_row(&linking, &database, ids[2]).await;
        let bounds = ReadBounds {
            raw_bytes_max: range_bytes(&linking, &database).await - bytes_short,
            ..ReadBounds::LOOP
        };
        LinkConsumer::link_unit(&*run_hash_linker(&linking), &linking.stores, entry, bounds)
            .await
            .expect("links the turn");
        let mut expected: Vec<(String, String)> = links(&ids)
            .into_iter()
            .map(|(kind, id)| (kind.to_owned(), id.to_string()))
            .collect();
        expected.sort();
        assert_eq!(
            run_hash_batch(&linking, &database, second).await,
            expected,
            "{bounds:?}"
        );
    }
}

/// The bytes the second turn of [`two_turns`] in `linking`'s tenant streams when its range, from
/// the first turn's assistant line through its own last line, is read whole by its blocks.
async fn range_bytes(linking: &Linking, database: &DatabaseName) -> usize {
    let lines: Vec<(u64, u64)> = client_on(database)
        .query(
            "SELECT _block_number, toUInt64(LogAttributes['scry.offset']) AS offset \
             FROM raw_otel_logs WHERE tenant_id = {tenant:UUID} ORDER BY offset",
        )
        .param("tenant", linking.origin.tenant_id.to_string())
        .fetch_all()
        .await
        .expect("reads the lines' positions");
    let stream: StreamName = "claude-code.transcript".parse().expect("a valid stream");
    let file: scry_schema::HostPath =
        format!("/transcripts/{}.jsonl", SessionId::from_bytes([1; 16]))
            .parse()
            .expect("a valid path");
    linking
        .stores
        .clickhouse
        .read_raw_file_range(
            linking.origin.tenant_id,
            &scry_store::FileRange {
                stream: &stream,
                paths: std::slice::from_ref(&file),
                offsets: lines[1].1..=lines[5].1,
            },
            &scry_store::ReadTimes::Any,
            BlockRange::new(lines[1].0, lines[5].0).expect("a block range"),
            usize::MAX,
        )
        .await
        .expect("reads the range")
        .expect("no bound")
        .streamed_bytes
}

// A file that opens with a line no message comes from, read in an earlier block and pass than its
// first message. The first turn's range starts at the file's start; the read reaches the line
// only when the session row's record names it, as a fork's first copied line does, and else
// starts at the first line it holds, since the lines before it write no row the reader could
// show. A tail hash is a content hash, so a line the read misses can only leave a run's hash
// unmatched:
// - a compaction the session row names: Claude Code skips the prompt's run, and so does the link;
// - one nothing names: the prompt's run gets the hash of its own content, the blob Claude Code
//   sent for it;
// - a skipped kind, which changes no run: the hashes are Claude Code's;
// - a user line with no row: the prompt's run gets the hash of the prompt alone, never Claude
//   Code's hash of both lines, so a request that names it reads it unresolved.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_file_opening_with_a_line_no_message_comes_from_is_read_from_its_start() {
    use scry_schema::MessageRole::{Assistant, System, User};

    // Claude Code's hashes of the prompt's run alone and of the answer.
    const PROMPT: &str = "62e5312077f4c64760d3c7afd3b26ace3677b69ec00b4f685b568be79f085e9e";
    const ANSWER: &str = "4c7ecb204f8d053a946aed7bccfe98389f11c499c52067ecfcea2978cb085ab7";
    let database = DedicatedDatabase::new("run-hash-file-start");
    let session = SessionId::from_bytes([1; 16]);
    let turn = TurnId::from_bytes([2; 16]);
    let compaction =
        r#"{"type":"system","subtype":"compact_boundary","uuid":"c-1","content":"Compacted."}"#;
    let snapshot = r#"{"type":"file-history-snapshot","messageId":"m-0","snapshot":{}}"#;
    let user = r#"{"type":"user","message":{"role":"user","content":"Earlier."}}"#;
    let cases = [
        (
            "a compaction the session row names",
            compaction,
            true,
            false,
        ),
        ("a compaction nothing names", compaction, false, true),
        ("a skipped kind", snapshot, false, true),
        ("a user line with no row", user, false, true),
    ];
    for (case, opening, has_session_row, prompt_hashed) in cases {
        let linking = run_hash_linking_on(
            Arc::new(stores_on((*database).clone()).await),
            TenantId::from_uuid(Uuid::from_u128(random())),
        )
        .await;
        let lines = [
            TranscriptLine {
                body: opening.to_owned(),
                role: System,
                turn,
            },
            TranscriptLine {
                body: r#"{"type":"user","uuid":"u-1","message":{"role":"user","content":"List the files."}}"#
                    .to_owned(),
                role: User,
                turn,
            },
            TranscriptLine {
                body: r#"{"type":"assistant","uuid":"a-1","message":{"id":"msg_1","role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"ls"}}]}}"#
                    .to_owned(),
                role: Assistant,
                turn,
            },
        ];
        let ids = write_file(&linking, &database, session, 10, &lines, in_read_order).await;
        delete_message_row(&linking, &database, ids[0]).await;
        if has_session_row {
            name_the_opening_line_in_the_session_row(&linking, &database, session).await;
        }
        linking.link(&settle_at_once()).await;
        assert_eq!(linking.queued().await, 0, "{case}: the turn settles");

        let hashed: &[(usize, &str)] = if prompt_hashed {
            &[(1, PROMPT), (2, ANSWER)]
        } else {
            &[(2, ANSWER)]
        };
        let mut expected: Vec<(String, String)> = hashed
            .iter()
            .flat_map(|&(line, _)| {
                ["run_hash", "run_start"].map(|kind| (kind.to_owned(), ids[line].to_string()))
            })
            .collect();
        expected.sort();
        assert_eq!(
            run_hash_batch(&linking, &database, turn).await,
            expected,
            "{case}: no mark, and these lines hashed"
        );
        let hashes: Vec<(String, String)> = hashed
            .iter()
            .map(|&(line, hash)| (ids[line].to_string(), hash.to_owned()))
            .collect();
        assert_eq!(run_hashes(&linking, &database).await, hashes, "{case}");
    }
}

// A range from the file's start whose window fails its check is read again by its blocks alone,
// which miss the file's opening line, read in an earlier block. The second read's lines stand
// from the first it holds, as the window's would, since the line it misses writes no row: the
// prompt and the answer get Claude Code's hashes, a snapshot between them leaving the prompt's
// run open.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_range_from_the_files_start_read_again_keeps_its_lines_without_the_opening_one() {
    use scry_schema::MessageRole::{Assistant, System, User};

    // Claude Code's hashes of the prompt's run alone and of the answer.
    const PROMPT: &str = "62e5312077f4c64760d3c7afd3b26ace3677b69ec00b4f685b568be79f085e9e";
    const ANSWER: &str = "4c7ecb204f8d053a946aed7bccfe98389f11c499c52067ecfcea2978cb085ab7";
    let database = DedicatedDatabase::new("run-hash-file-start-again");
    let linking = run_hash_linking_on(
        Arc::new(stores_on((*database).clone()).await),
        TenantId::from_uuid(Uuid::from_u128(random())),
    )
    .await;
    let turn = TurnId::from_bytes([2; 16]);
    let line = |body: &str, role| TranscriptLine {
        body: body.to_owned(),
        role,
        turn,
    };
    let lines = [
        line(
            r#"{"type":"file-history-snapshot","messageId":"m-0","snapshot":{}}"#,
            System,
        ),
        line(
            r#"{"type":"user","uuid":"u-1","message":{"role":"user","content":"List the files."}}"#,
            User,
        ),
        // Read before the rest, so outside the window, which then fails its check.
        line(
            r#"{"type":"file-history-snapshot","messageId":"m-1","snapshot":{}}"#,
            System,
        ),
        line(
            r#"{"type":"assistant","uuid":"a-1","message":{"id":"msg_1","role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"ls"}}]}}"#,
            Assistant,
        ),
    ];
    let session = SessionId::from_bytes([1; 16]);
    let ids = write_file(
        &linking,
        &database,
        session,
        10,
        &lines,
        third_read_stepped_back,
    )
    .await;
    for id in [ids[0], ids[2]] {
        delete_message_row(&linking, &database, id).await;
    }
    linking.link(&settle_at_once()).await;
    assert_eq!(linking.queued().await, 0, "the turn settles");

    let mut expected: Vec<(String, String)> = [
        ("raw_lines_not_contiguous", ids[1]),
        ("run_hash", ids[1]),
        ("run_hash", ids[3]),
        ("run_start", ids[1]),
        ("run_start", ids[3]),
    ]
    .map(|(kind, id)| (kind.to_owned(), id.to_string()))
    .to_vec();
    expected.sort();
    assert_eq!(run_hash_batch(&linking, &database, turn).await, expected);
    assert_eq!(
        run_hashes(&linking, &database).await,
        [(ids[1], PROMPT), (ids[3], ANSWER)].map(|(id, hash)| (id.to_string(), hash.to_owned()))
    );
}

/// Writes `session`'s row with its raw record the tenant's line at offset 0, as a fork's row names
/// its first copied line.
async fn name_the_opening_line_in_the_session_row(
    linking: &Linking,
    database: &DatabaseName,
    session: SessionId,
) {
    let (block, offset): (u64, u64) = client_on(database)
        .query(
            "SELECT _block_number, _block_offset FROM raw_otel_logs \
             WHERE tenant_id = {tenant:UUID} AND LogAttributes['scry.offset'] = '0'",
        )
        .param("tenant", linking.origin.tenant_id.to_string())
        .fetch_one()
        .await
        .expect("reads the first line's position");
    let CoreRow::Session(mut row) = linking.origin.session(session, None) else {
        unreachable!("a session");
    };
    row.header.raw_ref = RawRef {
        table: RawTable::Logs,
        block,
        offset,
    };
    linking.write(vec![CoreRow::Session(row)]).await;
}

/// The run hashes `linking`'s tenant has stored, as (line, hash).
async fn run_hashes(linking: &Linking, database: &DatabaseName) -> Vec<(String, String)> {
    client_on(database)
        .query(
            "SELECT lower(hex(child_event_id)), lower(hex(assumeNotNull(hash))) FROM core_link \
             WHERE tenant_id = {tenant:UUID} AND linker = {linker:String} AND kind = 'run_hash' \
             ORDER BY child_event_id",
        )
        .param("tenant", linking.origin.tenant_id.to_string())
        .param("linker", linking.linker.as_str())
        .fetch_all()
        .await
        .expect("reads the run hashes")
}

// A Claude Code subagent's lines carry its parent's prompt, so its parent's turn: one unit holds
// both sessions' lines, and its batch hashes each session's lines from its own file.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_subagent_sharing_its_parents_turn_gets_its_run_hashes_too() {
    use scry_schema::MessageRole::{Assistant, User};

    let database = DedicatedDatabase::new("run-hash-subagent");
    let linking = run_hash_linking_on(
        Arc::new(stores_on((*database).clone()).await),
        TenantId::from_uuid(Uuid::from_u128(random())),
    )
    .await;
    let (parent, subagent) = (
        SessionId::from_bytes([1; 16]),
        SessionId::from_bytes([4; 16]),
    );
    let CoreRow::Session(mut below) = linking.origin.session(subagent, Some(parent)) else {
        unreachable!("a session");
    };
    below.root_session_id = Some(parent);
    linking
        .write(vec![
            linking.origin.session(parent, None),
            CoreRow::Session(below),
        ])
        .await;

    let turn = TurnId::from_bytes([2; 16]);
    let line = |body: &str, role| TranscriptLine {
        body: body.to_owned(),
        role,
        turn,
    };
    let parent_ids = write_file(
        &linking,
        &database,
        parent,
        10,
        &[
            line(r#"{"type":"user","uuid":"u-1","message":{"role":"user","content":"Delegate it."}}"#, User),
            line(r#"{"type":"assistant","uuid":"a-1","message":{"id":"msg_1","role":"assistant","content":[{"type":"text","text":"Delegated."}]}}"#, Assistant),
        ],
        in_read_order,
    )
    .await;
    let subagent_ids = write_file(
        &linking,
        &database,
        subagent,
        40,
        &[
            line(r#"{"type":"user","uuid":"s-1","message":{"role":"user","content":"Count the files."}}"#, User),
            line(r#"{"type":"assistant","uuid":"s-2","message":{"id":"msg_9","role":"assistant","content":[{"type":"text","text":"Two."}]}}"#, Assistant),
        ],
        in_read_order,
    )
    .await;
    linking.link(&settle_at_once()).await;
    assert_eq!(linking.queued().await, 0, "the turn settles");

    let hashed: BTreeSet<String> = run_hash_batch(&linking, &database, turn)
        .await
        .into_iter()
        .filter(|(kind, _)| kind == "run_hash")
        .map(|(_, child)| child)
        .collect();
    let expected: BTreeSet<String> = parent_ids
        .iter()
        .chain(&subagent_ids)
        .map(ToString::to_string)
        .collect();
    assert_eq!(hashed, expected);
}
