//! `GET /api/v0/pipeline/lag`: lag, freshness, replays and where record counts start,
//! `GET /api/v0/pipeline/replays`: the replay runs, newest first, `GET /api/v0/pipeline/links`: link
//! health, and `GET /api/v0/pipeline/history-import`: how much of the history found the pages show.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::State;
use chrono::{DateTime, TimeDelta, Utc};
use scry_query::relinked_units_query;
use scry_schema::{RawTable, StreamName, TenantId};
use scry_store::server::pipeline_health::HistoryProgress;
use scry_store::{ClickHouse, ClickHouseError, CoveredBlocks, SourceTable};
use serde::Serialize;
use tokio::sync::Mutex;
use tracing::instrument;
use utoipa::ToSchema;

use crate::api::pipeline_health::{StreamRole, stream_roles};
use crate::api::{IdPage, PageParams, Params, next_page};
use crate::caller::Caller;
use crate::failures::{LoopKey, SettleLoop, error_chain};
use crate::replay::ReplayRun;
use crate::{App, Problem, Stores};

/// The pipeline's progress: how far behind the readers are, how recent the data is, and which
/// replays run. Computed from `cursors` and the tables, with no time filter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct PipelineLag {
    /// Rows past the `done_hi` of every cursor of a running version (a backfill cursor's up to
    /// its stop), summed over the cursors whose rows could be read. Reads 0 when ingestion has
    /// stopped, so read it with `freshness`.
    pub(crate) lag_rows: u64,
    /// Each cursor's lag.
    pub(crate) cursors: Vec<CursorLag>,
    /// Each link consumer's settle loop, which links or stores the units its cursors queue and
    /// has no cursor of its own, by consumer and version.
    pub(crate) settle_loops: Vec<SettleLoopHealth>,
    /// The configured normalizers' declared inputs and shared live scan cursor identities.
    pub(crate) normalizer_inputs: Box<[NormalizerInput]>,
    /// The newest raw row per stream, as of each raw table's last successful read.
    pub(crate) freshness: Vec<StreamFreshness>,
    /// Each raw table whose new rows couldn't be read this time, so its streams' times may be
    /// older than its rows; empty when every read succeeded.
    pub(crate) freshness_errors: Vec<TableReadError>,
    /// The replay runs that haven't ended, oldest first.
    pub(crate) replays: Vec<ReplayRun>,
    /// The newest record time of the oldest row counting the caller's records by outcome, which a
    /// normalize pass or a replay wrote: within an hour after the earliest record counted, since
    /// a row counts one hour's records. `pipeline.record_outcomes` and the metrics built on it
    /// count no row before it. Null before any is counted.
    #[schema(required = true)]
    pub(crate) counting_start: Option<DateTime<Utc>>,
}

/// One running normalizer's declared inputs of one raw table, with its shared live scan.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, ToSchema)]
pub(crate) struct NormalizerInput {
    /// The normalizer's identity.
    pub(crate) id: Box<str>,
    /// Its normalization contract version, independent of its scan's version.
    pub(crate) version: u32,
    /// The raw table it reads.
    pub(crate) table: Box<str>,
    /// Its declared input streams in that table, sorted and distinct.
    pub(crate) streams: Box<[Box<str>]>,
    /// The consumer of its shared live scan cursor, as `cursors` identifies it.
    pub(crate) scan_consumer: Box<str>,
    /// The shared scan cursor's version; null for an unversioned scan.
    #[schema(required = true)]
    pub(crate) scan_version: Option<u32>,
}

/// A linker version's live cursor, or the backfill cursor replaying its history.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CursorPass {
    /// Reads new blocks.
    Live,
    /// Replays the blocks below the live cursor's start, then stops.
    Backfill,
}

/// One cursor's lag.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct CursorLag {
    /// A harness's or connector's scan's `<owner>/scan`, or the linker's id.
    pub(crate) consumer: String,
    /// Its version; null for a scan, which has none.
    #[schema(required = true)]
    pub(crate) version: Option<u32>,
    /// The table it reads.
    pub(crate) table: String,
    /// Which of a linker version's two cursors; always `live` for the others.
    pub(crate) pass: CursorPass,
    /// Rows past its `done_hi`, up to its stop for a backfill cursor; null when they couldn't be
    /// read, and `rows_error` says why.
    #[schema(required = true)]
    pub(crate) rows: Option<u64>,
    /// Why its rows couldn't be read, with the causes; null whenever `rows` is set.
    #[schema(required = true)]
    pub(crate) rows_error: Option<String>,
    /// When its passes started failing; null while its latest finished pass succeeded or before
    /// any pass has finished.
    #[schema(required = true)]
    pub(crate) failing_since: Option<DateTime<Utc>>,
    /// The latest failed pass's error, with its causes; null whenever `failing_since` is.
    #[schema(required = true)]
    pub(crate) last_error: Option<String>,
}

