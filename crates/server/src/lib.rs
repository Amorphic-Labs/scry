//! The server: the normalize and link loops, the monitor runner, the API, MCP, the live feed
//! and the embedded web app.

mod api;
mod caller;
mod counter;
mod curl;
mod deletions;
#[cfg(test)]
mod dev_catalog;
mod expiry;
mod failures;
mod features;
#[cfg(test)]
mod fixtures;
mod heads;
mod health;
mod host;
mod link;
mod live;
mod mcp;
mod metrics;
mod monitors;
mod normalize;
mod notifications;
mod pipeline;
mod problem;
mod purge;
mod repeat;
mod replay;
mod report;
mod reprice;
mod scan;
mod session_index;
mod session_ref;
mod sign_in;
mod sql_schema;
mod states;
#[cfg(test)]
mod stored_tests;
mod tailscale;
mod web;

use std::collections::btree_map::Entry;
use std::fmt::{self, Write as _};
use std::net::SocketAddr;
use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::middleware;
use axum::routing::{get, post, put};
use scry_pipeline::envelope::Build;
use scry_pipeline::{Connector, DeletedSessions, Harness, HostContext, SessionExpiry, UnreadPaths};
use scry_platform::{Principal, ResolveTenantError, TenantResolver};
use scry_query::{InvalidRegistryError, InvalidTimeZonesError, Registry, TimeZones};
use scry_schema::{CoreTable, ExtId, LinkerId, RawTable, TenantId};
use scry_store::{
    ClickHouse, ClickHouseError, CursorKey, IDS_PER_QUERY, Postgres, PostgresError,
    PostgresQueryError, SourceTable,
};
use serde::Deserialize;
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::{Notify, Semaphore, broadcast, watch};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tower_http::compression::CompressionLayer;
use tracing::Instrument as _;
use utoipa::OpenApi;
use utoipa::openapi::{ContentBuilder, OpenApiVersion, Ref, RefOr, ResponseBuilder};

use crate::caller::Caller;
use crate::deletions::Deletions;
use crate::failures::{Failures, LoopKey, SettleLoop};
use crate::features::registry;
use crate::heads::CachedHeads;
use crate::link::{LinkConsumer, LinkCursor};
use crate::live::{LiveEvent, LiveFeed, NormalizerProgress, SessionChange, SessionPart};
use crate::pipeline::{Freshness, NormalizerInput};
use crate::problem::{Problem, ProblemKind};
use crate::repeat::{IdleWait, repeat};
use crate::replay::Runner;
use crate::reprice::PendingReprice;
use crate::scan::Scan;

pub use crate::api::export::Export;
pub use crate::api::pipeline_health::{
    HarnessInstall, HarnessList, HarnessStatus, SettingsEdit, UncountedList, UncountedReason,
    UncountedRecord, UnreadPath, UnreadPathReason,
};
pub use crate::api::usage_cost::{HostPerson, record_host_person};
pub use crate::api::usage_total::{VerificationCall, VerificationPage};
pub use crate::deletions::{FollowDeletionsError, find_unlisted as find_unlisted_deletions};
pub use crate::expiry::ExpiryError;
pub use crate::features::migration_sets;
pub use crate::health::PROBE_TIMEOUT as HEALTH_PROBE_TIMEOUT;
pub use crate::link::StoreBulkError;
pub use crate::monitors::{Alert, AlertList, AlertState, OpenedAlert, Severity};
pub use crate::purge::{Purge, SecretPurgeRequest, SessionPurgeRequest};
pub use crate::replay::{REPLAY_PROGRESS, Replay, ReplayRequest};
pub use crate::report::{ContainerId, ContainerIds, InvalidContainerIdError};
pub use crate::session_ref::{InvalidSessionRefError, SessionRef};
pub use crate::sign_in::SignInKey;
use crate::sign_in::SignInScheme;
pub use crate::tailscale::tailscale_addresses;

#[derive(OpenApi)]
#[openapi(
    info(
        title = "scry",
        description = "The scry API. `api = 0`: no stability promise yet."
    ),
    modifiers(&SignInScheme),
    security(("sign_in_key" = [])),
    paths(
        health::health,
        sign_in::sign_in,
        pipeline::lag,
        pipeline::replays,
        pipeline::links,
        pipeline::history_import,
        metrics::list_metrics,
        metrics::metric,
        monitors::compile_metric,
        live::live,
        monitors::list_monitors,
        monitors::create_monitor,
        monitors::update_monitor,
        monitors::patch_monitor,
        monitors::delete_monitor,
        monitors::list_alerts,
        monitors::list_runs,
        monitors::match_history::list_matches,
        monitors::backtest::backtest_monitor,
        monitors::list_activity,
        monitors::list_changes,
        monitors::reset_monitor,
        monitors::run_query,
        sql_schema::describe_schema,
        api::usage_cost::list_prices,
        api::usage_cost::create_price,
        api::usage_cost::list_model_aliases,
        api::usage_cost::create_model_alias,
        api::usage_cost::list_people,
        api::usage_cost::create_person,
        api::usage_cost::get_person,
        api::usage_cost::put_person,
        api::usage_cost::delete_person,
        api::usage_cost::get_shared_accounts,
        api::usage_cost::put_shared_accounts,
        api::export::sessions_csv,
        api::export::usage_csv,
        api::usage_cost::costliest_sessions,
        api::usage_cost::work_costs,
        api::usage_cost::usage_figures,
        api::usage_total::usage_total,
        api::quota::route_hint,
        api::quota::extra_usage,
        api::sessions::list_sessions,
        api::sessions::activity::buckets,
        api::sessions::activity::sessions,
        api::sessions::activity::repositories,
        states::session_states,
        api::status_line::status_line,
        api::sessions::get_session,
        api::sessions::timeline,
        api::sessions::turn_cost::turn_costs,
        api::sessions::messages,
        api::sessions::markdown::session_markdown,
        api::sessions::request::call_request,
        api::sessions::tool_content::tool_content,
        api::sessions::reveal_secrets,
        api::sessions::search,
        api::tools::error_groups,
        api::changes::change_markers,
        api::attention::inbox,
        api::attention::looked,
        api::attention::acknowledge,
        api::attention::withdraw_acknowledgement,
        api::attention::mute,
        api::attention::unmute,
        api::attention::list_mutes,
        notifications::get_notifications,
        notifications::add_destination,
        notifications::put_notifications,
        notifications::delete_notifications,
        notifications::test_notifications,
        notifications::snooze_wait,
        notifications::session_page,
        api::pipeline_health::harnesses,
        api::pipeline_health::uncounted,
        purge::purge_session,
        purge::purge_secret,
        purge::list_purges,
        purge::get_purge,
    ),
    components(schemas(
        LiveEvent,
        NormalizerProgress,
        SessionChange,
        SessionPart,
        api::sessions::SecretSource
    ))
)]
struct ApiDoc;

/// The admin listener's operations, behind its own loopback `Host` check.
#[derive(OpenApi)]
#[openapi(paths(replay::replay))]
struct AdminDoc;

/// The OpenAPI 3.1 document, as served at `/api/v0/openapi.json` and committed at
/// `web/packages/api/openapi.json`.
pub fn openapi() -> utoipa::openapi::OpenApi {
    let mut doc = ApiDoc::openapi();
    add_host_refusals(&mut doc);
    doc.merge(AdminDoc::openapi());
    // 3.1 until a client generator reads 3.2's `itemSchema`.
    doc.openapi = OpenApiVersion::Version31;
    "0".clone_into(&mut doc.info.version);
    doc
}

/// Adds to every operation of `doc`, each behind [`host::local_host`], the `400` that check
/// answers: beside the operation's own `400`, or as its only one.
fn add_host_refusals(doc: &mut utoipa::openapi::OpenApi) {
    const REFUSED: &str = "the `Host` isn't this machine's or its tailnet's";
    let operations = doc.paths.paths.values_mut().flat_map(|item| {
        [
            &mut item.get,
            &mut item.put,
            &mut item.post,
            &mut item.delete,
            &mut item.options,
            &mut item.head,
            &mut item.patch,
            &mut item.trace,
        ]
        .into_iter()
        .flatten()
    });
    for operation in operations {
        match operation.responses.responses.entry("400".to_owned()) {
            Entry::Occupied(entry) => {
                if let RefOr::T(response) = entry.into_mut() {
                    write!(response.description, ", or {REFUSED}").expect("writes to a string");
                }
            }
            Entry::Vacant(entry) => {
                let mut description = REFUSED.to_owned();
                if let Some(first) = description.get_mut(..1) {
                    first.make_ascii_uppercase();
                }
                let problem = ContentBuilder::new()
                    .schema(Some(Ref::from_schema_name("Problem")))
                    .build();
                entry.insert(RefOr::T(
                    ResponseBuilder::new()
                        .description(description)
                        .content("application/problem+json", problem)
                        .build(),
                ));
            }
        }
    }
}