/// A link consumer version's settle loop.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct SettleLoopHealth {
    /// The consumer: a harness's or connector's linker, or one of core's consumers.
    pub(crate) consumer: String,
    /// Its version.
    pub(crate) version: u32,
    /// When its passes started failing; null while its latest finished pass succeeded or before
    /// any pass has finished.
    #[schema(required = true)]
    pub(crate) failing_since: Option<DateTime<Utc>>,
    /// The latest failed pass's error, with its causes, such as the last unit that failed to
    /// link; null whenever `failing_since` is.
    #[schema(required = true)]
    pub(crate) last_error: Option<String>,
}

/// A raw table whose read failed, and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct TableReadError {
    /// The table.
    pub(crate) table: String,
    /// The read's error, with its causes.
    pub(crate) error: String,
}

/// The newest raw row of one stream, and what the stream carries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct StreamFreshness {
    /// The stream.
    pub(crate) stream: String,
    /// The time of its newest raw row.
    pub(crate) newest: DateTime<Utc>,
    /// What it carries, by the surface or source of a running harness that declares it; null when
    /// none does, as for a connector's stream or a source the config turned off.
    #[schema(required = true)]
    pub(crate) role: Option<StreamRole>,
}

/// What a freshness read found.
pub(crate) struct FreshnessRead {
    /// The time of the newest raw row of each stream.
    pub(crate) streams: BTreeMap<StreamName, DateTime<Utc>>,
    /// Each raw table that couldn't be read this time.
    pub(crate) errors: Vec<TableReadError>,
}

/// The newest raw row's time per tenant and stream, kept for each raw table and extended on
/// each read by only the blocks inserted since the last.
#[derive(Debug, Default)]
pub(crate) struct Freshness {
    tables: Mutex<BTreeMap<RawTable, TableFreshness>>,
}

/// The newest row's time per tenant and stream in one raw table, known for every covered block.
type TableFreshness = CoveredBlocks<BTreeMap<(TenantId, StreamName), DateTime<Utc>>>;

impl Freshness {
    /// The newest raw row of each of `tenant`'s streams, and each raw table whose read failed. A
    /// table whose new blocks can't be read keeps what its last successful read found, and every
    /// table does when the heads can't be read.
    pub(crate) async fn read(&self, clickhouse: &ClickHouse, tenant: TenantId) -> FreshnessRead {
        // Held across the reads, so concurrent requests wait for one read. A failed read goes in
        // the answer, not the log (crates/STYLE.md Tracing 5).
        let mut tables = self.tables.lock().await;
        let unread = |raw: RawTable, err: &ClickHouseError| TableReadError {
            table: raw.as_str().to_owned(),
            error: error_chain(err),
        };
        let heads = match clickhouse.read_heads().await {
            Ok(heads) => heads,
            Err(err) => {
                let errors = RawTable::ALL.iter().map(|&raw| unread(raw, &err)).collect();
                let streams = Self::streams(&tables, tenant);
                drop(tables);
                return FreshnessRead { streams, errors };
            }
        };
        let mut errors = Vec::new();

        // Updated in place: a table's covered blocks move only once its new blocks' times have
        // merged, so a failed read leaves every table true up to its own. A table the heads no
        // longer show drops out, and a recreated one starts over from block 1.
        tables.retain(|&raw, _| heads.get(SourceTable::Raw(raw)).is_some());
        for &raw in RawTable::ALL {
            let Some(head) = heads.get(SourceTable::Raw(raw)) else {
                continue;
            };
            let table = tables
                .entry(raw)
                .or_insert_with(|| TableFreshness::new(head.uuid));
            if let Some(blocks) = table.uncovered(head) {
                match clickhouse.read_newest_times(raw, blocks).await {
                    Ok(times) => {
                        // A maximum, so the new blocks' newest merge with the earlier ones by max.
                        table.cover(blocks, |known| {
                            for (key, newest) in times {
                                let known = known.entry(key).or_insert(newest);
                                *known = (*known).max(newest);
                            }
                        });
                    }
                    Err(err) => errors.push(unread(raw, &err)),
                }
            }
        }
        let streams = Self::streams(&tables, tenant);
        drop(tables);
        FreshnessRead { streams, errors }
    }