/// The stores the server reads and writes, connected and migrated by the caller.
#[derive(Debug)]
pub struct Stores {
    /// Holds the raw, core and link tables the loops read and write and the API queries.
    pub clickhouse: ClickHouse,
    /// Holds the cursors, the link queue and the link generation sequence the loops coordinate
    /// through.
    pub postgres: Postgres,
}

/// The server's config keys, `[server]` in `config.toml`, every one with a default.
///
/// `report_to`, `containers` and `build` are no keys: `scry up` derives them from the agent's
/// port, its containers and its own build.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "snake_case")]
pub struct ServerConfig {
    /// The loopback port the API and web app listen on, which the caller binds; 4320.
    pub port: u16,
    /// How long a unit waits without a new row before it settles; 10 minutes.
    #[serde(rename = "idle_seconds", deserialize_with = "scry_pipeline::seconds")]
    pub idle: Duration,
    /// How long a turn whose trace keeps receiving Codex spans waits at most before the
    /// `codex.span` linker links it again; 30 minutes. Each span in a trace requeues the trace's
    /// turns, and a shared trace can run for a day, so under `idle` alone its turns could wait that
    /// long.
    #[serde(
        rename = "codex_span_wait_max_seconds",
        deserialize_with = "scry_pipeline::seconds"
    )]
    pub codex_span_wait_max: Duration,
    /// How long a session waits without a new row before the `core.call_lines` consumer stores
    /// its call lines; 1 minute.
    #[serde(
        rename = "call_lines_idle_seconds",
        deserialize_with = "scry_pipeline::seconds"
    )]
    pub call_lines_idle: Duration,
    /// How long a session whose rows keep arriving waits at most before the consumer stores its
    /// call lines again; 4 minutes, so that with the time between two passes they are never over
    /// 5 minutes old, and the web app's 6-minute running window holds.
    #[serde(
        rename = "call_lines_wait_max_seconds",
        deserialize_with = "scry_pipeline::seconds"
    )]
    pub call_lines_wait_max: Duration,
    /// How long a session waits without a new row before the `core.session_facts` consumer stores
    /// its facts; 1 minute.
    #[serde(
        rename = "session_facts_idle_seconds",
        deserialize_with = "scry_pipeline::seconds"
    )]
    pub session_facts_idle: Duration,
    /// How long a session whose rows keep arriving waits at most before the consumer stores its
    /// facts again; 4 minutes, as the call lines'.
    #[serde(
        rename = "session_facts_wait_max_seconds",
        deserialize_with = "scry_pipeline::seconds"
    )]
    pub session_facts_wait_max: Duration,
    /// How long a session waits without a new row before the `core.session_steps` consumer stores
    /// its steps; 1 minute.
    #[serde(
        rename = "session_steps_idle_seconds",
        deserialize_with = "scry_pipeline::seconds"
    )]
    pub session_steps_idle: Duration,
    /// How long a session whose rows keep arriving waits at most before the consumer stores its
    /// steps again; 4 minutes, as the call lines'.
    #[serde(
        rename = "session_steps_wait_max_seconds",
        deserialize_with = "scry_pipeline::seconds"
    )]
    pub session_steps_wait_max: Duration,
    /// How long a queued day waits without a new call batch before the `core.slow_thresholds`
    /// consumer stores its thresholds; 5 minutes.
    #[serde(
        rename = "slow_thresholds_idle_seconds",
        deserialize_with = "scry_pipeline::seconds"
    )]
    pub slow_thresholds_idle: Duration,
    /// How long a day whose calls keep arriving waits at most before the consumer stores its
    /// thresholds again; 30 minutes, which bounds its statements to about 2 an hour per tenant
    /// for its live days.
    #[serde(
        rename = "slow_thresholds_wait_max_seconds",
        deserialize_with = "scry_pipeline::seconds"
    )]
    pub slow_thresholds_wait_max: Duration,
    /// How long a loop waits after a pass that found nothing to do; 1 second. A linker's settle
    /// loop waits five times as long. Zero re-polls at once.
    #[serde(rename = "poll_ms", deserialize_with = "scry_pipeline::milliseconds")]
    pub poll: Duration,
    /// How long the settle loops of the consumers that store sessions' rows wait after each pass;
    /// 1 minute, and a quarter of it after a pass that stored as many sessions as it may. Each
    /// pass stores its due sessions with one statement, whose fixed planning cost a longer wait
    /// spreads over more sessions.
    #[serde(
        rename = "session_poll_ms",
        deserialize_with = "scry_pipeline::milliseconds"
    )]
    pub session_poll: Duration,
    /// The most backfill entries one settle pass takes, so a relink never holds back live
    /// entries; 100.
    pub backfill_limit: NonZeroUsize,
    /// The backfill entries a linker may have queued before its backfill cursor plans another
    /// range; 1,000.
    pub backfill_queue: NonZeroU64,
    /// The most blocks one backfill range spans; 100.
    pub backfill_blocks: NonZeroU64,
    /// The most blocks one scan pass, or one replay read of a block range, reads; 4,096. Each
    /// read also stops once its records pass the read budget
    /// ([`scry_store::RAW_READ_BUDGET_BYTES`]), and a pass then plans half as many blocks, so a
    /// read holds at most about 128 MiB of data in the server whatever the blocks hold, and a
    /// backlog of small blocks is read in a few large passes.
    pub pass_blocks_max: NonZeroU64,
    /// The most scan passes and replay reads that run at once, so their reads together stay
    /// bounded; 3.
    #[serde(deserialize_with = "normalize_pass_limit")]
    pub parallel_normalize_passes: NonZeroUsize,
    /// The free memory ClickHouse keeps for live work while a replay runs, in MiB; 256. Before
    /// each step and each read, the replay waits while ClickHouse has less: its limit less the
    /// larger of its tracked and resident memory. The merges a replay's deletes and inserts
    /// cause can take a server with 300 MiB to spare to its cap, failing other loads' merges too,
    /// while each replay query stays under 165 MiB. The daily sweep of superseded link batches
    /// starts only while four times as much is free.
    pub replay_memory_headroom_mib: u64,
    /// The free disk ClickHouse keeps for live work past its reserve (`keep_free_space_bytes`)
    /// while a replay runs, in MiB; 4,096. A replay pass begins no batch while ClickHouse's
    /// default disk has less free past the reserve, and ends idle, so the next pass's purge
    /// rewrites, and its compaction once no run is unfinished, still run; below the reserve live
    /// inserts fail along with the replay's. One replay took 3 GiB until merges reclaimed
    /// it. Each batch checks again, so the margin covers one batch and the merges and live inserts
    /// beside it, not a run, and 4 GiB holds a whole replay's 3 GiB with 1 GiB to spare.
    pub replay_disk_headroom_mib: u64,
    /// The most session steps one replay batch replays together, sharing its staging, locks, swap
    /// and relink; 100, and at most [`scry_store::IDS_PER_QUERY`], as a batch's queries bind its
    /// sessions' ids in one parameter. A batch's cost is mostly a fixed number of queries per
    /// table, so a full replay one session at a time spent 2.4 s a session; 1 replays each
    /// session alone.
    #[serde(deserialize_with = "replay_batch_limit")]
    pub replay_batch_sessions: NonZeroU32,
    /// The loopback port of the admin listener, which starts replays and is never fronted by a
    /// Tailscale Service; 4321.
    pub admin_port: u16,
    /// After how many days without activity scry deletes a session, with its subagents' sessions;
    /// unset, as by default, it deletes none.
    pub delete_sessions_after_days: Option<SessionExpiry>,
    /// The IANA time zones a metric query may cut its buckets in, such as `["UTC",
    /// "America/Los_Angeles"]`, each one ClickHouse knows: the web offers them in this order, and
    /// a query that names none takes the first. Each zone ClickHouse reads holds its memory for
    /// the life of the server, so a query may name no other. `UTC` alone when unset; `scry up`
    /// sets an unset list to `UTC` and the host's local zone.
    pub metric_time_zones: Option<Box<[Box<str>]>>,
    /// Where the server sends its own metrics: the agent's OTLP/gRPC receiver. No config key
    /// sets it: `scry up` takes it from the agent's port. `None`, the default, sends none.
    #[serde(skip)]
    pub report_to: Option<SocketAddr>,
    /// The containers whose CPU and memory the server reports. No config key sets them: `scry
    /// up` finds them when it starts. A container left `None`, as by default, reports as not
    /// running.
    #[serde(skip)]
    pub containers: ContainerIds,
    /// The server's build, which its health and its own metrics report. No config key sets it:
    /// `scry up` passes its own. `None`, the default, reports no build.
    #[serde(skip)]
    pub build: Option<Build>,
}

impl ServerConfig {
    /// How long a linker's settle loop waits after a pass that found nothing to do.
    fn linker_poll(&self) -> Duration {
        self.poll * 5
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            port: 4320,
            idle: Duration::from_mins(10),
            codex_span_wait_max: Duration::from_mins(30),
            call_lines_idle: Duration::from_mins(1),
            call_lines_wait_max: Duration::from_mins(4),
            session_facts_idle: Duration::from_mins(1),
            session_facts_wait_max: Duration::from_mins(4),
            session_steps_idle: Duration::from_mins(1),
            session_steps_wait_max: Duration::from_mins(4),
            slow_thresholds_idle: Duration::from_mins(5),
            slow_thresholds_wait_max: Duration::from_mins(30),
            poll: Duration::from_secs(1),
            session_poll: Duration::from_mins(1),
            backfill_limit: NonZeroUsize::new(100).expect("100 is not zero"),
            backfill_queue: NonZeroU64::new(1000).expect("1,000 is not zero"),
            backfill_blocks: NonZeroU64::new(100).expect("100 is not zero"),
            pass_blocks_max: NonZeroU64::new(4096).expect("4,096 is not zero"),
            parallel_normalize_passes: NonZeroUsize::new(3).expect("3 is not zero"),
            replay_memory_headroom_mib: 256,
            replay_disk_headroom_mib: 4096,
            replay_batch_sessions: NonZeroU32::new(100).expect("100 is not zero"),
            admin_port: 4321,
            delete_sessions_after_days: None,
            metric_time_zones: None,
            report_to: None,
            containers: ContainerIds::default(),
            build: None,
        }
    }
}

/// Deserializes `parallel_normalize_passes`, refusing zero and any count above
/// [`Semaphore::MAX_PERMITS`], which would panic the server when it builds the semaphore.
fn normalize_pass_limit<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<NonZeroUsize, D::Error> {
    let passes = NonZeroUsize::deserialize(deserializer)?;
    if passes.get() > Semaphore::MAX_PERMITS {
        return Err(serde::de::Error::custom(format_args!(
            "at most {} normalize passes can run at once",
            Semaphore::MAX_PERMITS
        )));
    }
    Ok(passes)
}

/// Deserializes `replay_batch_sessions`, refusing zero and any count above
/// [`IDS_PER_QUERY`]: a replay step's queries bind its sessions' ids in one parameter, which
/// ClickHouse caps in size.
fn replay_batch_limit<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<NonZeroU32, D::Error> {
    let sessions = NonZeroU32::deserialize(deserializer)?;
    if !usize::try_from(sessions.get()).is_ok_and(|sessions| sessions <= IDS_PER_QUERY) {
        return Err(serde::de::Error::custom(format_args!(
            "at most {IDS_PER_QUERY} sessions can replay in one step"
        )));
    }
    Ok(sessions)
}