    /// The time of the newest raw row of each of `tenant`'s streams in `tables`: a stream in
    /// several raw tables is as fresh as its newest row in any.
    fn streams(
        tables: &BTreeMap<RawTable, TableFreshness>,
        tenant: TenantId,
    ) -> BTreeMap<StreamName, DateTime<Utc>> {
        let mut streams: BTreeMap<&StreamName, DateTime<Utc>> = BTreeMap::new();
        for ((row_tenant, stream), &newest) in tables.values().flat_map(CoveredBlocks::known) {
            if *row_tenant == tenant {
                let known = streams.entry(stream).or_insert(newest);
                *known = (*known).max(newest);
            }
        }
        streams
            .into_iter()
            .map(|(stream, newest)| (stream.clone(), newest))
            .collect()
    }
}

/// The linking stage's state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct LinkHealth {
    /// Units waiting to settle: distinct (tenant, unit kind, unit) in the link queue, however
    /// many linkers queue each.
    pub(crate) units_queued: u64,
    /// Units linked again after late rows.
    pub(crate) units_relinked: u64,
}

/// How long ago a session began, or a call was made, for it to be history. A session in use is
/// found and priced within minutes of its records arriving, so none is ever counted as waiting.
const HISTORY_AGE: TimeDelta = TimeDelta::hours(1);

/// The most unready sessions the pages pass over without a word, in an install of any size: the
/// last few of an import, or one that keeps failing, which its settle loop's `last_error` tells.
const ORDINARY_UNREADY_MAX: u64 = 5;

/// How much of the history found so far the pages show in full. History is the sessions that
/// began over an hour ago, subagents' included.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct HistoryImport {
    /// Whether enough history isn't ready for the pages' totals to be partial: more than 5
    /// sessions, or more than a tenth of them in an install with fewer than 50.
    pub(crate) is_importing: bool,
    /// Whether the import waits, storing no more sessions, until Docker's disk has more space
    /// free.
    pub(crate) is_waiting_for_disk: bool,
    /// The sessions whose facts and steps are stored and whose calls are priced. One stored before
    /// counts while a replay stores it again, since the pages keep its old rows until then.
    pub(crate) sessions_ready: u64,
    /// Every session found, which grows while records are still being read.
    pub(crate) sessions_total: u64,
}

impl HistoryImport {
    fn new(progress: HistoryProgress, is_waiting_for_disk: bool) -> Self {
        let HistoryProgress {
            sessions,
            sessions_unready,
        } = progress;
        Self {
            is_importing: sessions_unready > ORDINARY_UNREADY_MAX.min(sessions / 10),
            is_waiting_for_disk,
            sessions_ready: sessions - sessions_unready,
            sessions_total: sessions,
        }
    }
}

/// A page of replay runs, ended or not.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct ReplayPage {
    /// The runs of every trigger, newest first.
    pub(crate) items: Vec<ReplayRun>,
    /// The next page's token; null after the last page.
    #[schema(required = true)]
    pub(crate) next_page_token: Option<String>,
}

/// Lists the replay runs, newest first, each with the caller's session it replays now.
#[utoipa::path(
    get,
    path = "/api/v0/pipeline/replays",
    params(PageParams),
    responses(
        (status = 200, description = "A page of replay runs", body = ReplayPage),
        (status = 400, description = "A parameter doesn't parse", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "Postgres didn't answer", body = Problem, content_type = "application/problem+json"),
    )
)]
#[instrument(name = "query", skip_all, fields(route = "pipeline_replays"))]
pub(crate) async fn replays(
    State(app): State<Arc<App>>,
    caller: Caller,
    Params(page): Params<PageParams>,
) -> Result<axum::Json<ReplayPage>, Problem> {
    let tenant = app.tenant(caller).await?;
    let page = IdPage::parse(&page)?;
    let mut runs = app
        .stores
        .postgres
        .read_newest_replays(page.before, page.limit + 1)
        .await
        .map_err(Problem::internal)?;
    Ok(axum::Json(ReplayPage {
        next_page_token: next_page(&mut runs, page.limit).map(|last| last.row_id.to_string()),
        items: runs
            .into_iter()
            .map(|run| ReplayRun::new(run, tenant))
            .collect(),
    }))
}

/// Reports lag, freshness, replays and where record counts start.
#[utoipa::path(
    get,
    path = "/api/v0/pipeline/lag",
    responses(
        (status = 200, description = "Lag, freshness, replays and counting's start", body = PipelineLag),
        (status = 500, description = "A store didn't answer", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
#[instrument(name = "query", skip_all, fields(route = "pipeline_lag"))]
pub(crate) async fn lag(
    State(app): State<Arc<App>>,
    caller: Caller,
) -> Result<axum::Json<PipelineLag>, Problem> {
    let tenant = app.tenant(caller).await?;
    let Stores {
        clickhouse,
        postgres,
    } = &*app.stores;

    // Lag: rows past each running cursor.
    let rows = postgres
        .cursors(&app.running)
        .await
        .map_err(Problem::internal)?;
    let mut cursors = Vec::with_capacity(rows.len());
    for row in rows {
        let key = row.key();
        // One cursor's failed read leaves the others' answers standing; the answer names it.
        let (rows, rows_error) = match clickhouse
            .rows_after(key.table(), row.done_hi(), row.stop_hi())
            .await
        {
            Ok(rows) => (Some(rows), None),
            Err(err) => (None, Some(error_chain(&err))),
        };
        // A `LoopKey` owns its cursor key, so the lookup clones this one.
        let run = app.failures.get(&LoopKey::Cursor(key.clone()));
        cursors.push(CursorLag {
            consumer: key.consumer().into_owned(),
            version: key.version(),
            table: key.source_table().to_owned(),
            pass: key.pass().into(),
            rows,
            rows_error,
            failing_since: run.as_ref().map(|run| run.since),
            last_error: run.map(|run| run.error),
        });
    }
    cursors.sort_unstable_by(|a, b| {
        (&a.consumer, a.version, &a.table, a.pass).cmp(&(&b.consumer, b.version, &b.table, b.pass))
    });

    // Settle loops: each consumer's failing run, which no cursor's covers.
    let mut settle_loops: Vec<SettleLoopHealth> = app
        .settle_loops
        .iter()
        .map(|settle| {
            let SettleLoop { id, version } = settle;
            let run = app.failures.get(&LoopKey::Settle(settle.clone()));
            SettleLoopHealth {
                consumer: id.to_string(),
                version: *version,
                failing_since: run.as_ref().map(|run| run.since),
                last_error: run.map(|run| run.error),
            }
        })
        .collect();
    settle_loops.sort_unstable_by(|a, b| (&a.consumer, a.version).cmp(&(&b.consumer, b.version)));

    // Freshness: the tenant's newest raw row per stream, with the role its harness declares.
    let FreshnessRead {
        streams,
        errors: freshness_errors,
    } = app.freshness.read(clickhouse, tenant).await;
    let roles = stream_roles(
        app.harnesses.iter().map(|harness| &**harness),
        &app.host.roots,
    );
    let freshness = streams
        .into_iter()
        .map(|(stream, newest)| StreamFreshness {
            role: roles.get(&stream).copied(),
            stream: stream.to_string(),
            newest,
        })
        .collect();

    // Counting start: where the record counts by outcome begin.
    let counting_start = clickhouse
        .read_counting_start(tenant)
        .await
        .map_err(Problem::internal)?;

    // Replays: the runs that haven't ended, each with the caller's session it replays.
    let replays = postgres
        .read_unfinished_replays()
        .await
        .map_err(Problem::internal)?
        .into_iter()
        .map(|run| ReplayRun::new(run, tenant))
        .collect();

    Ok(axum::Json(PipelineLag {
        lag_rows: cursors.iter().filter_map(|cursor| cursor.rows).sum(),
        cursors,
        settle_loops,
        normalizer_inputs: app.normalizer_inputs.clone(),
        freshness,
        freshness_errors,
        replays,
        counting_start,
    }))
}

/// Reports the linking stage's state; the rows each linker left unlinked are the
/// `pipeline.unlinked_rows` metric.
///
/// It reads every batch row of the caller's tenant's links, so no page polls it.
#[utoipa::path(
    get,
    path = "/api/v0/pipeline/links",
    responses(
        (status = 200, description = "The units queued and relinked", body = LinkHealth),
        (status = 500, description = "A store didn't answer", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
#[instrument(name = "query", skip_all, fields(route = "pipeline_links"))]
pub(crate) async fn links(
    State(app): State<Arc<App>>,
    caller: Caller,
) -> Result<axum::Json<LinkHealth>, Problem> {
    let tenant = app.tenant(caller).await?;
    let Stores {
        clickhouse,
        postgres,
    } = &*app.stores;
    let units_relinked = clickhouse
        .fetch_relinked(&relinked_units_query(tenant))
        .await
        .map_err(Problem::internal)?
        .iter()
        .map(|count| count.units)
        .sum();
    let units_queued = postgres.units_queued().await.map_err(Problem::internal)?;
    Ok(axum::Json(LinkHealth {
        units_queued,
        units_relinked,
    }))
}

/// Reports whether old sessions are still being imported, and how many are ready.
///
/// It counts the tenant's sessions by the keys of the tables that hold them, so pages poll it.
#[utoipa::path(
    get,
    path = "/api/v0/pipeline/history-import",
    responses(
        (status = 200, description = "How much of the history is ready", body = HistoryImport),
        (status = 500, description = "A store didn't answer", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
#[instrument(name = "query", skip_all, fields(route = "pipeline_history_import"))]
pub(crate) async fn history_import(
    State(app): State<Arc<App>>,
    caller: Caller,
) -> Result<axum::Json<HistoryImport>, Problem> {
    let tenant = app.tenant(caller).await?;
    Ok(axum::Json(read_history_import(&app, tenant).await?))
}

#[expect(
    clippy::disallowed_methods,
    reason = "a session's age is judged at the read"
)]
pub(crate) async fn read_history_import(
    app: &App,
    tenant: TenantId,
) -> Result<HistoryImport, Problem> {
    let progress = app
        .stores
        .clickhouse
        .read_history_progress(tenant, Utc::now() - HISTORY_AGE)
        .await
        .map_err(Problem::internal)?;
    let is_waiting_for_disk = app
        .stores
        .postgres
        .is_import_on_low_disk()
        .await
        .map_err(Problem::internal)?;
    Ok(HistoryImport::new(progress, is_waiting_for_disk))
}

impl From<scry_store::CursorPass> for CursorPass {
    fn from(pass: scry_store::CursorPass) -> Self {
        match pass {
            scry_store::CursorPass::Live => Self::Live,
            scry_store::CursorPass::Backfill => Self::Backfill,
        }
    }
}

#[cfg(test)]
mod tests {
    use scry_store::BlockRange;
    use uuid::Uuid;

    use super::*;

    #[test]
    fn freshness_keeps_each_tenant_streams_newest_row_across_tables() {
        let tenant = TenantId::from_uuid(Uuid::from_u128(1));
        let other = TenantId::from_uuid(Uuid::from_u128(2));
        let stream: StreamName = "synthetic.events".parse().expect("a valid stream");
        let logs: StreamName = "synthetic.logs".parse().expect("a valid stream");
        let at = |second| DateTime::from_timestamp(second, 0).expect("a valid time");
        let range = BlockRange::new(1, 1).expect("a single block");
        let mut log_times = TableFreshness::new(Uuid::from_u128(3));
        log_times.cover(range, |known| {
            known.insert((tenant, stream.clone()), at(5));
            known.insert((tenant, logs.clone()), at(2));
        });
        let mut trace_times = TableFreshness::new(Uuid::from_u128(4));
        trace_times.cover(range, |known| {
            known.insert((tenant, stream.clone()), at(3));
            known.insert((other, stream.clone()), at(9));
        });
        let tables = BTreeMap::from([(RawTable::Logs, log_times), (RawTable::Traces, trace_times)]);
        assert_eq!(
            Freshness::streams(&tables, tenant),
            BTreeMap::from([(stream, at(5)), (logs, at(2))])
        );
    }

    #[test]
    fn an_import_is_reported_until_only_an_ordinary_few_sessions_are_unready() {
        for (sessions, sessions_unready, is_importing) in [
            (0, 0, false),
            // A new install's first sessions, before any is ready.
            (1, 1, true),
            (3, 0, false),
            // A tenth of a small install, and no more.
            (30, 4, true),
            (30, 3, false),
            // The same few of a large one, however large it is.
            (5_000, 3_760, true),
            (5_000, 6, true),
            (5_000, 5, false),
        ] {
            assert_eq!(
                HistoryImport::new(
                    HistoryProgress {
                        sessions,
                        sessions_unready,
                    },
                    false,
                ),
                HistoryImport {
                    is_importing,
                    is_waiting_for_disk: false,
                    sessions_ready: sessions - sessions_unready,
                    sessions_total: sessions,
                },
                "{sessions_unready} of {sessions} unready"
            );
        }
    }
}