/// The server couldn't start, or its listener failed.
#[derive(Debug, Error)]
pub enum ServerError {
    /// The replay pass's lock could not be taken or released at startup.
    #[error("cannot hold off replay while cancelling pending raw rewrites")]
    HoldReplayPass(#[source] PostgresError),
    /// A pending rewrite from an earlier version could change raw positions.
    #[error("cannot cancel pending rewrites that could change raw positions")]
    CancelRawRewrites(#[source] ClickHouseError),
    /// Could not start a counter for every tenant.
    #[error("cannot list tenants for usage counting")]
    CountTenants(#[source] scry_store::server::monitors::FetchTenantsError),
    /// `core_link` holds batches of a newer version of a linker this server runs, which would
    /// always win over its own.
    #[error("core_link holds newer linker versions than this server runs: {}", NewerList(.0))]
    NewerLinkers(Box<[NewerLinker]>),
    /// Reading the linker versions stored in `core_link` failed.
    #[error("cannot read the linker versions in core_link")]
    LinkerVersions(#[source] ClickHouseError),
    /// Reading the highest link generation in `core_link` failed.
    #[error("cannot read the highest link generation in core_link")]
    LinkGeneration(#[source] ClickHouseError),
    /// Raising the generation sequence above every stored batch failed.
    #[error("cannot raise the link generation sequence to {floor}")]
    RaiseGeneration {
        /// The highest generation in `core_link`.
        floor: u64,
        /// The Postgres error.
        #[source]
        source: PostgresError,
    },
    /// Reading the heads of the tables the linkers read failed.
    #[error("cannot read the heads of the tables the linkers read")]
    ReadHeads(#[source] ClickHouseError),
    /// The database has no core table a linker reads.
    #[error("the database has no table {0}, which a linker reads")]
    MissingTable(CoreTable),
    /// Opening a linker's cursor pair over one of its tables failed.
    #[error("cannot open the cursors of linker {linker} over {table}")]
    OpenCursors {
        /// The linker whose cursors were opened.
        linker: LinkerId,
        /// The core table the cursors read.
        table: CoreTable,
        /// The Postgres error.
        #[source]
        source: PostgresError,
    },
    /// Reading the heads of the raw tables the harnesses' scans read failed.
    #[error("cannot read the heads of the raw tables the scans read")]
    ReadScanHeads(#[source] ClickHouseError),
    /// The database has no raw table a harness's scan reads.
    #[error("the database has no table {0}, which a harness's scan reads")]
    MissingRawTable(RawTable),
    /// Starting the harnesses' scans, with the version-bump runs that replay their history,
    /// failed; neither the cursors, the stored versions nor the runs were written.
    #[error("cannot start the harnesses' scans with their version-bump runs")]
    StartScans(#[source] PostgresError),
    /// Retiring the recorded index versions of the streams no harness reads failed.
    #[error("cannot retire the recorded index versions of streams no harness reads")]
    RetireStaleIndexVersions(#[source] PostgresError),
    /// Taking back the purges expiry had queued before this start failed.
    #[error("cannot take back the expired sessions' queued purges")]
    WithdrawExpiry(#[source] PostgresError),
    /// Filling the list of deleted sessions from the purges, or deleting those a restored backup
    /// brought back, failed.
    #[error("cannot follow the list of deleted sessions")]
    ListDeletions(#[source] FollowDeletionsError),
    /// The restored raw records couldn't be checked for deleted sessions.
    #[error("cannot rebuild the session index before checking for deleted sessions")]
    IndexDeletions(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// Reloading the price dictionaries after seeding them failed.
    #[error("cannot reload the price dictionaries")]
    ReloadPrices(#[source] ClickHouseError),
    /// Storing in bulk the sessions a consumer has never stored at its version, or holds priced
    /// at another catalog, failed.
    #[error("cannot store sessions in bulk at startup")]
    StoreBulk(#[source] StoreBulkError),
    /// Retiring the cursors and queue entries of consumers this server doesn't run failed.
    #[error("cannot retire the cursors and queue entries this server doesn't run")]
    RetireStale(#[source] PostgresError),
    /// Two feature crates define a metric with one id, or a definition breaks a rule.
    #[error("cannot build the metric registry")]
    Registry(#[source] InvalidRegistryError),
    /// Reading the time zones ClickHouse knows failed.
    #[error("cannot read the time zones ClickHouse knows")]
    TimeZones(#[source] ClickHouseError),
    /// `metric_time_zones` is empty, names a zone twice, or names one ClickHouse doesn't know.
    #[error("cannot use the configured metric time zones")]
    MetricTimeZones(#[source] InvalidTimeZonesError),
    /// The local principal's tenant couldn't be resolved for a startup write.
    #[error("cannot resolve the local tenant")]
    ResolveTenant(#[source] ResolveTenantError),
    /// Seeding the price history from the built-in catalog failed.
    #[error("cannot seed the price history")]
    SeedPrices(#[source] PostgresQueryError),
    /// The listener failed.
    #[error("cannot serve the API")]
    Serve(#[source] std::io::Error),
    /// The admin listener failed.
    #[error("cannot serve the admin API")]
    ServeAdmin(#[source] std::io::Error),
}

/// A linker whose stored batches are newer than the version this server runs.
///
/// Other crates read its fields but can't build one, so `stored` is always above `running`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct NewerLinker {
    /// Which linker, by the id both `core_link` and the running harness give it.
    pub linker: LinkerId,
    /// The highest version in `core_link`.
    pub stored: u32,
    /// The version this server runs.
    pub running: u32,
}

/// Newer linkers as `<linker> <stored> (runs <running>)`, separated by commas.
struct NewerList<'a>(&'a [NewerLinker]);

impl fmt::Display for NewerList<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, newer) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            write!(
                f,
                "{} {} (runs {})",
                newer.linker, newer.stored, newer.running
            )?;
        }
        Ok(())
    }
}

/// Live events waiting for a slow subscriber; older ones are dropped for it.
const LIVE_CAPACITY: usize = 256;

/// The sockets and delivery notifications the server listens on, and what it tells the agent.
#[derive(Debug)]
pub struct Listeners {
    /// The local agent's live session evidence.
    pub states: Arc<scry_agent::SessionStates>,
    /// The API, MCP and the web app; on loopback, with at most Tailscale Serve in front.
    pub api: TcpListener,
    /// The admin API (starting replays); on loopback only.
    pub admin: TcpListener,
    /// What a caller of the API, MCP or the admin API shows, itself or as a browser's cookie.
    pub sign_in_key: SignInKey,
    /// The collector accepted a batch of lines from the agent's tailers.
    pub delivery_notice: Arc<Notify>,
    /// The number of open live feeds, which the server counts from 0 and the agent paces its
    /// deliveries by.
    pub open_feeds: watch::Sender<usize>,
    /// The deleted sessions, which the agent leaves out of what it sends.
    pub deleted_sessions: Arc<DeletedSessions>,
    /// The stores are a restored backup's that scry hasn't served yet, so it serves them only once
    /// no deleted session is left in them.
    pub restore_pending: bool,
    /// The files and folders the agent of this process can't read, which it keeps current.
    pub unread_paths: UnreadPaths,
}

impl Listeners {
    fn api_port(&self) -> Option<u16> {
        self.api.local_addr().ok().map(|address| address.port())
    }
}

/// The roles the server runs: their normalizers and linkers, each harness's detection for
/// `GET /harnesses`, and the stream roles the lag gives from their declarations.
pub struct Roles {
    /// The built-in and other harnesses, shared with their scans and the replay runner.
    pub harnesses: Vec<Arc<dyn Harness>>,
    /// The connectors.
    pub connectors: Vec<Box<dyn Connector>>,
}

/// The time zones metrics are grouped by: the configured ones, or UTC, each of which ClickHouse
/// has to know.
async fn read_time_zones(stores: &Stores, config: &ServerConfig) -> Result<TimeZones, ServerError> {
    let known = stores
        .clickhouse
        .read_time_zones()
        .await
        .map_err(ServerError::TimeZones)?;
    let named = config.metric_time_zones.as_deref();
    TimeZones::new(named.unwrap_or(&["UTC".into()]), &known).map_err(ServerError::MetricTimeZones)
}

/// Runs the server until `cancel` fires, serving the API, MCP and the web app on the API
/// listener and replay on the admin listener. `host` is what each harness's detection reads.
///
/// It starts the harnesses' and connectors' scans, with a run per owner whose normalizers'
/// versions changed, and checks the link tables at startup, then runs one scan per harness or
/// connector and raw table, the replay runner, one cursor loop per linker, table and pass, one
/// settle loop per linker and the monitor runner.
///
/// Fails before serving when cancelling pending raw rewrites
/// ([`ServerError::HoldReplayPass`], [`ServerError::CancelRawRewrites`]),
/// reading the raw tables' heads, finding a raw table a scan reads,
/// starting the scans or retiring the recorded index versions of streams no harness reads fails
/// ([`ServerError::ReadScanHeads`], [`ServerError::MissingRawTable`], [`ServerError::StartScans`],
/// [`ServerError::RetireStaleIndexVersions`]), when `core_link` holds a newer linker version than
/// `harnesses` run ([`ServerError::NewerLinkers`]), or when a startup step on the link tables
/// fails: reading the stored linker versions or the highest link generation, raising the
/// generation sequence, reading the tables' heads, finding a table a linker reads missing,
/// opening a linker's cursors, or retiring stale ones (the variant named for that step).
/// Fails before serving when two feature crates define one metric id or a definition breaks a
/// rule ([`ServerError::Registry`]), when reading ClickHouse's time zones fails
/// ([`ServerError::TimeZones`]), when `config.metric_time_zones` names a zone ClickHouse
/// doesn't know, names one twice or names none ([`ServerError::MetricTimeZones`]), when the
/// local tenant doesn't resolve ([`ServerError::ResolveTenant`]), when seeding the price history
/// fails ([`ServerError::SeedPrices`]), when taking back the purges session expiry had queued
/// fails ([`ServerError::WithdrawExpiry`]), or when filling a list of deleted sessions that was
/// never written or deleting again what a restored backup brought back does
/// ([`ServerError::ListDeletions`]). Fails after serving when a listener fails
/// ([`ServerError::Serve`], [`ServerError::ServeAdmin`]), once the loops have stopped.
pub async fn run(
    stores: Stores,
    tenants: Arc<dyn TenantResolver>,
    roles: Roles,
    host: HostContext,
    config: ServerConfig,
    listeners: Listeners,
    cancel: CancellationToken,
) -> Result<(), ServerError> {
    // Ours, so a failed listener stops the loops without cancelling the caller's other tasks.
    let cancel = cancel.child_token();
    let stores = Arc::new(stores);
    let registry = registry().map_err(ServerError::Registry)?;
    let time_zones = read_time_zones(&stores, &config).await?;
    let config = Arc::new(config);
    let local = tenants
        .resolve(Principal::Local)
        .await
        .map_err(ServerError::ResolveTenant)?;
    prepare_prices(&stores, local).await?;
    let tracker = TaskTracker::new();
    let deleted = &listeners.deleted_sessions;
    let (live, feed) = live::spawn_feed(LIVE_CAPACITY, &tracker, &cancel, deleted);

    // Build the loops and the cursors they run. A connector's linker queues only units of rows
    // it wrote, as a harness's does.
    let Roles {
        harnesses,
        connectors,
    } = roles;
    let harnesses: Arc<[Arc<dyn Harness>]> = harnesses.into();
    let counters = counter::Counters::for_stores(&stores).await?;
    let loop_set = LoopSet::new(
        &harnesses,
        &connectors,
        &live,
        config.pass_blocks_max,
        &counters,
    );
    let settle_loops = loop_set.settle_loops();
    let normalizer_inputs = loop_set.normalizer_inputs();
    let deletions = Arc::new(Deletions::new(Arc::clone(deleted)));
    let runner = Runner::new(&harnesses, &connectors, &config)
        .with_live(&live)
        .with_counters(&counters)
        .with_deletions(&deletions);
    let owners = runner.owners();
    let (loops, consumers) = loop_set.follow(runner, &deletions, &listeners, &counters);
    let running = Arc::clone(&loops.running);
    start_scans(&stores, &harnesses, &connectors).await?;
    expiry::withdraw_queued(&stores).await?;
    prepare_deletions(&stores, local, &deletions, &loops.runner).await?;

    // Prepare the link tables before any enqueue.
    link::prepare(&stores, &consumers, &running).await?;
    let states = states::start(&stores, local, &listeners.states, &live, &tracker, &cancel);

    // Start the loops.
    let failures = Arc::new(Failures::default());
    spawn_cursor_loops(loops, &stores, &config, &failures, &tracker, &cancel);
    spawn_settle_loops(
        consumers,
        &stores,
        &config,
        &failures,
        &tracker,
        &cancel,
        &listeners.open_feeds,
    );
    let app = Arc::new(App {
        counters,
        usage_reads: Arc::new(Semaphore::new(2)),
        serve: notifications::Serve::new(listeners.api_port()),
        shutdown: cancel.clone(),
        notify_waits: tokio::sync::Notify::new(),
        states,
        stores,
        tenants,
        registry,
        time_zones: Arc::new(time_zones),
        running,
        settle_loops,
        normalizer_inputs,
        failures,
        freshness: Freshness::default(),
        live: feed,
        open_feeds: listeners.open_feeds.clone(),
        unread_paths: listeners.unread_paths.clone(),
        harnesses,
        connectors: connectors.into(),
        owners,
        host,
        build: config.build,
        expiry: config.delete_sessions_after_days,
        deletions,
        pending_reprice: PendingReprice::default(),
        backtests: Semaphore::new(1),
        activity: crate::api::sessions::activity::Reads::default(),
        status_line: api::status_line::Shared::default(),
    });
    // Before the sweep and expiry, which would queue the same purges, and the monitors, which would
    // match what is about to go.
    clear_returned(&app, local, listeners.restore_pending, &tracker, &cancel).await?;
    app.counters
        .spawn(&app.stores, &app.open_feeds, &tracker, &cancel);
    reprice::spawn(&app, &live, &tracker, &cancel);
    deletions::spawn(&app, local, &tracker, &cancel);
    deletions::spawn_receipts(&app, &tracker, &cancel);
    expiry::spawn(&app, &config, local, &tracker, &cancel);
    monitors::spawn_runner(&app, &live, &tracker, &cancel);
    notifications::spawn(&app, &tracker, &cancel);
    report::spawn(&app, &config, &tracker, &cancel);
    tracker.close();

    let served = serve(app, listeners, live, &cancel).await;
    tracker.wait().await;
    served
}

/// Deletes what a restored backup brought back of `tenant`'s deleted sessions, until `cancel`
/// ([`Deletions::clear_returned`]). A failure first ends the loops on `tracker`.
async fn clear_returned(
    app: &App,
    tenant: TenantId,
    restore_pending: bool,
    tracker: &TaskTracker,
    cancel: &CancellationToken,
) -> Result<(), ServerError> {
    let cleared = cancel
        .run_until_cancelled(async {
            app.deletions.clear_returned(&app.stores, tenant).await?;
            app.deletions
                .check_remaining(&app.stores, tenant, restore_pending)
                .await
        })
        .await;
    if let Some(Err(error)) = cleared {
        cancel.cancel();
        tracker.close();
        tracker.wait().await;
        return Err(ServerError::ListDeletions(error));
    }
    Ok(())
}

async fn prepare_deletions(
    stores: &Stores,
    local: TenantId,
    deletions: &Deletions,
    runner: &Runner,
) -> Result<(), ServerError> {
    // Until a previous version's index is rebuilt, a restored title may have no owner.
    if !deletions.listed().is_empty() {
        runner
            .ensure_indexes(stores)
            .await
            .map_err(|error| ServerError::IndexDeletions(Box::new(error)))?;
    }
    deletions
        .seed(stores, local)
        .await
        .map_err(ServerError::ListDeletions)
}

async fn prepare_prices(stores: &Stores, local: TenantId) -> Result<(), ServerError> {
    api::usage_cost::seed_prices(stores, local)
        .await
        .map_err(ServerError::SeedPrices)?;
    // The dictionaries otherwise serve the old catalog for up to their lifetime, and the startup
    // bulk compares the stored rows' price digests with theirs.
    stores
        .clickhouse
        .reload_price_dictionaries()
        .await
        .map_err(ServerError::ReloadPrices)
}

/// How long a start waits for the replay pass's lock, which a server that is stopping gives up at
/// once, before it leaves the pending raw rewrites to the running server that holds it.
const PASS_LOCK_WAIT: Duration = Duration::from_secs(5);

/// Prepares the scans of `harnesses` and `connectors`. One whose normalizers' versions changed, or
/// whose scan is new, gets a run that replays its history, and a new scan starts at its table's
/// head; then the old cursors retire with every other stale one. A stream no harness reads loses
/// its recorded index version before any scan skips its records.
async fn start_scans(
    stores: &Stores,
    harnesses: &[Arc<dyn Harness>],
    connectors: &[Box<dyn Connector>],
) -> Result<(), ServerError> {
    // Only a stopped server's: a running one would take its cancelled mutation for a finished one.
    // It holds the lock while it rewrites, perhaps for minutes, and this start needn't wait.
    if let Ok(held) = tokio::time::timeout(PASS_LOCK_WAIT, stores.postgres.lock_replay_pass()).await
    {
        let held = held.map_err(ServerError::HoldReplayPass)?;
        stores
            .clickhouse
            .cancel_pending_raw_masks()
            .await
            .map_err(ServerError::CancelRawRewrites)?;
        held.release().await.map_err(ServerError::HoldReplayPass)?;
    }
    let heads = stores
        .clickhouse
        .read_heads()
        .await
        .map_err(ServerError::ReadScanHeads)?;
    stores
        .postgres
        .start_scans(&scan::owner_starts(harnesses, connectors, &heads)?)
        .await
        .map_err(ServerError::StartScans)?;
    session_index::retire_stale_index_versions(&stores.postgres, harnesses)
        .await
        .map_err(ServerError::RetireStaleIndexVersions)
}

/// The cursor loops and the replay runner [`spawn_cursor_loops`] starts.
struct CursorLoops {
    delivery_notice: Arc<Notify>,
    open_feeds: watch::Receiver<usize>,
    running: Arc<[CursorKey]>,
    scans: Vec<Scan>,
    cursors: Vec<LinkCursor>,
    runner: Runner,
}

impl CursorLoops {
    fn new(
        scans: Vec<Scan>,
        cursors: Vec<LinkCursor>,
        runner: Runner,
        delivery_notice: Arc<Notify>,
        open_feeds: watch::Receiver<usize>,
    ) -> Self {
        let running = running_cursors(&scans, &cursors);
        Self {
            delivery_notice,
            open_feeds,
            running,
            scans,
            cursors,
            runner,
        }
    }
}

/// Every cursor the loops keep: the scans' and the link consumers'.
fn running_cursors(scans: &[Scan], cursors: &[LinkCursor]) -> Arc<[CursorKey]> {
    scans
        .iter()
        .map(Scan::key)
        .chain(cursors.iter().map(LinkCursor::key))
        .cloned()
        .collect()
}

/// Starts the scans, the link cursor loops and the replay runner on `tracker`, polling every
/// `config.poll` or sooner for log deliveries. Cursor loops share the latest table heads, which
/// they read less often while no live feed is open, and every loop records each pass's end in
/// `failures`. A scan pass holds one of the runner's pass permits, as each replay read does, so at
/// most as many of them as the runner has permits run at once. Each loop ends on `cancel`.
fn spawn_cursor_loops(
    loops: CursorLoops,
    stores: &Arc<Stores>,
    config: &Arc<ServerConfig>,
    failures: &Arc<Failures>,
    tracker: &TaskTracker,
    cancel: &CancellationToken,
) {
    let CursorLoops {
        delivery_notice,
        open_feeds,
        running,
        scans,
        cursors,
        runner,
    } = loops;
    let pass_permits = runner.permits();
    let tracked_streams = scans.iter().flat_map(Scan::input_streams);
    let heads = Arc::new(
        CachedHeads::new(config.poll, tracked_streams)
            .with_cursors(running)
            .with_open_feeds(open_feeds),
    );
    let log_changes = Arc::clone(&heads).watch_deliveries(delivery_notice, tracker, cancel.clone());
    for scan in scans {
        let (key, failures) = (LoopKey::Cursor(scan.key().clone()), Arc::clone(failures));
        let (span, scan, stores, heads, pass_permits) = (
            scan.span(),
            Arc::new(scan),
            Arc::clone(stores),
            Arc::clone(&heads),
            Arc::clone(pass_permits),
        );
        let wait = if scan.key().table() == SourceTable::Raw(RawTable::Logs) {
            // Each log scan needs its own view of which deliveries it has seen.
            IdleWait::OnChange(log_changes.clone())
        } else {
            IdleWait::Poll
        };
        tracker.spawn(
            repeat(
                cancel.clone(),
                config.poll,
                wait,
                move || {
                    let (scan, stores, heads, pass_permits) = (
                        Arc::clone(&scan),
                        Arc::clone(&stores),
                        Arc::clone(&heads),
                        Arc::clone(&pass_permits),
                    );
                    // The permit comes before the cursor's lock, as every holder of a harness's
                    // cursor locks takes it, so no lock holder waits on a permit.
                    async move {
                        let _permit = pass_permits
                            .acquire()
                            .await
                            .expect("the semaphore is never closed");
                        scan.pass(&stores, &heads).await
                    }
                },
                move |ended| failures.record_now(&key, ended),
            )
            .instrument(span),
        );
    }
    let (runner, replay_stores, replay_failures) =
        (Arc::new(runner), Arc::clone(stores), Arc::clone(failures));
    tracker.spawn(
        repeat(
            cancel.clone(),
            config.poll,
            IdleWait::Poll,
            move || {
                let (runner, stores) = (Arc::clone(&runner), Arc::clone(&replay_stores));
                async move { runner.poll(&stores).await }
            },
            move |ended| replay_failures.record_now(&LoopKey::Replay, ended),
        )
        .instrument(tracing::info_span!("replay")),
    );
    for cursor in cursors {
        let (key, failures) = (LoopKey::Cursor(cursor.key().clone()), Arc::clone(failures));
        let (span, cursor, stores, heads, config) = (
            cursor.span(),
            Arc::new(cursor),
            Arc::clone(stores),
            Arc::clone(&heads),
            Arc::clone(config),
        );
        tracker.spawn(
            repeat(
                cancel.clone(),
                config.poll,
                IdleWait::Poll,
                move || {
                    let (cursor, stores, heads, config) = (
                        Arc::clone(&cursor),
                        Arc::clone(&stores),
                        Arc::clone(&heads),
                        Arc::clone(&config),
                    );
                    async move { cursor.pass(&stores, &heads, &config).await }
                },
                move |ended| failures.record_now(&key, ended),
            )
            .instrument(span),
        );
    }
}

/// Starts each link consumer's settle loop on `tracker`, polling at its background interval
/// or sooner while a page is open, the facts and steps after each call lines pass,
/// and recording each pass's end in `failures`. Each loop ends on `cancel`. The loops start spread
/// over one linker's interval: they poll at the same rate, so loops started together would ask
/// Postgres in the same millisecond for good, each on a connection of its own.
fn spawn_settle_loops(
    consumers: Vec<Arc<LinkConsumer>>,
    stores: &Arc<Stores>,
    config: &Arc<ServerConfig>,
    failures: &Arc<Failures>,
    tracker: &TaskTracker,
    cancel: &CancellationToken,
    open_pages: &watch::Sender<usize>,
) {
    let call_lines_passed = watch::Sender::new(());
    let count = u32::try_from(consumers.len()).expect("a few consumers");
    for (index, consumer) in (0..count).zip(consumers) {
        let start = config.linker_poll() * index / count;
        let (key, failures) = (
            LoopKey::Settle(consumer.settle_loop()),
            Arc::clone(failures),
        );
        // Daily thresholds don't contribute to a session's figures.
        let follows_pages = !matches!(*consumer, LinkConsumer::SlowThresholds(_));
        let mut pages = open_pages.subscribe();
        let watched = open_pages.subscribe();
        let wait = if follows_pages {
            IdleWait::Settle {
                open_pages: open_pages.subscribe(),
                after: consumer
                    .follows_call_lines()
                    .then(|| call_lines_passed.subscribe()),
            }
        } else {
            IdleWait::Poll
        };
        let passed =
            matches!(*consumer, LinkConsumer::CallLines(_)).then(|| call_lines_passed.clone());
        let (span, stores, config) = (consumer.span(), Arc::clone(stores), Arc::clone(config));
        let every = consumer.poll_interval(&config);
        let settling = repeat(
            cancel.clone(),
            every,
            wait,
            move || {
                let (consumer, stores, config) = (
                    Arc::clone(&consumer),
                    Arc::clone(&stores),
                    Arc::clone(&config),
                );
                let is_watched = *watched.borrow() > 0;
                async move { consumer.settle_pass(&stores, &config, is_watched).await }
            },
            move |ended| {
                failures.record_now(&key, ended);
                if let Some(passed) = &passed {
                    passed.send_replace(());
                }
            },
        );
        let cancel = cancel.clone();
        tracker.spawn(
            async move {
                // A page can open before the staggered start has reached this consumer.
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = tokio::time::sleep(start) => (),
                    Ok(_) = pages.wait_for(|&count| count > 0), if follows_pages => (),
                }
                settling.await;
            }
            .instrument(span),
        );
    }
}

/// The loops [`run`] starts for a set of roles, apart from the monitor runner.
struct LoopSet {
    /// One per harness or connector and raw table its normalizers read.
    scans: Vec<Scan>,
    /// Each runs a settle loop.
    consumers: Vec<Arc<LinkConsumer>>,
    /// One per consumer, table and pass.
    cursors: Vec<LinkCursor>,
}

impl LoopSet {
    fn settle_loops(&self) -> Box<[SettleLoop]> {
        self.consumers
            .iter()
            .map(|consumer| consumer.settle_loop())
            .collect()
    }

    /// The loops of `harnesses` and `connectors`, whose scans send their progress on `live`, and
    /// whose scan passes each pass over at most `blocks_max` blocks.
    fn new(
        harnesses: &[Arc<dyn Harness>],
        connectors: &[Box<dyn Connector>],
        live: &broadcast::Sender<LiveEvent>,
        blocks_max: NonZeroU64,
        counters: &counter::Counters,
    ) -> Self {
        let consumers = link_consumers(harnesses, connectors, live, counters);
        Self {
            scans: scans(harnesses, connectors, live, blocks_max),
            cursors: consumers
                .iter()
                .flat_map(LinkCursor::for_consumer)
                .collect(),
            consumers,
        }
    }

    /// Follow deletions and publish the stored copies before each scan advances.
    fn follow(
        self,
        runner: Runner,
        deletions: &Arc<Deletions>,
        listeners: &Listeners,
        counters: &counter::Counters,
    ) -> (CursorLoops, Vec<Arc<LinkConsumer>>) {
        let scans = self
            .scans
            .into_iter()
            .map(|scan| scan.with_deletions(deletions).with_counters(counters))
            .collect();
        listeners.open_feeds.send_replace(0);
        (
            CursorLoops::new(
                scans,
                self.cursors,
                runner,
                Arc::clone(&listeners.delivery_notice),
                listeners.open_feeds.subscribe(),
            ),
            self.consumers,
        )
    }

    /// The actual scan readers' immutable input metadata, in stable order.
    fn normalizer_inputs(&self) -> Box<[NormalizerInput]> {
        self.scans
            .iter()
            .flat_map(Scan::normalizer_inputs)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect()
    }
}

/// One scan per harness of `harnesses` or connector of `connectors` and raw table its normalizers
/// read, passing over at most `blocks_max` blocks at once.
fn scans(
    harnesses: &[Arc<dyn Harness>],
    connectors: &[Box<dyn Connector>],
    live: &broadcast::Sender<LiveEvent>,
    blocks_max: NonZeroU64,
) -> Vec<Scan> {
    let owned = harnesses
        .iter()
        .flat_map(|harness| Scan::for_harness(harness, live, blocks_max));
    let connected = connectors
        .iter()
        .flat_map(|connector| Scan::for_connector(&**connector, live, blocks_max));
    owned.chain(connected).collect()
}

/// Every linker of `harnesses` and `connectors`, each with the owner whose rows it queues, and
/// core's consumers, which tell `live` the sessions they store, when a harness runs.
fn link_consumers(
    harnesses: &[Arc<dyn Harness>],
    connectors: &[Box<dyn Connector>],
    live: &broadcast::Sender<LiveEvent>,
    counters: &counter::Counters,
) -> Vec<Arc<LinkConsumer>> {
    let owned = harnesses
        .iter()
        .map(|harness| (ExtId::from(&harness.def().kind), harness.linkers()))
        .chain(
            connectors
                .iter()
                .map(|connector| (connector.id().clone(), connector.linkers())),
        );
    owned
        .flat_map(|(owner, linkers)| {
            linkers.into_iter().map(move |linker| {
                Arc::new(LinkConsumer::Linker {
                    linker: linker.into(),
                    owner: owner.clone(),
                })
            })
        })
        // Core's consumers store what harnesses' rows hold, so a server without one stores none.
        .chain(
            (!harnesses.is_empty())
                .then(|| {
                    LinkConsumer::core()
                        .map(|consumer| Arc::new(consumer.with_live(live).with_counters(counters)))
                })
                .into_iter()
                .flatten(),
        )
        .collect()
}

/// Serves the API on one listener and the admin API on the other until `cancel` fires; either
/// failing fires it, which stops the other and the loops. The loops and `live` hold the only
/// live-feed senders, so once both are done every live feed ends and the graceful shutdown can
/// finish.
async fn serve(
    app: Arc<App>,
    listeners: Listeners,
    live: broadcast::Sender<LiveEvent>,
    cancel: &CancellationToken,
) -> Result<(), ServerError> {
    let Listeners {
        states: _,
        api,
        admin,
        sign_in_key,
        delivery_notice: _,
        open_feeds: _,
        deleted_sessions: _,
        restore_pending: _,
        unread_paths: _,
    } = listeners;
    let (shutdown, admin_shutdown) = (cancel.clone(), cancel.clone());
    let api_router = sign_in::api_behind_sign_in(router(Arc::clone(&app)), &sign_in_key);
    let admin_router = sign_in::behind_sign_in(replay::router(app), &sign_in_key);
    let (served, admin_served) = tokio::join!(
        async {
            let served = axum::serve(api, api_router)
                .with_graceful_shutdown(async move {
                    shutdown.cancelled().await;
                    drop(live);
                })
                .await;
            cancel.cancel();
            served
        },
        async {
            let served = axum::serve(admin, admin_router)
                .with_graceful_shutdown(async move { admin_shutdown.cancelled().await })
                .await;
            cancel.cancel();
            served
        },
    );
    served.map_err(ServerError::Serve)?;
    admin_served.map_err(ServerError::ServeAdmin)
}

/// What the API handlers share.
pub(crate) struct App {
    pub(crate) counters: counter::Counters,
    usage_reads: Arc<Semaphore>,
    /// How other devices reach this server.
    serve: notifications::Serve,
    shutdown: CancellationToken,
    /// Wakes delivery when a page releases an unanswered wait or a destination changes.
    notify_waits: tokio::sync::Notify,
    /// The local agent's tenant and latest in-memory snapshot.
    states: states::LocalStates,
    pub(crate) stores: Arc<Stores>,
    tenants: Arc<dyn TenantResolver>,
    pub(crate) registry: Registry,
    /// The zones a metric query may cut its buckets in.
    pub(crate) time_zones: Arc<TimeZones>,
    /// The cursors this server runs; lag sums only these.
    pub(crate) running: Arc<[CursorKey]>,
    /// The settle loop of each link consumer this server runs, which the lag reports beside the
    /// cursors.
    pub(crate) settle_loops: Box<[SettleLoop]>,
    /// The actual scan readers' declared inputs, independent of their shared lag state.
    pub(crate) normalizer_inputs: Box<[NormalizerInput]>,
    /// The running loops whose latest pass failed.
    pub(crate) failures: Arc<Failures>,
    /// Each stream's newest raw row, kept across lag requests.
    pub(crate) freshness: Freshness,
    /// The live feed's newest events, which each subscriber starts from.
    pub(crate) live: Arc<LiveFeed>,
    /// The number of open live feeds ([`Listeners::open_feeds`]).
    pub(crate) open_feeds: watch::Sender<usize>,
    /// The harnesses this server runs, whose detection `GET /harnesses` reports, whose declared
    /// surfaces and sources give the lag its stream roles, and whose ids place a purged secret's
    /// records in sessions.
    pub(crate) harnesses: Arc<[Arc<dyn Harness>]>,
    /// The connectors this server runs, whose normalizers re-derive a purged secret's records of
    /// their streams.
    pub(crate) connectors: Arc<[Box<dyn Connector>]>,
    /// The harnesses and connectors this server runs, by id, which `scry replay --owner` names.
    pub(crate) owners: Box<[ExtId]>,
    /// What each harness's detection reads about this host; the lag builds each harness's
    /// sources under its roots for their stream roles.
    pub(crate) host: HostContext,
    /// The files and folders the agent of this process can't read now.
    pub(crate) unread_paths: UnreadPaths,
    /// The server's build ([`ServerConfig::build`]).
    pub(crate) build: Option<Build>,
    /// When the server deletes sessions ([`ServerConfig::delete_sessions_after_days`]).
    pub(crate) expiry: Option<SessionExpiry>,
    /// The deleted sessions.
    pub(crate) deletions: Arc<Deletions>,
    /// The re-price pass a price or model-alias edit marks pending.
    pub(crate) pending_reprice: PendingReprice,
    /// The gate a monitor backtest holds while it replays: one backtest at a time, so backtests
    /// hold at most one of the readers' shared turns.
    pub(crate) backtests: Semaphore,
    /// Activity summaries currently being computed for dashboard readers.
    activity: api::sessions::activity::Reads,
    /// What the answers to status lines share.
    status_line: api::status_line::Shared,
}

impl App {
    /// The caller's tenant: the only source of `tenant_id`.
    pub(crate) async fn tenant(&self, caller: Caller) -> Result<TenantId, Problem> {
        let Caller(principal) = caller;
        self.tenants
            .resolve(principal)
            .await
            .map_err(Problem::internal)
    }

    /// The caller's tenant, refused unless the site's readers read it: a read as a reader takes
    /// its tenant from their profile, never from the caller.
    pub(crate) async fn reader_tenant(&self, caller: Caller) -> Result<TenantId, Problem> {
        let tenant = self.tenant(caller).await?;
        self.stores
            .clickhouse
            .check_reader_tenant(tenant)
            .await
            .map_err(Problem::internal)?;
        Ok(tenant)
    }

    /// [`Self::reader_tenant`], refused first unless the caller holds the content permission,
    /// which every read of a `core_content_*` table needs.
    pub(crate) async fn content_reader_tenant(&self, caller: Caller) -> Result<TenantId, Problem> {
        caller.require_content_permission()?;
        self.reader_tenant(caller).await
    }
}

/// The API under `/api/v0`, behind the `Host` check, MCP at `/mcp`, and the web app on every
/// other path, each compressed when the request accepts it, except the live feed.
pub(crate) fn router(app: Arc<App>) -> Router {
    api_routes()
        .layer(middleware::from_fn(host::local_host))
        .merge(mcp::routes())
        .fallback(web::web)
        // The default predicate leaves `text/event-stream` unencoded, so the live feed streams.
        .layer(CompressionLayer::new())
        .with_state(app)
}

/// The API's routes under `/api/v0`.
fn api_routes() -> Router<Arc<App>> {
    Router::new()
        .route(
            "/api/v0/openapi.json",
            get(|| async { axum::Json(openapi()) }),
        )
        .route("/api/v0/health", get(health::health))
        .route("/api/v0/pipeline/lag", get(pipeline::lag))
        .route("/api/v0/pipeline/replays", get(pipeline::replays))
        .route("/api/v0/pipeline/links", get(pipeline::links))
        .route(
            "/api/v0/pipeline/history-import",
            get(pipeline::history_import),
        )
        .route("/api/v0/metrics", get(metrics::list_metrics))
        .route("/api/v0/metrics/compile", post(monitors::compile_metric))
        .route("/api/v0/metrics/{metric_id}", get(metrics::metric))
        .route("/api/v0/live", get(live::live))
        .route("/api/v0/sessions/states", get(states::session_states))
        .route("/api/v0/status-line", get(api::status_line::status_line))
        .route(
            "/api/v0/monitors",
            get(monitors::list_monitors).post(monitors::create_monitor),
        )
        .route("/api/v0/query", post(monitors::run_query))
        .route(
            "/api/v0/monitors/backtest",
            post(monitors::backtest::backtest_monitor),
        )
        .route("/api/v0/schema", get(sql_schema::describe_schema))
        .route(
            "/api/v0/monitors/{monitor_id}",
            put(monitors::update_monitor)
                .patch(monitors::patch_monitor)
                .delete(monitors::delete_monitor),
        )
        .route(
            "/api/v0/monitors/{monitor_id}/runs",
            get(monitors::list_runs),
        )
        .route(
            "/api/v0/monitors/{monitor_id}/matches",
            get(monitors::match_history::list_matches),
        )
        .route(
            "/api/v0/monitors/{monitor_id}/changes",
            get(monitors::list_changes),
        )
        .route(
            "/api/v0/monitors/{monitor_id}/reset",
            post(monitors::reset_monitor),
        )
        .route("/api/v0/alerts", get(monitors::list_alerts))
        .route("/api/v0/monitors/activity", get(monitors::list_activity))
        .route(
            "/api/v0/prices",
            get(api::usage_cost::list_prices).post(api::usage_cost::create_price),
        )
        .route(
            "/api/v0/model-aliases",
            get(api::usage_cost::list_model_aliases).post(api::usage_cost::create_model_alias),
        )
        .route(
            "/api/v0/people",
            get(api::usage_cost::list_people).post(api::usage_cost::create_person),
        )
        .route(
            "/api/v0/usage/sessions",
            get(api::usage_cost::costliest_sessions),
        )
        .route("/api/v0/usage/work", get(api::usage_cost::work_costs))
        .route("/api/v0/usage/figures", get(api::usage_cost::usage_figures))
        .route("/api/v0/usage/total", get(api::usage_total::usage_total))
        .route(
            "/api/v0/people/{person_id}",
            get(api::usage_cost::get_person)
                .put(api::usage_cost::put_person)
                .delete(api::usage_cost::delete_person),
        )
        .route(
            "/api/v0/shared-accounts",
            get(api::usage_cost::get_shared_accounts).put(api::usage_cost::put_shared_accounts),
        )
        .route("/api/v0/quota/route-hint", get(api::quota::route_hint))
        .route("/api/v0/quota/extra-usage", get(api::quota::extra_usage))
        .merge(api::sessions::routes())
        .route("/api/v0/sessions.csv", get(api::export::sessions_csv))
        .route("/api/v0/usage.csv", get(api::export::usage_csv))
        .merge(attention_routes())
        .route("/api/v0/tools/error-groups", get(api::tools::error_groups))
        .route("/api/v0/changes", get(api::changes::change_markers))
        .route("/api/v0/harnesses", get(api::pipeline_health::harnesses))
        .route("/api/v0/uncounted", get(api::pipeline_health::uncounted))
        .route("/api/v0/purges", get(purge::list_purges))
        .route("/api/v0/purges/sessions", post(purge::purge_session))
        .route("/api/v0/purges/secrets", post(purge::purge_secret))
        .route("/api/v0/purges/{purge_id}", get(purge::get_purge))
}

/// attention's routes: the inbox, and a person's acknowledgements and mutes.
fn attention_routes() -> Router<Arc<App>> {
    Router::new()
        .route(
            "/api/v0/sessions/{session_id}/looked",
            post(api::attention::looked),
        )
        .route("/api/v0/attention/inbox", get(api::attention::inbox))
        .route(
            "/api/v0/attention/acknowledgements",
            post(api::attention::acknowledge).delete(api::attention::withdraw_acknowledgement),
        )
        .route(
            "/api/v0/attention/mutes",
            get(api::attention::list_mutes)
                .post(api::attention::mute)
                .delete(api::attention::unmute),
        )
        .route(
            "/api/v0/notifications",
            get(notifications::get_notifications).post(notifications::add_destination),
        )
        .route(
            "/api/v0/notifications/{destination_id}",
            axum::routing::put(notifications::put_notifications)
                .delete(notifications::delete_notifications),
        )
        .route(
            "/api/v0/notifications/page",
            put(notifications::session_page),
        )
        .route(
            "/api/v0/notifications/snooze",
            post(notifications::snooze_wait),
        )
        .route(
            "/api/v0/notifications/test",
            post(notifications::test_notifications),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_api_and_attention_routers_both_register_routes() {
        assert!(api_routes().has_routes());
        assert!(attention_routes().has_routes());
    }

    #[test]
    fn core_consumers_run_only_with_a_harness_even_if_it_has_no_linker() {
        let (live, _) = broadcast::channel(1);
        assert!(link_consumers(&[], &[], &live, &counter::Counters::default()).is_empty());

        let harness = Arc::new(fixtures::Installed::new(None));
        let consumers = link_consumers(&[harness], &[], &live, &counter::Counters::default());
        assert!(
            consumers
                .iter()
                .map(|consumer| consumer.id())
                .eq(LinkConsumer::core().iter().map(LinkConsumer::id))
        );
    }

    #[test]
    fn the_input_inventory_keeps_every_actual_scan_and_its_live_cursor_in_stable_order() {
        let normalizers: [Arc<dyn scry_pipeline::Normalizer>; 2] =
            [("test.z", "synthetic.z", 7), ("test.a", "synthetic.a", 3)].map(
                |(id, stream, version)| -> Arc<dyn scry_pipeline::Normalizer> {
                    let mut normalizer = crate::fixtures::SessionEnds::new(
                        id.parse().expect("a valid normalizer"),
                        stream.parse().expect("a valid stream"),
                    );
                    normalizer.version = version;
                    Arc::new(normalizer)
                },
            );
        let (live, _) = broadcast::channel(1);
        let owner: scry_schema::ExtId = "test.connector".parse().expect("a valid id");
        let loops = LoopSet {
            scans: Scan::for_connector_normalizers(&owner, &normalizers, &live, NonZeroU64::MIN),
            consumers: Vec::new(),
            cursors: Vec::new(),
        };
        let inputs = loops.normalizer_inputs();
        assert_eq!(
            inputs.as_ref(),
            &[
                NormalizerInput {
                    id: "test.a".into(),
                    version: 3,
                    table: "raw_otel_logs".into(),
                    streams: ["synthetic.a".into()].into(),
                    scan_consumer: "test.connector/scan".into(),
                    scan_version: None,
                },
                NormalizerInput {
                    id: "test.z".into(),
                    version: 7,
                    table: "raw_otel_logs".into(),
                    streams: ["synthetic.z".into()].into(),
                    scan_consumer: "test.connector/scan".into(),
                    scan_version: None,
                },
            ]
        );
        let cursors = running_cursors(&loops.scans, &loops.cursors);
        for input in inputs {
            assert!(cursors.iter().any(|key| {
                key.consumer() == input.scan_consumer.as_ref()
                    && key.version() == input.scan_version
                    && key.source_table() == input.table.as_ref()
            }));
        }
    }

    #[test]
    fn every_api_operation_documents_the_host_refusal_and_the_admin_one_its_own() {
        let doc = serde_json::to_value(openapi()).expect("the document serializes");
        let paths = doc["paths"].as_object().expect("paths");
        let refusals: Vec<(&str, &str, &str)> = paths
            .iter()
            .flat_map(|(path, item)| {
                let item = item.as_object().expect("a path item");
                item.iter().map(move |(method, operation)| {
                    let refusal = operation["responses"]["400"]["description"]
                        .as_str()
                        .unwrap_or_default();
                    (path.as_str(), method.as_str(), refusal)
                })
            })
            .collect();
        assert!(refusals.len() > 30, "{refusals:?}");
        for (path, method, refusal) in refusals {
            let expected = if path == "/api/v0/admin/replay" {
                "The `Host` isn't loopback, or the body isn't a replay request"
            } else if path == "/api/v0/pipeline/lag" {
                "The `Host` isn't this machine's or its tailnet's"
            } else if path == "/api/v0/purges/sessions" {
                "The body isn't a session purge request, or the `Host` isn't this machine's or \
                 its tailnet's"
            } else {
                assert!(
                    refusal.ends_with("the `Host` isn't this machine's or its tailnet's")
                        || refusal == "The `Host` isn't this machine's or its tailnet's",
                    "{method} {path}: {refusal}"
                );
                continue;
            };
            assert_eq!(refusal, expected, "{method} {path}");
        }
    }
}
