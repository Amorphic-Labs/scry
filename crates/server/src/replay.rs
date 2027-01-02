//! Per-session replay: re-normalizes stored history from raw a batch of sessions at a time while
//! every other session stays live. A run starts on demand through the admin listener, its own
//! loopback port that no Tailscale Service fronts, or by itself when a normalizer's version
//! changes; one runner works through every run's steps in turn.

mod readings;

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};
use std::ops::{ControlFlow, RangeInclusive};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::StatusCode;
use axum::middleware;
use axum::routing::{MethodRouter, post};
use axum::{Json, Router};
use chrono::{DateTime, NaiveDate, Utc};
use scry_pipeline::{
    Connector, DeletedSessionsError, DeletionCause, Harness, Linker, Normalizer, RawRecord,
    Related, record_rows, record_session, record_text_session,
};
use scry_schema::{
    CoreRow, CoreTable, EventId, ExtId, LinkerId, PipelineRangeRow, RawRef, RawTable, SessionId,
    StreamName, TableRows, TenantId, Unit, UnitKind,
};
use scry_store::server::purge::{
    DerivedTable, PartitionRewrite, PurgeMatch, PurgeTarget, PurgedTable, RawPlace, SecretMatches,
    SecretPurge, StoredUsage, TablePartition, UnrewrittenPurge, secret_purge_steps,
};
use scry_store::server::replay::{
    BatchScope, BlockRefresh, BlockStep, Bump, ClickHouseDisk, IndexRebuild, IndexedStream,
    LinkedTurns, LockedCursors, NormalizerTable, QueuedBatch, QueuedStep, ReplayId,
    ReplayInsertGroup, ReplayKey, ReplayRun as StoredReplayRun, ReplayScope,
    ReplayStall as StoredStall, ReplayStallKind as StoredStallKind, ReplayTrigger,
    ReplayTriggerKind as StoredTriggerKind, SessionBatch, SessionPurgeStep,
    SessionReplay as StoredSessionReplay, SessionReplayState as StoredSessionReplayState,
    StagedSwap, StreamsUpTo, UnlistedReplay, due_partitions, run_until_first_failure,
};
use scry_store::{
    BlockRange, ClickHouse, ClickHouseError, CursorKey, CursorPass, CursorRow, Enqueue,
    InsertCoreError, Postgres, PostgresError, RAW_READ_BUDGET_BYTES, ReadTimes, SourceTable,
    TableHead, Written,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::{Mutex, OnceCell, Semaphore, SemaphorePermit, broadcast};
use tracing::{debug, info, warn};
use utoipa::ToSchema;
use uuid::Uuid;

pub(crate) use self::readings::Readings;
use crate::api;
use crate::caller::Caller;
use crate::deletions::Deletions;
use crate::expiry::ExpiryError;
use crate::failures::error_chain;
use crate::link::{StoreCallLinesError, store_kept_call_lines};
use crate::live::{LiveEvent, SessionChange, SessionPart};
use crate::normalize::{
    NormalizerCounts, PurgedEvents, map_records, note_purged_writers, range_count_rows,
    run_off_workers, streams_by_table, writers_of,
};
use crate::repeat::Progress;
use crate::scan::{PassBlocks, read_fitting};
use crate::session_index::{SESSION_INDEX_VERSION, session_blocks};
use crate::{App, Problem, ProblemKind, ServerConfig, SignInKey, Stores};
use crate::{expiry, host, link};

/// The target of a replay run's progress events.
///
/// They are its listing, with its step count, and each batch of sessions it replays, with where
/// the batch's time went: debug events, as a library crate's are (`crates/STYLE.md` Tracing 5),
/// which `scry`'s default log filter shows.
pub const REPLAY_PROGRESS: &str = "scry_server::replay::progress";

/// A replay run the server started.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Replay {
    /// The run, the id `scry replay` prints.
    #[schema(value_type = String, format = Uuid)]
    pub id: ReplayKey,
    /// The sessions and groups of blocks it replays; null until the run has listed them.
    #[schema(required = true)]
    pub steps_total: Option<u32>,
}

/// A replay run, as pipeline health and the session API show it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct ReplayRun {
    /// The run, the id `scry replay` printed.
    #[schema(value_type = String, format = Uuid)]
    pub(crate) id: ReplayKey,
    /// What started it.
    pub(crate) trigger: ReplayTriggerKind,
    /// The harness or connector whose records it replays, such as `claude-code` or `scry`; null
    /// for every one.
    #[schema(required = true)]
    pub(crate) owner: Option<String>,
    /// For a version bump, each normalizer whose version changed, empty when none did, as for a
    /// start that only created a scan it lacked; empty for every other trigger. A session whose
    /// step isn't done still shows rows its old version wrote.
    pub(crate) bumps: Vec<NormalizerBump>,
    /// The sessions and groups of blocks it has replayed.
    pub(crate) steps_done: u64,
    /// Its steps; null until it has listed them.
    #[schema(required = true)]
    pub(crate) steps_total: Option<u64>,
    /// When it started.
    pub(crate) started_at: DateTime<Utc>,
    /// When it ended; null while it runs.
    #[schema(required = true)]
    pub(crate) ended_at: Option<DateTime<Utc>>,
    /// Why it stopped advancing; null while it advances.
    #[schema(required = true)]
    pub(crate) stall: Option<ReplayStall>,
    /// The caller's session first in its run's queue of the batch it is replaying now, 32 hex
    /// characters; null between batches, while a group of blocks replays, or while another
    /// tenant's batch does.
    #[schema(required = true)]
    pub(crate) session_id: Option<String>,
}

impl ReplayRun {
    /// `run` as `tenant` sees it: another tenant's session reads as none.
    pub(crate) fn new(run: StoredReplayRun, tenant: TenantId) -> Self {
        let StoredReplayRun {
            key,
            row_id: _,
            trigger,
            owner,
            bumps,
            steps_done,
            steps_total,
            started_at,
            ended_at,
            stall,
            replaying,
        } = run;
        Self {
            id: key,
            trigger: trigger.into(),
            owner: owner.map(|owner| owner.as_str().to_owned()),
            bumps: bumps.into_iter().map(NormalizerBump::from).collect(),
            steps_done,
            steps_total,
            started_at,
            ended_at,
            stall: stall.map(ReplayStall::from),
            session_id: replaying
                .filter(|session| session.tenant_id == tenant)
                .map(|session| session.session_id.to_string()),
        }
    }
}

/// What started a replay run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReplayTriggerKind {
    /// Normalizers of its harness or connector changed version, or a scan of it was created, when
    /// the server started.
    VersionBump,
    /// `scry replay --session`.
    Session,
    /// `scry replay --owner`.
    Owner,
    /// `scry replay --all`.
    All,
    /// A session purge (`POST /purges/sessions`).
    PurgeSession,
    /// A secret purge (`POST /purges/secrets`).
    PurgeSecret,
}

impl From<StoredTriggerKind> for ReplayTriggerKind {
    fn from(kind: StoredTriggerKind) -> Self {
        match kind {
            StoredTriggerKind::VersionBump => Self::VersionBump,
            StoredTriggerKind::Session => Self::Session,
            StoredTriggerKind::Owner => Self::Owner,
            StoredTriggerKind::All => Self::All,
            StoredTriggerKind::PurgeSession => Self::PurgeSession,
            StoredTriggerKind::PurgeSecret => Self::PurgeSecret,
        }
    }
}

/// Why a replay run stopped advancing, from its first failure or held step until a step is
/// done, or from a pause for disk until the disk has room again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub(crate) struct ReplayStall {
    /// Whether it last failed, a step waits, or the runner paused for disk.
    pub(crate) kind: ReplayStallKind,
    /// When it stopped advancing.
    pub(crate) since: DateTime<Utc>,
    /// The latest failure's error with its causes, what the waiting step waits for, or how much
    /// disk ClickHouse has free past its reserve against what a replay keeps free.
    pub(crate) reason: String,
}

impl From<StoredStall> for ReplayStall {
    fn from(stall: StoredStall) -> Self {
        let StoredStall {
            kind,
            since,
            reason,
        } = stall;
        Self {
            kind: kind.into(),
            since,
            reason,
        }
    }
}

/// Whether a replay run stopped advancing on a failure, on a wait, or on low disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReplayStallKind {
    /// A step's try, or listing its steps, failed; the next pass tries again.
    Failing,
    /// A step waits for its table's scan: to pass its blocks, or to finish a saved plan.
    Waiting,
    /// The runner begins no batch while ClickHouse's free disk past its reserve is under
    /// `replay_disk_headroom_mib`; each pass looks again.
    LowDisk,
}

impl From<StoredStallKind> for ReplayStallKind {
    fn from(kind: StoredStallKind) -> Self {
        match kind {
            StoredStallKind::Failing => Self::Failing,
            StoredStallKind::Waiting => Self::Waiting,
            StoredStallKind::LowDisk => Self::LowDisk,
        }
    }
}

/// A normalizer whose running version differs from the one that wrote its harness's history,
/// because it changed, is new or was removed, whose history a version bump's run replays.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum NormalizerBump {
    /// A normalizer that changed version.
    Changed {
        /// The normalizer, such as `claude-code.transcript`.
        normalizer: String,
        /// The version that wrote the history the run hasn't replayed yet.
        from_version: u32,
        /// The running version, which writes new records and the replayed history.
        to_version: u32,
    },
    /// A normalizer new to its harness, whose history the run maps for the first time.
    Added {
        /// The normalizer, such as `claude-code.transcript`.
        normalizer: String,
        /// The running version, which writes new records and the history.
        to_version: u32,
    },
    /// A normalizer its harness no longer runs, whose rows the run removes.
    Removed {
        /// The normalizer, such as `claude-code.transcript`.
        normalizer: String,
        /// The version that wrote the history the run hasn't replayed yet.
        from_version: u32,
    },
}

impl From<Bump> for NormalizerBump {
    fn from(bump: Bump) -> Self {
        match bump {
            Bump::Changed {
                normalizer,
                from_version,
                to_version,
            } => Self::Changed {
                normalizer: normalizer.as_str().to_owned(),
                from_version,
                to_version,
            },
            Bump::Added {
                normalizer,
                to_version,
            } => Self::Added {
                normalizer: normalizer.as_str().to_owned(),
                to_version,
            },
            Bump::Removed {
                normalizer,
                from_version,
            } => Self::Removed {
                normalizer: normalizer.as_str().to_owned(),
                from_version,
            },
        }
    }
}

/// Where a session stands in a replay run that hasn't ended: until its step is done, its rows
/// are the ones the run's normalizers' earlier versions wrote.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct SessionReplay {
    /// Whether its step waits or runs.
    pub(crate) state: SessionReplayState,
    /// The run.
    pub(crate) run: ReplayRun,
}

impl SessionReplay {
    /// `replay` as `tenant` sees it.
    pub(crate) fn new(replay: StoredSessionReplay, tenant: TenantId) -> Self {
        let StoredSessionReplay { run, state } = replay;
        Self {
            state: match state {
                StoredSessionReplayState::Pending => SessionReplayState::Pending,
                StoredSessionReplayState::Replaying => SessionReplayState::Replaying,
            },
            run: ReplayRun::new(run, tenant),
        }
    }
}

/// Whether a session's replay step waits or runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SessionReplayState {
    /// It waits for its turn.
    Pending,
    /// It is being re-normalized now.
    Replaying,
}

#[expect(
    clippy::empty_enums,
    reason = "Serde generates an empty field enum for ReplayRequest::All outside the type"
)]
mod request {
    use scry_schema::{ExtId, SessionId};
    use serde::{Deserialize, Serialize};
    use utoipa::ToSchema;

    /// What to replay. A JSON body, so a page on another origin can't send it without a CORS
    /// preflight, which the admin listener never answers.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
    #[serde(tag = "scope", rename_all = "snake_case", deny_unknown_fields)]
    pub enum ReplayRequest {
        /// One session of the caller's tenant, by the id the API and the web app show.
        Session {
            /// The session.
            #[schema(value_type = String, example = "0123456789abcdef0123456789abcdef")]
            session_id: SessionId,
        },
        /// Every record of one harness or connector this server runs: each session of a harness,
        /// and every record that names none.
        Owner {
            /// The harness or connector, such as `claude-code` or `scry`.
            #[schema(value_type = String, example = "scry")]
            owner: ExtId,
        },
        /// Every record of every harness and connector.
        // A struct variant, so its body refuses unknown keys as the others do.
        All {},
    }
}

pub use request::ReplayRequest;

impl ReplayRequest {
    /// The whole HTTP/1.0 request `scry replay` writes to the admin listener: a loopback `Host`,
    /// the sign-in `key` and this request as the JSON body.
    pub fn to_http(&self, key: &SignInKey) -> Vec<u8> {
        api::loopback_post("/api/v0/admin/replay", key, self)
    }
}

/// The admin listener's routes.
pub(crate) fn router(app: Arc<App>) -> Router {
    routes(post(replay)).with_state(app)
}

/// The admin routes, `replay` at its path, each behind the loopback `Host` check, so a page
/// that rebinds its own name to 127.0.0.1 can't reach the admin listener as same-origin.
fn routes<S: Clone + Send + Sync + 'static>(replay: MethodRouter<S>) -> Router<S> {
    Router::new()
        .route("/api/v0/admin/replay", replay)
        .layer(middleware::from_fn(host::loopback_host))
}

/// The replay request, or the problem with its body: not JSON, or not a replay request.
fn parse(request: Result<Json<ReplayRequest>, JsonRejection>) -> Result<ReplayRequest, Problem> {
    let Json(request) = request.map_err(|rejection| {
        Problem::detailed(ProblemKind::InvalidRequest, rejection.body_text())
    })?;
    Ok(request)
}

/// Starts a replay run and answers with it, before its first step replays. A session's run lists
/// its one step at once; a run of one harness or connector, or of every one, lists its steps
/// from its harnesses' session indexes and its connectors' scans.
#[utoipa::path(
    post,
    path = "/api/v0/admin/replay",
    tag = "admin",
    request_body = ReplayRequest,
    responses(
        (status = 202, description = "The run started", body = Replay),
        (status = 400, description = "The `Host` isn't loopback, or the body isn't a replay request", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "The session index holds no record of the session, or no harness or connector of the name runs on this server", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "Starting the run failed", body = Problem, content_type = "application/problem+json"),
    )
)]
#[tracing::instrument(name = "replay", skip_all)]
pub(crate) async fn replay(
    State(app): State<Arc<App>>,
    caller: Caller,
    request: Result<Json<ReplayRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<Replay>), Problem> {
    let request = parse(request)?;
    let Stores {
        clickhouse,
        postgres,
    } = &*app.stores;
    let (trigger, steps_total) = match request {
        ReplayRequest::Session { session_id } => {
            let tenant_id = app.tenant(caller).await?;
            let Some(harness) = clickhouse
                .find_indexed_session(tenant_id, session_id, SESSION_INDEX_VERSION)
                .await
                .map_err(|error| failed_step(&error))?
            else {
                return Err(Problem::detailed(
                    ProblemKind::NotFound,
                    format!("the session index holds no record of session {session_id}"),
                ));
            };
            let trigger = ReplayTrigger::Session {
                tenant_id,
                harness,
                session_id,
            };
            (trigger, Some(1))
        }
        ReplayRequest::Owner { owner } => {
            if !app.owners.contains(&owner) {
                return Err(Problem::detailed(
                    ProblemKind::NotFound,
                    format!("no harness or connector {owner} runs on this server"),
                ));
            }
            (ReplayTrigger::Owner { owner }, None)
        }
        ReplayRequest::All {} => (ReplayTrigger::All, None),
    };
    let replay = postgres
        .start_replay(&trigger)
        .await
        .map_err(|error| failed_step(&error))?;
    debug!(replay = %replay.key, "replay started");
    Ok((
        StatusCode::ACCEPTED,
        Json(Replay {
            id: replay.key,
            steps_total,
        }),
    ))
}

/// The answer to a step that failed. Its `detail` names the step and the whole cause, which
/// reaches only a loopback caller.
fn failed_step(error: &(dyn Error + 'static)) -> Problem {
    Problem::detailed(ProblemKind::Internal, error_chain(error))
}

/// What a replay needs of one harness or connector.
struct OwnerReplay {
    id: ExtId,
    /// The harness, whose ids place its records in sessions; `None` for a connector, none of whose
    /// records a replay places in a session.
    harness: Option<Arc<dyn Harness>>,
    /// Its normalizers, which a replay maps every record with, as its scans do.
    normalizers: Box<[Arc<dyn Normalizer>]>,
    /// The streams its normalizers read, per raw table: one scan each.
    streams: BTreeMap<RawTable, Box<[StreamName]>>,
    /// Its linkers, whose batches of a replayed session's units the replay replaces.
    linkers: Vec<Box<dyn Linker>>,
}

impl OwnerReplay {
    fn harness(harness: &Arc<dyn Harness>) -> Self {
        Self::new(
            ExtId::from(&harness.def().kind),
            Some(Arc::clone(harness)),
            harness.storage_normalizers(),
            harness.linkers(),
        )
    }

    fn connector(connector: &dyn Connector) -> Self {
        Self::new(
            connector.id().clone(),
            None,
            connector.normalizers(),
            connector.linkers(),
        )
    }

    fn new(
        id: ExtId,
        harness: Option<Arc<dyn Harness>>,
        normalizers: Vec<Box<dyn Normalizer>>,
        linkers: Vec<Box<dyn Linker>>,
    ) -> Self {
        let normalizers: Box<[Arc<dyn Normalizer>]> =
            normalizers.into_iter().map(Arc::from).collect();
        Self {
            id,
            harness,
            streams: streams_by_table(&normalizers),
            normalizers,
            linkers,
        }
    }

    /// Every stream its normalizers read, of every raw table.
    fn all_streams(&self) -> Vec<StreamName> {
        self.streams.values().flatten().cloned().collect()
    }

    /// Its scan of `table`'s cursor.
    fn scan_key(&self, table: RawTable) -> CursorKey {
        CursorKey::Scan {
            owner: self.id.clone(),
            table,
        }
    }

    /// Its scans' cursors, one per raw table.
    fn scan_keys(&self) -> Vec<CursorKey> {
        self.streams
            .keys()
            .map(|&table| self.scan_key(table))
            .collect()
    }

    /// The blocks of `table` after its scan's block in `from` (0 when absent) and up to its
    /// block in `to`; `None` when there are none.
    fn scan_window(
        &self,
        table: RawTable,
        from: &BTreeMap<CursorKey, u64>,
        to: &BTreeMap<CursorKey, u64>,
    ) -> Option<(u64, u64)> {
        let key = self.scan_key(table);
        let last = *to.get(&key)?;
        let after = from.get(&key).copied().unwrap_or(0);
        (after < last).then_some((after, last))
    }

    /// The session its harness's ids place `record` in; `None` for one they place in none, and
    /// for every record of a connector.
    fn session_of(&self, record: &RawRecord) -> Option<SessionId> {
        record_session(&**self.harness.as_ref()?, record)
    }

    /// A harness record belongs to its [`record_text_session`] and its copy holder.
    /// Delete a connector record only when every session whose text it holds is on `deletions`.
    fn is_purged_with(
        &self,
        record: &RawRecord,
        tenant: TenantId,
        session: SessionId,
        deletions: Option<&Deletions>,
    ) -> bool {
        if record.tenant_id != tenant {
            return false;
        }
        if let Some(harness) = &self.harness {
            return record_text_session(&**harness, record) == Some(session)
                || harness.call_holder(record) == Some(session);
        }
        let rows = record_rows(self.normalizers.iter().map(Arc::as_ref), record);
        let named: BTreeSet<SessionId> = rows.iter().filter_map(CoreRow::session_id).collect();
        named.contains(&session)
            && named.iter().all(|&named| {
                named == session
                    || deletions.is_some_and(|deletions| deletions.get(named).is_some())
            })
    }

    /// The streams whose records a session's purge looks through, per raw table: every one of a
    /// harness's, and a connector's logs, since no metric point or span of one names a session.
    fn purged_streams(&self) -> impl Iterator<Item = (RawTable, &[StreamName])> {
        self.streams
            .iter()
            .filter(|&(&table, _)| self.harness.is_some() || table == RawTable::Logs)
            .map(|(&table, streams)| (table, &**streams))
    }

    /// Whether `record` is `scope`'s: of its tenant, and of one of its sessions or, for a block
    /// step's scope, of none.
    fn is_in_scope(&self, record: &RawRecord, scope: &ReplayScope) -> bool {
        record.tenant_id == scope.tenant_id()
            && (scope.has_session(self.session_of(record))
                || self
                    .harness
                    .as_ref()
                    .and_then(|h| h.call_holder(record))
                    .is_some_and(|s| scope.has_session(Some(s))))
    }

    /// The scope of a block step of `tenant_id`'s records in `blocks` of `raw_table`, the rows
    /// its `streams` there wrote: a harness's rows of no session, or every row of a connector's
    /// but those `tenant_id`'s session purges removed or of a session on `deletions`.
    #[expect(
        clippy::too_many_arguments,
        reason = "the step's blocks and where they sit are each part of its scope"
    )]
    async fn read_block_scope(
        &self,
        postgres: &Postgres,
        deletions: Option<&Deletions>,
        tenant_id: TenantId,
        streams: Box<[StreamName]>,
        raw_table: RawTable,
        blocks: Box<[u64]>,
        source_table_uuid: Uuid,
    ) -> Result<ReplayScope, ReplayError> {
        if self.harness.is_some() {
            return Ok(ReplayScope::Sessionless {
                tenant_id,
                streams,
                raw_table,
                blocks,
            });
        }
        let mut purge_reach = postgres
            .read_purge_reach(tenant_id, raw_table, source_table_uuid)
            .await
            .map_err(ReplayError::ReadPurgeReach)?;
        if let Some(deletions) = deletions {
            deletions.withhold(&mut purge_reach, [tenant_id]);
        }
        Ok(ReplayScope::ConnectorBlocks {
            tenant_id,
            streams,
            raw_table,
            blocks,
            purge_reach,
        })
    }

    /// Every stream its normalizers read, with its raw table.
    fn table_streams(&self) -> Vec<(RawTable, StreamName)> {
        self.streams
            .iter()
            .flat_map(|(&table, streams)| streams.iter().map(move |stream| (table, stream.clone())))
            .collect()
    }
}

/// What a step's swap holds, from [`Runner::lock_for_swap`].
#[must_use = "the locks hold until released or dropped"]
struct SwapLocks<'r> {
    /// One of the runner's permits.
    permit: SemaphorePermit<'r>,
    /// The cursors the swap holds: the owner's scans'.
    cursors: LockedCursors,
}

/// The replay runner: works through every run's steps, a batch at a time, earliest in its run's
/// queue first, so runs listed together take turns.
pub(crate) struct Runner {
    counters: crate::counter::Counters,
    owners: Box<[OwnerReplay]>,
    /// The scan passes' permits: a replay holds one while it reads, maps and inserts, so
    /// live passes always keep the rest and the reads together stay within their budget.
    permits: Arc<Semaphore>,
    /// The most blocks one read of a block range takes, as a scan's pass reads.
    blocks_max: NonZeroU64,
    /// The free ClickHouse memory below which the replay waits before a step or a read.
    headroom_bytes: u64,
    /// The free ClickHouse disk past its reserve below which a pass begins no batch.
    disk_headroom_bytes: u64,
    /// The most session steps one batch takes.
    batch_sessions: NonZeroU32,
    /// How long it waits before looking again.
    poll: Duration,
    #[cfg(test)]
    pub(crate) mutation_polls: tokio::sync::watch::Sender<u64>,
    /// Set once this process has created the staging tables, which each try then empties.
    staging: OnceCell<()>,
    /// Set once this process has found each harness's session index whole, rebuilding what
    /// wasn't ([`Self::rebuild_indexes`]).
    indexed: OnceCell<()>,
    /// The last block each stream's rebuild has indexed in this process.
    rebuilt: Mutex<BTreeMap<IndexRebuild, u64>>,
    /// When [`Self::poll`] last ran a pass that didn't fail.
    last_pass: Mutex<Option<Instant>>,
    /// The UTC date this process last tried the link sweep ([`Self::sweep_links`]).
    links_swept_on: Mutex<Option<NaiveDate>>,
    /// Where it tells open pages a session's replay started; none tells no page. The settle
    /// after the replay tells them it ended.
    live: Option<broadcast::Sender<LiveEvent>>,
    /// The deleted sessions, which a session purge adds its session to; none lists no session, so
    /// one that goes on after its purge is stored again.
    deletions: Option<Arc<Deletions>>,
    /// The files written anew, which the scans follow too.
    readings: Arc<Readings>,
}

impl Runner {
    /// A runner for `harnesses` and `connectors`, holding the scan passes' permits, as many as
    /// `config` runs at once, reading as many blocks of a range at once as it lets a scan's pass,
    /// and keeping its memory and disk headroom.
    pub(crate) fn new(
        harnesses: &[Arc<dyn Harness>],
        connectors: &[Box<dyn Connector>],
        config: &ServerConfig,
    ) -> Self {
        let owned = harnesses.iter().map(OwnerReplay::harness);
        let connected = connectors
            .iter()
            .map(|connector| OwnerReplay::connector(&**connector));
        Self {
            counters: crate::counter::Counters::default(),
            owners: owned.chain(connected).collect(),
            permits: Arc::new(Semaphore::new(config.parallel_normalize_passes.get())),
            blocks_max: config.pass_blocks_max,
            headroom_bytes: config.replay_memory_headroom_mib.saturating_mul(1 << 20),
            disk_headroom_bytes: config.replay_disk_headroom_mib.saturating_mul(1 << 20),
            batch_sessions: config.replay_batch_sessions,
            poll: config.poll,
            #[cfg(test)]
            mutation_polls: tokio::sync::watch::Sender::default(),
            staging: OnceCell::new(),
            indexed: OnceCell::new(),
            rebuilt: Mutex::default(),
            last_pass: Mutex::default(),
            links_swept_on: Mutex::default(),
            live: None,
            deletions: None,
            readings: Arc::default(),
        }
    }

    /// Replace holders after a swap and invalidate pinned reads after a deletion.
    pub(crate) fn with_counters(self, counters: &crate::counter::Counters) -> Self {
        Self {
            counters: counters.clone(),
            ..self
        }
    }

    async fn replaced(
        &self,
        stores: &Stores,
        tenant: TenantId,
        sessions: &[SessionId],
        kind: SwapKind,
    ) -> Result<(), ReplayError> {
        let counter = self.counters.get(tenant);
        match kind {
            SwapKind::Replay => {
                if let Some(counter) = &counter {
                    counter.reload(sessions);
                }
                self.counters
                    .advance(&stores.postgres, tenant, counter.as_deref())
                    .await
                    .map_err(ReplayError::Usage)?;
            }
            SwapKind::SecretPurge => {
                if let Some(counter) = counter {
                    counter.invalidate().await;
                }
            }
        }
        Ok(())
    }

    /// The runner, following `deletions` and adding to it each session it purges.
    pub(crate) fn with_deletions(self, deletions: &Arc<Deletions>) -> Self {
        Self {
            deletions: Some(Arc::clone(deletions)),
            ..self
        }
    }

    /// The runner, telling `live` when a session's replay starts.
    pub(crate) fn with_live(self, live: &broadcast::Sender<LiveEvent>) -> Self {
        Self {
            live: Some(live.clone()),
            ..self
        }
    }

    /// Readies the staging tables for a step's try, so it stages only its own rows: the
    /// process's first try creates them, matching the core tables as migrated, and each later
    /// try empties them.
    async fn prepare_staging(&self, clickhouse: &ClickHouse) -> Result<(), ReplayError> {
        if self.staging.initialized() {
            return clickhouse
                .clear_staging()
                .await
                .map_err(ReplayError::PrepareStaging);
        }
        self.staging
            .get_or_try_init(|| clickhouse.create_staging_tables())
            .await
            .map_err(ReplayError::PrepareStaging)?;
        Ok(())
    }

    /// Waits while ClickHouse has less free memory than the runner keeps for live work.
    async fn wait_for_headroom(&self, stores: &Stores) -> Result<(), ReplayError> {
        while stores
            .clickhouse
            .read_memory_headroom()
            .await
            .map_err(ReplayError::ReadHeadroom)?
            < self.headroom_bytes
        {
            tokio::time::sleep(self.poll).await;
        }
        Ok(())
    }

    /// Whether `disk` has the runner's disk headroom free past ClickHouse's reserve.
    const fn has_disk_headroom(&self, disk: ClickHouseDisk) -> bool {
        disk.unreserved_bytes >= self.disk_headroom_bytes
    }

    /// Records the low-disk stall of each run a batch could begin from, `disk` lacking the
    /// runner's disk headroom, and logs each run newly stalled at warn, once.
    async fn record_low_disk_stalls(
        &self,
        stores: &Stores,
        disk: ClickHouseDisk,
    ) -> Result<(), ReplayError> {
        let ClickHouseDisk {
            unreserved_bytes,
            reserve_bytes,
        } = disk;
        let disk_headroom_bytes = self.disk_headroom_bytes;
        let reason = format!(
            "ClickHouse has {} MiB free past its reserve, under the {} MiB a replay keeps free",
            unreserved_bytes >> 20,
            disk_headroom_bytes >> 20
        );
        let stalled = stores
            .postgres
            .record_low_disk_stalls(&reason)
            .await
            .map_err(ReplayError::RecordLowDiskStalls)?;
        for key in stalled {
            warn!(
                target: REPLAY_PROGRESS,
                replay = %key,
                unreserved_bytes,
                reserve_bytes,
                disk_headroom_bytes,
                "replay paused for low disk"
            );
        }
        Ok(())
    }

    /// Clears every run's low-disk stall, `disk` having the runner's disk headroom again, and
    /// logs each run it clears.
    async fn clear_low_disk_stalls(
        &self,
        stores: &Stores,
        disk: ClickHouseDisk,
    ) -> Result<(), ReplayError> {
        let cleared = stores
            .postgres
            .clear_low_disk_stalls()
            .await
            .map_err(ReplayError::ClearLowDiskStalls)?;
        for key in cleared {
            info!(
                target: REPLAY_PROGRESS,
                replay = %key,
                unreserved_bytes = disk.unreserved_bytes,
                disk_headroom_bytes = self.disk_headroom_bytes,
                "replay pause for low disk ended"
            );
        }
        Ok(())
    }

    /// Holds what a step's swap needs: one of the runner's permits and the cursors of `keys`, an
    /// owner's scans', taken once ClickHouse has the runner's headroom free.
    async fn lock_for_swap(
        &self,
        stores: &Stores,
        keys: &[CursorKey],
    ) -> Result<SwapLocks<'_>, ReplayError> {
        // Memory first, since live passes wait on the cursors; then the permit before the lock,
        // the order a scan's pass takes them in, so the two can't deadlock.
        self.wait_for_headroom(stores).await?;
        let permit = self
            .permits
            .acquire()
            .await
            .expect("the semaphore is never closed");
        let cursors = stores
            .postgres
            .lock_cursors(keys)
            .await
            .map_err(ReplayError::LockCursors)?;
        Ok(SwapLocks { permit, cursors })
    }

    /// Holds what the swap of `queued`'s batch of sessions, or its delete of a session, needs, as
    /// [`Self::lock_for_swap`] does for `keys`, which hold a harness's scan cursors and, for a
    /// purge, each connector's too; `None`, holding nothing, while one of its scans has a saved
    /// plan: the batch then waits for it, still marked, and the runner's next pass takes it again
    /// first.
    async fn lock_for_session_swap(
        &self,
        stores: &Stores,
        queued: &QueuedStep,
        keys: &[CursorKey],
    ) -> Result<Option<SwapLocks<'_>>, ReplayError> {
        // A saved plan reruns over the same records, reading the marks afresh: after a replay's
        // swap it would count the sessions' records up to the plan's end a second time, and
        // after a purge's delete it would cut its chunks differently. The steps stay marked, so
        // the rerun leaves the sessions' rows and counts to them, as every live pass does.
        let locks = self.lock_for_swap(stores, keys).await?;
        let Some(wait) = saved_plan_wait(locks.cursors.rows()) else {
            return Ok(Some(locks));
        };
        let SwapLocks { permit, cursors } = locks;
        cursors.release().await.map_err(ReplayError::Release)?;
        drop(permit);
        stores
            .postgres
            .wait_step(queued, &wait)
            .await
            .map_err(ReplayError::WaitStep)?;
        Ok(None)
    }

    /// The files written anew, which the runner shares with the scans.
    pub(crate) const fn readings(&self) -> &Arc<Readings> {
        &self.readings
    }

    /// The scan passes' permits, which the runner shares with the scans.
    pub(crate) const fn permits(&self) -> &Arc<Semaphore> {
        &self.permits
    }

    /// The id of each harness and connector it replays.
    pub(crate) fn owners(&self) -> Box<[ExtId]> {
        self.owners.iter().map(|owner| owner.id.clone()).collect()
    }

    /// A [`pass`](Self::pass) as its loop runs it, after a look at the files written anew
    /// ([`Self::replace_records`]): on every poll while a run needs one or the last
    /// one failed, otherwise once per [`UPKEEP_EVERY`], since a pass with no run left still reads
    /// ClickHouse's mutations and parts.
    pub(crate) async fn poll(&self, stores: &Stores) -> Result<Progress, ReplayError> {
        let mut last_pass = self.last_pass.lock().await;
        if last_pass.is_some_and(|at| at.elapsed() < UPKEEP_EVERY)
            && !stores
                .postgres
                .has_replay_work()
                .await
                .map_err(ReplayError::ReadRuns)?
        {
            return Ok(Progress::Idle);
        }
        *last_pass = None;
        let replaced = self.replace_records(stores).await;
        // A file that can't be looked at holds up no replay or purge.
        let progress = self.pass(stores).await?;
        replaced?;
        *last_pass = Some(monotonic_now());
        drop(last_pass);
        Ok(progress)
    }

    /// Runs one replay pass across all servers sharing the stores. The lock covers both sides of
    /// the check for pending rewrites, including the link sweep and a purge's raw updates.
    pub(crate) async fn pass(&self, stores: &Stores) -> Result<Progress, ReplayError> {
        let held = stores
            .postgres
            .lock_replay_pass()
            .await
            .map_err(ReplayError::HoldReplayPass)?;
        let progress = self.pass_held(stores).await;
        held.release().await.map_err(ReplayError::HoldReplayPass)?;
        progress
    }

    /// Kills each failed partition rewrite and link sweep, then rewrites the partitions of each
    /// purge whose last step is done, then compacts what ended replays left once no run is
    /// unfinished, or sweeps the superseded link batches once a day, then, once per process,
    /// rebuilds the session index of each stream not whole. Once no mutation that removes rows
    /// is pending, lists the steps of each run, a secret purge's after masking raw, then
    /// runs the next batch: a replay's, a secret purge's replay or a session purge's delete. Idle
    /// when no step is left, when ClickHouse's disk lacks the runner's disk headroom and no session
    /// purge is left, or when the next one waits for its scan. On a failure after the batch began,
    /// every step of it not done yet goes back behind every step not held and every step held
    /// before it, as a held one does, and its run records the error.
    async fn pass_held(&self, stores: &Stores) -> Result<Progress, ReplayError> {
        // Whether or not a run is unfinished: a compaction's that failed after the step stopped
        // waiting for it would fail a purge's rewrite, which waits for every mutation, each pass.
        stores
            .clickhouse
            .kill_failed_rewrites()
            .await
            .map_err(ReplayError::KillFailedRewrites)?;
        self.rewrite_purges(stores).await?;
        self.compact_replays(stores).await?;
        self.ensure_indexes(stores).await?;
        if !has_unfinished_replay(&stores.postgres).await? {
            return Ok(Progress::Idle);
        }
        // A compaction or a stopped server may have left a rewrite pending. Listing a secret
        // purge already writes patches to raw, before any batch is marked.
        stores
            .clickhouse
            .wait_for_row_removals(None)
            .await
            .map_err(ReplayError::WaitForRowRemovals)?;
        self.list_ready_runs(stores).await?;
        // A run may have interrupted compaction, or listing its steps may have ended it.
        // Only a run that's still open needs the headroom checks and the batch transaction.
        if !has_unfinished_replay(&stores.postgres).await? {
            return Ok(Progress::Idle);
        }
        self.wait_for_headroom(stores).await?;
        let disk = stores
            .clickhouse
            .read_disk()
            .await
            .map_err(ReplayError::ReadDisk)?;
        // A session purge runs on a low disk too, since it frees space. With none left the pass
        // ends idle rather than loops, so the next pass still kills failed rewrites and rewrites
        // purges, and compacts once no run is unfinished, before it looks again. No permit or
        // cursor is held here.
        let scope = if self.has_disk_headroom(disk) {
            self.clear_low_disk_stalls(stores, disk).await?;
            BatchScope::Any
        } else {
            self.record_low_disk_stalls(stores, disk).await?;
            BatchScope::SessionPurges
        };
        let Some(batch) = stores
            .postgres
            .begin_next_batch(self.batch_sessions, scope)
            .await
            .map_err(ReplayError::BeginStep)?
        else {
            return Ok(Progress::Idle);
        };
        let ran = match &batch {
            QueuedBatch::SessionPurge(step) => self.purge_session(stores, step).await,
            QueuedBatch::Blocks(step) => self.replay_blocks(stores, step).await,
            QueuedBatch::Sessions(sessions) => self.replay_sessions(stores, sessions).await,
        };
        if let Err(error) = &ran {
            // The batch's error is the one to report; a failure to demote it leaves it marked, and
            // the next pass tries it first.
            let _ = stores
                .postgres
                .fail_steps(batch.steps(), &error_chain(error))
                .await;
        }
        ran
    }

    /// Rewrites the partitions each purge whose run has done its last step touched, outside
    /// every cursor lock, so no old byte of what it removed is left but what a full disk keeps
    /// masked ([`ClickHouse::submit_rewrite`]), queues every day's slow thresholds, whose calls it
    /// may have removed, and ends it, deleting the kept monitor match rows of the sessions it
    /// recorded. A purge whose rewrite fails records the error as its run's stall and is tried
    /// again next pass; the others go on.
    async fn rewrite_purges(&self, stores: &Stores) -> Result<(), ReplayError> {
        let unrewritten = stores
            .postgres
            .read_unrewritten_purges()
            .await
            .map_err(ReplayError::ReadPurges)?;
        // Every one's deletes are done, so a partition two of them share needs one rewrite.
        let mut rewritten = BTreeSet::new();
        for purge in unrewritten {
            if let Err(error) = self.rewrite_purge(stores, &purge, &mut rewritten).await {
                // The rewrite's error is the one to report; a failure to record it only loses
                // the note.
                let _ = stores
                    .postgres
                    .record_replay_failure(purge.replay, &error_chain(&error))
                    .await;
            }
        }
        Ok(())
    }

    /// Rewrites `purge`'s partitions but those in `rewritten`, adding them to it, and ends it.
    async fn rewrite_purge(
        &self,
        stores: &Stores,
        purge: &UnrewrittenPurge,
        rewritten: &mut BTreeSet<TablePartition>,
    ) -> Result<(), ReplayError> {
        self.wait_for_headroom(stores).await?;
        let left = &purge.partitions - &*rewritten;
        for partition in &left {
            for rewrite in PartitionRewrite::ALL {
                submit_rewrite(stores, partition, rewrite)
                    .await?
                    .map_err(ReplayError::RewritePartitions)?;
                stores
                    .clickhouse
                    .wait_for_mutations()
                    .await
                    .map_err(ReplayError::RewritePartitions)?;
            }
        }
        rewritten.extend(left);
        // The purge's deletes queued no day. Before the end, so a failure queues them again on the
        // next pass.
        link::queue_every_day(stores, link::now())
            .await
            .map_err(ReplayError::QueueEveryDay)?;
        stores
            .postgres
            .end_purge(purge.replay)
            .await
            .map_err(ReplayError::EndPurge)?;
        debug!(replay = %purge.key, partitions = purge.partitions.len(), "purge rewritten");
        Ok(())
    }

    /// Once no run is unfinished: when a replay run has ended uncompacted, compacts after the
    /// ended runs ([`Self::compact_ended_replays`]); otherwise applies the superseded batches'
    /// patch parts that are due ([`Self::apply_due_patches`]), then sweeps the superseded link
    /// batches once a day ([`Self::sweep_links`]). Each stops once a run has started, leaving a
    /// pending mutation to finish on its own, so a new run waits for that one at most, and only if
    /// it removes rows; a later pass rewrites the partitions left. A failure, a failed mutation's
    /// included, fails the pass, as the replay loop's failing pass shows, and the next pass tries
    /// again, or the next day's for a sweep. It runs only when no run is unfinished, so a failure
    /// leaves no step waiting.
    async fn compact_replays(&self, stores: &Stores) -> Result<(), ReplayError> {
        if has_unfinished_replay(&stores.postgres).await? {
            return Ok(());
        }
        let replays = stores
            .postgres
            .read_uncompacted_replays()
            .await
            .map_err(ReplayError::ReadRuns)?;
        if replays.is_empty() {
            self.apply_due_patches(stores).await?;
            self.sweep_links(stores).await
        } else {
            self.compact_ended_replays(stores, &replays).await
        }
    }

    /// Rewrites each partition holding dead rows of the tables a replay deletes from, queues
    /// every day's slow thresholds, whose calls the runs may have moved, and marks `replays`
    /// compacted, unless a run started first, which leaves them uncompacted.
    async fn compact_ended_replays(
        &self,
        stores: &Stores,
        replays: &[ReplayId],
    ) -> Result<(), ReplayError> {
        // Read once: an applied patch part stays listed in `system.parts` for a while, so a reread
        // would find it again.
        let partitions = stores
            .clickhouse
            .read_partitions_with_dead_rows()
            .await
            .map_err(ReplayError::ReadPartitionsWithDeadRows)?;
        if self
            .rewrite_partitions(stores, &partitions)
            .await?
            .is_break()
        {
            return Ok(());
        }
        // The replays' rewrites queued no day. Before the mark, so a failure queues them again on
        // the next pass.
        link::queue_every_day(stores, link::now())
            .await
            .map_err(ReplayError::QueueEveryDay)?;
        stores
            .postgres
            .mark_replays_compacted(replays)
            .await
            .map_err(ReplayError::MarkCompacted)?;
        debug!(
            replay_count = replays.len(),
            partition_count = partitions.len(),
            "replays compacted"
        );
        Ok(())
    }

    /// Rewrites the partitions of the superseded batches' tables that are due
    /// ([`due_partitions`]) and the raw ones whose dead rows a purge left masked for want of disk
    /// and that now fit ([`ClickHouse::read_mergeable_raw_partitions`]), unless a run started
    /// first.
    async fn apply_due_patches(&self, stores: &Stores) -> Result<(), ReplayError> {
        // Read once: an applied patch part stays listed in `system.parts` for a while, so a reread
        // would find it again.
        let mut partitions = due_partitions(
            stores
                .clickhouse
                .read_patched_partitions()
                .await
                .map_err(ReplayError::ReadPatchedPartitions)?,
        );
        partitions.extend(
            stores
                .clickhouse
                .read_mergeable_raw_partitions()
                .await
                .map_err(ReplayError::ReadPatchedPartitions)?,
        );
        if partitions.is_empty()
            || self
                .rewrite_partitions(stores, &partitions)
                .await?
                .is_break()
        {
            return Ok(());
        }
        debug!(partition_count = partitions.len(), "patch parts applied");
        Ok(())
    }

    /// Rewrites each of `partitions`, one at a time; `Break` once a run has started, which it
    /// checks before each mutation it submits and while it waits for each.
    async fn rewrite_partitions(
        &self,
        stores: &Stores,
        partitions: &BTreeSet<TablePartition>,
    ) -> Result<ControlFlow<()>, ReplayError> {
        let partition_count = partitions.len();
        for (rewritten_count, partition) in partitions.iter().enumerate() {
            // Memory first: its wait can be long, and a run started during it goes first.
            self.wait_for_headroom(stores).await?;
            if self.rewrite_partition(stores, partition).await?.is_break() {
                debug!(
                    rewritten_count,
                    partition_count, "compaction stopped for a replay run"
                );
                return Ok(ControlFlow::Break(()));
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    /// Rewrites `partition` without its dead rows, mutation by mutation; `Break` once a run has
    /// started, submitting no further mutation.
    async fn rewrite_partition(
        &self,
        stores: &Stores,
        partition: &TablePartition,
    ) -> Result<ControlFlow<()>, ReplayError> {
        for rewrite in PartitionRewrite::ALL {
            let compact_error = |source| ReplayError::Compact {
                partition: partition.clone(),
                rewrite,
                source,
            };
            let is_pending = || async move {
                stores
                    .clickhouse
                    .is_compaction_pending(partition, rewrite)
                    .await
                    .map_err(compact_error)
            };
            // One an earlier pass left pending may predate a later run's deletes, so a fresh one
            // follows it, never beside it.
            if self.wait_for_mutation(stores, is_pending).await?.is_break() {
                return Ok(ControlFlow::Break(()));
            }
            submit_rewrite(stores, partition, rewrite)
                .await?
                .map_err(compact_error)?;
            if self.wait_for_mutation(stores, is_pending).await?.is_break() {
                return Ok(ControlFlow::Break(()));
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    /// Deletes the superseded link batches ([`ClickHouse::submit_link_sweep`]) on the first pass
    /// of each UTC day, and of this process, that finds ClickHouse with the memory for it free,
    /// unless a run started first. A sweep that fails fails the pass and waits for the next day.
    async fn sweep_links(&self, stores: &Stores) -> Result<(), ReplayError> {
        let today = link::now().date_naive();
        if *self.links_swept_on.lock().await == Some(today) {
            return Ok(());
        }
        // Skipped rather than waited for: a run needs less, so the wait would hold it up.
        let headroom_bytes = stores
            .clickhouse
            .read_memory_headroom()
            .await
            .map_err(ReplayError::ReadHeadroom)?;
        if headroom_bytes < self.headroom_bytes.saturating_mul(LINK_SWEEP_HEADROOMS) {
            return Ok(());
        }

        let is_pending = || async {
            stores
                .clickhouse
                .is_link_sweep_pending()
                .await
                .map_err(ReplayError::SweepLinks)
        };
        // Only a run deletes from `core_link`, and only in this loop, so with none unfinished no
        // delete is running that the sweep would lose.
        if self.wait_for_mutation(stores, is_pending).await?.is_break() {
            return Ok(());
        }
        // Before the submission, so a sweep that fails isn't tried again on every pass.
        *self.links_swept_on.lock().await = Some(today);
        stores
            .clickhouse
            .submit_link_sweep()
            .await
            .map_err(ReplayError::SweepLinks)?;
        if self
            .wait_for_mutation(stores, is_pending)
            .await?
            .is_continue()
        {
            debug!("superseded link batches swept");
        }
        Ok(())
    }

    /// Waits until the mutation `is_pending` looks for is no longer pending, checking for an
    /// unfinished run after each look, so the check is the last call before the next submit:
    /// `Break` once a run has started, leaving the mutation to finish on its own. A failed
    /// mutation, which fails the look, is killed and fails the wait.
    async fn wait_for_mutation<Look>(
        &self,
        stores: &Stores,
        is_pending: impl Fn() -> Look + Send + Sync,
    ) -> Result<ControlFlow<()>, ReplayError>
    where
        Look: Future<Output = Result<bool, ReplayError>> + Send,
    {
        loop {
            let is_pending = match is_pending().await {
                Ok(is_pending) => is_pending,
                Err(error) => {
                    // Now rather than at the next pass, so nothing waits behind it meanwhile, a
                    // migration on a restart included.
                    stores
                        .clickhouse
                        .kill_failed_rewrites()
                        .await
                        .map_err(ReplayError::KillFailedRewrites)?;
                    return Err(error);
                }
            };
            if has_unfinished_replay(&stores.postgres).await? {
                return Ok(ControlFlow::Break(()));
            }
            if !is_pending {
                return Ok(ControlFlow::Continue(()));
            }
            #[cfg(test)]
            self.mutation_polls.send_modify(|count| *count += 1);
            tokio::time::sleep(COMPACTION_POLL).await;
        }
    }

    pub(crate) async fn ensure_indexes(&self, stores: &Stores) -> Result<(), ReplayError> {
        self.indexed
            .get_or_try_init(|| self.rebuild_indexes(stores))
            .await?;
        Ok(())
    }

    /// Rebuilds the session index of each stream of each harness whose recorded index version
    /// isn't [`SESSION_INDEX_VERSION`]. A scan indexes only what it reads, so after a version
    /// change, for a stream the harness starts reading, or for a scan created at its table's
    /// head, the history comes from raw: the stream's blocks up to its table's head now, read as a
    /// replay reads a block range, a permit each, and its index version recorded once indexed. The
    /// scan indexes every block after them. The process keeps a rebuild's progress, so a pass that
    /// fails partway leaves the next pass to go on after the last block it indexed; a restart
    /// starts it again from block 1, and a block indexed twice has rows that every reader of the
    /// index takes once.
    async fn rebuild_indexes(&self, stores: &Stores) -> Result<(), ReplayError> {
        let heads = stores
            .clickhouse
            .read_heads()
            .await
            .map_err(ReplayError::ReadHeads)?;
        let mut rebuilt = self.rebuilt.lock().await;
        for owner in &self.owners {
            // A connector has no session index.
            let Some(harness) = &owner.harness else {
                continue;
            };
            let kind = &harness.def().kind;
            let whole = stores
                .postgres
                .read_whole_indexes(kind, SESSION_INDEX_VERSION)
                .await
                .map_err(ReplayError::ReadWholeIndexes)?;
            let unrecorded = owner
                .table_streams()
                .into_iter()
                .map(|(table, stream)| IndexedStream {
                    harness: kind.clone(),
                    table,
                    stream,
                })
                .filter(|stream| !whole.contains(stream));
            for stream in unrecorded {
                let Some(head) = heads.get(SourceTable::Raw(stream.table)) else {
                    continue;
                };
                let rebuild = IndexRebuild {
                    stream,
                    version: SESSION_INDEX_VERSION,
                    table_uuid: head.uuid,
                };
                // Once per stream, for the key of its progress.
                let done = rebuilt.entry(rebuild.clone()).or_default();
                self.rebuild_stream(stores, harness, &rebuild, head.block_max.unwrap_or(0), done)
                    .await
                    .map_err(|source| ReplayError::RebuildIndex {
                        stream: rebuild.stream.clone(),
                        source: Box::new(source),
                    })?;
                let IndexedStream {
                    harness,
                    table,
                    stream,
                } = &rebuild.stream;
                debug!(
                    target: REPLAY_PROGRESS,
                    %harness,
                    %table,
                    %stream,
                    "session index rebuilt"
                );
            }
        }
        drop(rebuilt);
        Ok(())
    }

    /// Indexes `rebuild`'s stream from the block after `done` up to `head_block`, moving `done`
    /// past each read it indexes, then records the stream's index version.
    async fn rebuild_stream(
        &self,
        stores: &Stores,
        harness: &Arc<dyn Harness>,
        rebuild: &IndexRebuild,
        head_block: u64,
        done: &mut u64,
    ) -> Result<(), ReplayError> {
        let IndexedStream { table, stream, .. } = &rebuild.stream;
        let mut reads = RangeReads::new(
            *table,
            std::slice::from_ref(stream),
            *done,
            head_block,
            self.blocks_max,
            RAW_READ_BUDGET_BYTES,
        );
        while let Some(read) = reads
            .next(self, stores, &|_: &RawRecord| true, Permit::EachRead)
            .await?
        {
            let (harness, table, records) = (Arc::clone(harness), *table, read.records);
            let rows = run_off_workers(move || session_blocks(&*harness, table, &records)).await;
            stores
                .clickhouse
                .insert_rebuilt_session_blocks(&rows, rebuild, read.range)
                .await
                .map_err(ReplayError::InsertSessionBlocks)?;
            *done = read.range.hi();
        }
        stores
            .postgres
            .record_index_version(&rebuild.stream, rebuild.version)
            .await
            .map_err(ReplayError::RecordIndexVersion)
    }

    /// Lists the steps of each run not listed yet: a secret purge's once it has masked raw, and
    /// every other run's from its harnesses' session indexes and its connectors' scans. A run
    /// whose listing fails records the error and waits for the next pass; the other runs go on.
    async fn list_ready_runs(&self, stores: &Stores) -> Result<(), ReplayError> {
        let unlisted = stores
            .postgres
            .read_unlisted_replays()
            .await
            .map_err(ReplayError::ReadRuns)?;
        for run in unlisted {
            let listed = match run.trigger {
                StoredTriggerKind::PurgeSecret => self.list_secret_purge(stores, &run).await,
                // A session purge lists its one step when it starts.
                StoredTriggerKind::VersionBump
                | StoredTriggerKind::Session
                | StoredTriggerKind::Owner
                | StoredTriggerKind::All
                | StoredTriggerKind::PurgeSession => self.list_run(stores, &run).await,
            };
            if let Err(error) = listed {
                // The listing's error is the one to report; a failure to record it only loses the
                // note.
                let _ = stores
                    .postgres
                    .record_replay_failure(run.replay, &error_chain(&error))
                    .await;
            }
        }
        Ok(())
    }

    /// Lists `run`'s steps over the streams it replays: a harness's sessions and records of none
    /// from its session index, and a connector's records up to where its scans' rows may have
    /// landed ([`read_scanned_up_to`]). A step replays its records with all its owner's
    /// normalizers, so the run leaves out only those whose streams hold nothing it changes.
    async fn list_run(&self, stores: &Stores, run: &UnlistedReplay) -> Result<(), ReplayError> {
        let owners: Vec<&OwnerReplay> = match &run.owner {
            Some(id) => self.owners.iter().filter(|o| o.id == *id).collect(),
            None => self.owners.iter().collect(),
        };
        let mut steps = Vec::new();
        for owner in owners {
            let listed = if let Some(harness) = &owner.harness {
                let mut streams = owner.table_streams();
                streams.retain(|stream| run.replays(stream));
                stores
                    .clickhouse
                    .read_replay_steps(
                        &harness.def().kind,
                        SESSION_INDEX_VERSION,
                        &streams,
                        run.trigger,
                    )
                    .await
            } else {
                let up_to = read_scanned_up_to(stores, owner).await?;
                stores
                    .clickhouse
                    .read_connector_steps(&owner.id, &up_to)
                    .await
            };
            steps.extend(listed.map_err(ReplayError::ReadSteps)?);
        }
        stores
            .postgres
            .list_steps(run.replay, &steps)
            .await
            .map_err(ReplayError::ListSteps)?;
        debug!(target: REPLAY_PROGRESS, replay = %run.key, steps_total = steps.len(), "replay listed");
        Ok(())
    }

    /// The turns of each of `sessions` each selected turn linker links, by session and
    /// linker: those its rows in the tables the linker reads name, read under `permit`. Each of
    /// `sessions` has an entry, empty when it has no such turn.
    async fn read_linked_turns<'a>(
        &self,
        stores: &Stores,
        linkers: impl Iterator<Item = &'a dyn Linker>,
        tenant: TenantId,
        sessions: &[SessionId],
        permit: Permit,
    ) -> Result<BTreeMap<SessionId, LinkedTurns>, ReplayError> {
        let mut linked: BTreeMap<SessionId, LinkedTurns> = sessions
            .iter()
            .map(|&session| (session, LinkedTurns::new()))
            .collect();
        if sessions.is_empty() {
            return Ok(linked);
        }
        let turn_linkers = linkers.filter(|linker| linker.unit() == UnitKind::Turn);
        for linker in turn_linkers {
            let _permit = self.acquire(permit).await;
            let turns = stores
                .clickhouse
                .read_session_turns(tenant, sessions, linker.reads())
                .await
                .map_err(ReplayError::ReadTurns)?;
            for (session, turns) in turns {
                linked
                    .entry(session)
                    .or_default()
                    .insert(linker.id().clone(), turns);
            }
        }
        Ok(linked)
    }

    /// One of the runner's permits for a read under `permit`: `None` when the caller holds one.
    async fn acquire(&self, permit: Permit) -> Option<SemaphorePermit<'_>> {
        match permit {
            Permit::EachRead => Some(
                self.permits
                    .acquire()
                    .await
                    .expect("the semaphore is never closed"),
            ),
            Permit::Held => None,
        }
    }

    fn owner(&self, id: &ExtId) -> Result<&OwnerReplay, ReplayError> {
        self.owners
            .iter()
            .find(|owner| owner.id == *id)
            .ok_or_else(|| ReplayError::UnknownOwner(id.clone()))
    }

    /// Replays `batch`'s sessions: waits out the passes that read the marks before the sessions
    /// were marked, stages their records re-mapped up to where each table's scan's rows may have
    /// landed, then, holding the harness's cursors, stages the records the live passes skipped
    /// meanwhile, swaps the staged rows in for their old ones as its run's trigger says
    /// ([`SwapKind::of`]), and clears the marks. While a live pass has a saved plan, the batch
    /// waits for it, still marked, and returns `Progress::Idle`.
    async fn replay_sessions(
        &self,
        stores: &Stores,
        batch: &SessionBatch,
    ) -> Result<Progress, ReplayError> {
        let queued = batch.first();
        let swap_kind = SwapKind::of(queued.trigger);
        let harness = self.owner(&ExtId::from(batch.harness()))?;
        let (tenant, sessions) = (batch.tenant_id(), batch.sessions());
        let Stores {
            clickhouse,
            postgres,
        } = stores;

        let scope = ReplayScope::Sessions {
            tenant_id: tenant,
            session_ids: sessions.into(),
            streams: harness.all_streams().into(),
        };

        let mut stopwatch = Stopwatch::start();
        self.prepare_staging(clickhouse).await?;
        let prepare_time = stopwatch.lap();
        let Some(marked) = landed_at_mark(postgres, queued, harness).await? else {
            return Ok(Progress::Idle);
        };
        let mark_wait = stopwatch.lap();
        self.announce_replaying(tenant, sessions);

        // Their records are staged through the normalizers, up to where each table's scan's rows
        // may have landed when the sessions were marked, while readers keep their old rows
        // and links. The turns are saved first, so a retry still knows the turns whose rows an
        // earlier try's swap took.
        let linkers = || harness.linkers.iter().map(Box::as_ref);
        let found = self
            .read_linked_turns(stores, linkers(), tenant, sessions, Permit::EachRead)
            .await?;
        let linked = postgres
            .save_linked_turns(batch, &found)
            .await
            .map_err(ReplayError::SaveTurns)?;
        let mut writer = Writer::new(self, stores, queued, &scope);
        write_up_to_mark(&mut writer, harness, sessions, &marked).await?;
        let stage_time = stopwatch.lap();

        // Holding the cursors, stage what the live passes skipped since the mark, swap the
        // sessions' rows and clear the marks.
        let Some(SwapLocks {
            permit,
            cursors: tail,
        }) = self
            .lock_for_session_swap(stores, queued, &harness.scan_keys())
            .await?
        else {
            return Ok(Progress::Idle);
        };
        let lock_wait = stopwatch.lap();
        let reached = landed_his(tail.rows());
        for (&table, streams) in &harness.streams {
            if let Some((after, last)) = harness.scan_window(table, &marked, &reached) {
                writer
                    .write_range(harness, table, streams, after, last, Permit::Held)
                    .await?;
            }
        }
        let tail_stage_time = stopwatch.lap();
        let counts = writer.take_range_count_rows(harness);
        let rederived = swap_kind.rederived(sessions);
        let mut staged = clickhouse
            .read_staged_swap(&scope)
            .await
            .map_err(ReplayError::Swap)?;
        // A secret purge must also clear rows whose masked record no longer names a session.
        if swap_kind == SwapKind::Replay {
            staged.keep_unread_copies(&counts);
        }
        swap(stores, queued, staged, rederived, &tail, swap_kind, counts).await?;
        self.replaced(stores, tenant, sessions, swap_kind).await?;
        let swap_time = stopwatch.lap();

        // A session the replay left with no rows, such as a purged one, has no units now.
        let with_rows: Vec<SessionId> = writer.sessions.iter().copied().collect();
        let relinked = self
            .read_linked_turns(stores, linkers(), tenant, &with_rows, Permit::Held)
            .await?;
        Self::relink(stores, linkers(), &tail, tenant, &linked, &relinked).await?;
        enqueue_stale_derived(stores, tenant, sessions, &writer.sessions).await?;
        postgres
            .finish_steps(batch.steps())
            .await
            .map_err(ReplayError::FinishStep)?;
        tail.release().await.map_err(ReplayError::Release)?;
        drop(permit);
        let relink_time = stopwatch.lap();
        debug!(
            target: REPLAY_PROGRESS,
            replay = %queued.key,
            harness = %harness.id,
            ordinal = queued.ordinal,
            session_count = sessions.len(),
            written = writer.written,
            prepare = ?prepare_time,
            ?mark_wait,
            stage = ?stage_time,
            ?lock_wait,
            tail_stage = ?tail_stage_time,
            swap = ?swap_time,
            relink = ?relink_time,
            "sessions replayed"
        );
        Ok(Progress::Advanced)
    }

    /// Tells the live views that `tenant`'s `sessions` replay now, which their facts show.
    fn announce_replaying(&self, tenant: TenantId, sessions: &[SessionId]) {
        let Some(live) = &self.live else {
            return;
        };
        for &session_id in sessions {
            // No subscriber is fine: the event is only for live views.
            let _ = live.send(LiveEvent::SessionChanged(SessionChange {
                tenant_id: tenant,
                session_id,
                part: SessionPart::Facts { tree_id: None },
            }));
        }
    }

    /// Relinks the sessions of the begun steps once their replayed rows are back, holding a
    /// permit and `tail`, their harness's cursors: a unit of `linked`, each session's turns
    /// before, whose rows are gone loses its link batches and its queued entry, and every unit of
    /// `relinked`, the turns of each session that has rows now, links again, at a newer
    /// generation than its link batches from before. A session `relinked` leaves out has no unit
    /// now.
    async fn relink<'a>(
        stores: &Stores,
        linkers: impl Iterator<Item = &'a dyn Linker>,
        _tail: &LockedCursors,
        tenant: TenantId,
        linked: &BTreeMap<SessionId, LinkedTurns>,
        relinked: &BTreeMap<SessionId, LinkedTurns>,
    ) -> Result<(), ReplayError> {
        let Stores {
            clickhouse,
            postgres,
        } = stores;
        for linker in linkers {
            let before: BTreeSet<Unit> = linked
                .iter()
                .flat_map(|(&session, turns)| linked_units(linker, session, turns))
                .collect();
            let after: BTreeSet<Unit> = relinked
                .iter()
                .flat_map(|(&session, turns)| linked_units(linker, session, turns))
                .collect();
            let gone: Vec<EventId> = before.difference(&after).map(|unit| unit.id()).collect();
            clickhouse
                .delete_link_batches(tenant, linker.id(), &gone)
                .await
                .map_err(ReplayError::DeleteLinks)?;
            postgres
                .dequeue_units(tenant, linker.id(), &gone)
                .await
                .map_err(ReplayError::Dequeue)?;
            let entries: Vec<Enqueue> = after
                .iter()
                .map(|&unit| Enqueue {
                    tenant_id: tenant,
                    unit,
                    seen_at: link::now(),
                    // Due at once: its rows are all back.
                    ended: true,
                })
                .collect();
            postgres
                .enqueue(linker.id(), linker.version(), CursorPass::Live, &entries)
                .await
                .map_err(ReplayError::Enqueue)?;
        }
        Ok(())
    }

    /// Pins the step's raw identity under its scan lock. Returns `None` after holding a step
    /// whose matching scan has not reached `last`, without reading or staging its records.
    async fn pin_block_source(
        &self,
        stores: &Stores,
        step: &BlockStep,
        last: u64,
    ) -> Result<Option<Uuid>, ReplayError> {
        let (queued, table) = (step.queued(), step.raw_table());
        let key = self.owner(step.owner())?.scan_key(table);
        let postgres = &stores.postgres;
        let barrier = postgres
            .lock_cursors(std::slice::from_ref(&key))
            .await
            .map_err(ReplayError::LockCursors)?;
        let source_uuid = read_raw_heads(stores)
            .await?
            .get(&table)
            .map(|head| head.uuid)
            .ok_or(ReplayError::MissingRawTable(table))?;
        let stands = barrier
            .rows()
            .iter()
            .find(|cursor| cursor.key() == &key && cursor.table_uuid() == source_uuid)
            .map_or(0, CursorRow::done_hi);
        let expected = postgres
            .pin_block_source(queued, source_uuid)
            .await
            .map_err(ReplayError::PinBlockSource)?;
        barrier.release().await.map_err(ReplayError::Release)?;
        let expected = expected.ok_or(ReplayError::UnknownRawIdentity(table))?;
        if expected != source_uuid {
            return Err(ReplayError::RawTableChanged {
                raw_table: table,
                expected,
                found: Some(source_uuid),
            });
        }
        if stands < last {
            let wait = format!(
                "records up to block {last} of {table} wait for its scan, at block {stands}"
            );
            postgres
                .hold_step(queued, &wait)
                .await
                .map_err(ReplayError::HoldStep)?;
            return Ok(None);
        }
        Ok(Some(source_uuid))
    }

    /// Replays the records of `step`'s harness or connector in its blocks of its table that its
    /// session steps leave out, once the table's scan stands at or past the last of them: a live
    /// pass writes only blocks past the scan's `done_hi`, so it never writes these meanwhile.
    /// Until then the step goes back to its queue and the pass is idle. The swap, done as its
    /// run's trigger says ([`SwapKind::of`]), holds the owner's scan cursors, so no live pass
    /// stores a row under one of the staged rows' `event_id`s during it.
    async fn replay_blocks(
        &self,
        stores: &Stores,
        step: &BlockStep,
    ) -> Result<Progress, ReplayError> {
        let (queued, tenant) = (step.queued(), step.tenant_id());
        let (table, blocks) = (step.raw_table(), step.blocks());
        let swap_kind = SwapKind::of(queued.trigger);
        let owner = self.owner(step.owner())?;
        let Stores {
            clickhouse,
            postgres,
        } = stores;
        if let (Some(streams), Some(&last)) = (owner.streams.get(&table), blocks.last()) {
            let Some(source_uuid) = self.pin_block_source(stores, step, last).await? else {
                return Ok(Progress::Idle);
            };

            let scope = owner
                .read_block_scope(
                    postgres,
                    self.deletions.as_deref(),
                    tenant,
                    streams.clone(),
                    table,
                    blocks.into(),
                    source_uuid,
                )
                .await?;
            self.prepare_staging(clickhouse).await?;
            let mut writer = Writer::new(self, stores, queued, &scope);
            writer.write_blocks(owner, table, streams, blocks).await?;
            let counts = writer.take_range_count_rows(owner);

            let SwapLocks { permit, cursors } =
                self.lock_for_swap(stores, &owner.scan_keys()).await?;
            let mut affected = clickhouse
                .read_scope_sessions(&scope)
                .await
                .map_err(ReplayError::ReadScopeSessions)?;
            affected.extend(&writer.sessions);
            let sessions: Vec<SessionId> = affected.into_iter().collect();
            let staged = clickhouse
                .read_staged_swap(&scope)
                .await
                .map_err(ReplayError::Swap)?;
            let tables = staged.tables();
            let readers = self.block_linkers(&tables, streams);
            let found = self
                .read_linked_turns(stores, readers, tenant, &sessions, Permit::Held)
                .await?;
            let BlockRefresh { linked, tables } = postgres
                .save_block_sessions(queued, found, tables)
                .await
                .map_err(ReplayError::SaveBlockSessions)?;
            // The saved sessions mark both old and new mappings, including an earlier try's.
            if !linked.is_empty() {
                postgres
                    .wait_for_settle_passes()
                    .await
                    .map_err(ReplayError::WaitForSettlePasses)?;
            }
            check_block_source(stores, step, source_uuid).await?;
            let saved: Vec<SessionId> = linked.keys().copied().collect();
            let rederived = swap_kind.rederived(&saved);
            swap(
                stores, queued, staged, rederived, &cursors, swap_kind, counts,
            )
            .await?;
            self.replaced(stores, tenant, &saved, swap_kind).await?;
            let purged: Vec<SessionId> = match &scope {
                ReplayScope::ConnectorBlocks { purge_reach, .. } => linked
                    .keys()
                    .filter(|&&session| purge_reach.has(tenant, session))
                    .copied()
                    .collect(),
                ReplayScope::Sessions { .. } | ReplayScope::Sessionless { .. } => Vec::new(),
            };
            let present = clickhouse
                .read_sessions_with_rows(tenant, &purged)
                .await
                .map_err(ReplayError::ReadScopeSessions)?;
            // A purge between tries must not regain even an empty link header. Later rows can
            // still reintroduce that session, as the purge's raw-head bound permits.
            let sessions: Vec<SessionId> = linked
                .keys()
                .filter(|session| !purged.contains(session) || present.contains(session))
                .copied()
                .collect();
            let readers = || self.block_linkers(&tables, streams);
            let relinked = self
                .read_linked_turns(stores, readers(), tenant, &sessions, Permit::Held)
                .await?;
            Self::relink(stores, readers(), &cursors, tenant, &linked, &relinked).await?;
            // Empty sessions need a newer empty header or tombstone, too.
            enqueue_derived(postgres, tenant, &sessions).await?;
            postgres
                .finish_steps(std::slice::from_ref(queued))
                .await
                .map_err(ReplayError::FinishStep)?;
            cursors.release().await.map_err(ReplayError::Release)?;
            drop(permit);
            return Ok(Progress::Advanced);
        }
        postgres
            .finish_steps(std::slice::from_ref(queued))
            .await
            .map_err(ReplayError::FinishStep)?;
        Ok(Progress::Advanced)
    }

    /// Every owner's readers of the replaced inputs. Forcing unrelated units to settle
    /// would publish partial live batches before their idle timeout.
    fn block_linkers<'a>(
        &'a self,
        tables: &'a BTreeSet<CoreTable>,
        streams: &'a [StreamName],
    ) -> impl Iterator<Item = &'a dyn Linker> {
        self.owners
            .iter()
            .flat_map(|owner| &owner.linkers)
            .map(Box::as_ref)
            .filter(move |linker| {
                let related = match linker.related() {
                    Related::Nothing => false,
                    Related::SessionAncestors => tables.contains(&CoreTable::Session),
                    Related::CodexSpanTraces => tables.contains(&CoreTable::CodexLlmCallSpan),
                    Related::MessagesSinceLastAssistant => tables.contains(&CoreTable::Message),
                };
                related
                    || linker.reads().iter().any(|table| tables.contains(table))
                    || (tables.contains(&CoreTable::Session)
                        && (linker.links_turn_in_every_session()
                            || !linker.raw_line_streams().is_empty()))
                    || linker
                        .raw_line_streams()
                        .iter()
                        .any(|stream| streams.contains(stream))
            })
    }

    /// Purges one session: waits out the passes that read the marks before the session was marked
    /// and finds its raw records, its harness's and, where deletions are listed, the connectors';
    /// then, holding the harness's and every connector's scan cursors, waits for a live pass's saved
    /// plan to finish, finds the records that arrived meanwhile, stores what it is about to delete
    /// and the partitions that holds, and deletes the records, the session's rows, links and index,
    /// and empties staging. Before those deletes it lists the session as deleted and, when the list
    /// keeps its usage, stores its call lines anew, which stay. Its step's end also marks done every
    /// other run's step of the session not done yet, but another session purge's, so nothing queued
    /// then replays or relinks the purged session. The runner rewrites the partitions without the
    /// deleted bytes once the step is done. A session expiry queued that has gone on since is
    /// replayed instead ([`Self::keep_resumed`]).
    async fn purge_session(
        &self,
        stores: &Stores,
        step: &SessionPurgeStep,
    ) -> Result<Progress, ReplayError> {
        let (queued, tenant) = (step.queued(), step.tenant_id());
        let session = step.session_id();
        let harness = self.owner(&ExtId::from(step.harness()))?;
        let Stores {
            clickhouse,
            postgres,
        } = stores;

        // Its records in the blocks the session index lists and after them, read before any
        // lock. Staging is created by this process, so the delete's emptying finds every copy.
        self.prepare_staging(clickhouse).await?;
        if landed_at_mark(postgres, queued, harness).await?.is_none() {
            return Ok(Progress::Idle);
        }
        let mut found = Vec::new();
        for owner in self.purged_owners(harness) {
            let records = self
                .find_session_records(stores, owner, tenant, session)
                .await?;
            found.push((owner, records));
        }

        // The scans' cursors keep live passes from writing a row or an index row of the session
        // after the delete: the harness's, and each connector's, whose rows the delete removes
        // too. Under them every connector row stored comes from a block at or before the heads,
        // and a connector's next pass reads the reach stored with them.
        let keys: Vec<CursorKey> = self
            .owners
            .iter()
            .filter(|owner| owner.id == harness.id || owner.harness.is_none())
            .flat_map(OwnerReplay::scan_keys)
            .collect();
        let Some(SwapLocks { permit, cursors }) =
            self.lock_for_session_swap(stores, queued, &keys).await?
        else {
            return Ok(Progress::Idle);
        };
        let heads = read_raw_heads(stores).await?;
        for (owner, records) in &mut found {
            self.find_records_after(
                stores,
                owner,
                tenant,
                session,
                &heads,
                records,
                Permit::Held,
            )
            .await?;
        }
        let records = SessionRecords::merged(found.into_iter().map(|(_, records)| records));
        // Under the locks, so a session that goes on while its purge waits keeps its history.
        if self.keep_resumed(stores, step, records.newest).await? {
            cursors.release().await.map_err(ReplayError::Release)?;
            return Ok(Progress::Advanced);
        }
        let kept = self.list_deleted(stores, step).await?;
        let turns = clickhouse
            .read_session_turns(tenant, &[session], CoreTable::ALL)
            .await
            .map_err(ReplayError::ReadTurns)?
            .remove(&session)
            .unwrap_or_default();
        let units: Vec<EventId> = std::iter::once(Unit::Session(session))
            .chain(turns.into_iter().map(|turn| Unit::Turn { session, turn }))
            .map(Unit::id)
            .collect();

        // Before any delete, while the session's rows still name the calls other sessions share.
        record_monitor_match_sessions(stores, queued, tenant, &[session]).await?;

        record_purged_rows(stores, step, &units, &records, kept).await?;

        // The deletes, then the end of the step and of other runs' steps of the session, still
        // under the locks.
        records.delete(clickhouse, tenant).await?;
        postgres
            .dequeue_units_of_every_linker(tenant, &units)
            .await
            .map_err(ReplayError::Dequeue)?;
        clickhouse
            .delete_session_rows(tenant, session, &units, kept.usage)
            .await
            .map_err(ReplayError::DeleteRows)?;
        if let Some(counter) = self.counters.get(tenant) {
            counter.invalidate().await;
        }
        postgres
            .finish_session_purge(queued, &heads)
            .await
            .map_err(ReplayError::FinishStep)?;
        cursors.release().await.map_err(ReplayError::Release)?;
        drop(permit);
        debug!(replay = %queued.key, %session, "session purged");
        Ok(Progress::Advanced)
    }

    /// Keeps `step`'s session when expiry queued its purge and it has gone on since
    /// ([`expiry::keep_resumed`]), but never one a person deleted. One that came back with a
    /// restored backup was on the list until now.
    async fn keep_resumed(
        &self,
        stores: &Stores,
        step: &SessionPurgeStep,
        newest: Option<DateTime<Utc>>,
    ) -> Result<bool, ReplayError> {
        let (tenant, session) = (step.tenant_id(), step.session_id());
        let deletions = self.deletions.as_deref();
        let listed = deletions.and_then(|deletions| deletions.get(session));
        if listed.is_some_and(|deleted| deleted.cause == DeletionCause::Asked) {
            return Ok(false);
        }
        let is_kept = expiry::keep_resumed(stores, step.queued(), tenant, session, newest)
            .await
            .map_err(ReplayError::CheckExpiry)?;
        if is_kept && let Some(deletions) = deletions {
            deletions
                .take_back(session)
                .await
                .map_err(ReplayError::ListDeleted)?;
        }
        Ok(is_kept)
    }

    /// Whose raw records a purge of a session of `harness` deletes: the harness's and, where
    /// deletions are listed, each connector's. Without a list the session may go on, and a connector
    /// sends a record once.
    fn purged_owners<'r>(
        &'r self,
        harness: &'r OwnerReplay,
    ) -> impl Iterator<Item = &'r OwnerReplay> {
        let connectors = self
            .owners
            .iter()
            .filter(|owner| owner.harness.is_none() && self.deletions.is_some());
        std::iter::once(harness).chain(connectors)
    }

    /// Lists `step`'s session as deleted, on disk before any delete, so nothing of it arrives
    /// after. One a person asked to delete was listed when they asked, which said what happens to
    /// its usage.
    async fn list_deleted(
        &self,
        stores: &Stores,
        step: &SessionPurgeStep,
    ) -> Result<KeptUsage, ReplayError> {
        let purge = stores
            .postgres
            .read_purge(step.tenant_id(), step.queued().key)
            .await
            .map_err(ReplayError::ReadPurge)?
            .ok_or(ReplayError::MissingPurge)?;
        let usage = match &self.deletions {
            Some(deletions) => deletions
                .list_purged(step.session_id(), step.harness(), &purge.requested_by)
                .await
                .map_err(ReplayError::ListDeleted)?,
            None => StoredUsage::Deleted,
        };
        let is_first_try =
            matches!(&purge.target, PurgeTarget::Session { deleted, .. } if deleted.is_empty());
        Ok(KeptUsage {
            usage,
            is_first_try,
        })
    }

    /// The raw records `owner`'s streams hold that a purge of `session` deletes: in the blocks the
    /// session index lists, or for a connector, which has none, those its streams are in, up to
    /// where each scan has finished, in [`ListedReads`] reads, and in every block after that up to
    /// each table's head now, in [`RangeReads`] reads.
    async fn find_session_records(
        &self,
        stores: &Stores,
        owner: &OwnerReplay,
        tenant: TenantId,
        session: SessionId,
    ) -> Result<SessionRecords, ReplayError> {
        let Stores {
            clickhouse,
            postgres,
        } = stores;
        let scanned = done_his(
            &postgres
                .cursors(&owner.scan_keys())
                .await
                .map_err(ReplayError::ReadProgress)?,
        );
        let mut indexed = clickhouse
            .read_session_blocks(tenant, &[session], SESSION_INDEX_VERSION)
            .await
            .map_err(ReplayError::ReadBlocks)?;
        let deletions = self.deletions.as_deref();
        let keep = |record: &RawRecord| owner.is_purged_with(record, tenant, session, deletions);
        let mut records = SessionRecords::default();
        for (table, streams) in owner.purged_streams() {
            // The index holds every block the scan has finished.
            let scan_last = scanned.get(&owner.scan_key(table)).copied().unwrap_or(0);
            let listed: Vec<u64> = if owner.harness.is_some() {
                let blocks = indexed.remove(&table).unwrap_or_default();
                blocks
                    .into_iter()
                    .filter(|&block| block <= scan_last)
                    .collect()
            } else {
                clickhouse
                    .read_stream_blocks(tenant, table, streams, scan_last)
                    .await
                    .map_err(ReplayError::ReadBlocks)?
            };
            let mut reads = ListedReads::new(
                table,
                streams,
                &listed,
                LISTED_BLOCKS_PER_READ,
                RAW_READ_BUDGET_BYTES,
            );
            while let Some(read) = reads.next(self, stores, &keep).await? {
                records.add(owner, table, &read.records);
            }
            records.reached.insert(table, scan_last);
        }
        let heads = read_raw_heads(stores).await?;
        self.find_records_after(
            stores,
            owner,
            tenant,
            session,
            &heads,
            &mut records,
            Permit::EachRead,
        )
        .await?;
        Ok(records)
    }

    /// Adds to `records`, `owner`'s, the raw records a purge of `session` deletes in the blocks
    /// after those `records` has reached in each table, up to the table's block in `heads`, under
    /// `permit`.
    #[expect(
        clippy::too_many_arguments,
        reason = "the session, the heads it reads up to and the permit are each the caller's choice"
    )]
    async fn find_records_after(
        &self,
        stores: &Stores,
        owner: &OwnerReplay,
        tenant: TenantId,
        session: SessionId,
        heads: &BTreeMap<RawTable, TableHead>,
        records: &mut SessionRecords,
        permit: Permit,
    ) -> Result<(), ReplayError> {
        let deletions = self.deletions.as_deref();
        let keep = |record: &RawRecord| owner.is_purged_with(record, tenant, session, deletions);
        for (table, streams) in owner.purged_streams() {
            let head = heads
                .get(&table)
                .and_then(|head| head.block_max)
                .unwrap_or(0);
            let after = records.reached.get(&table).copied().unwrap_or(0);
            let mut reads = RangeReads::new(
                table,
                streams,
                after,
                head,
                self.blocks_max,
                RAW_READ_BUDGET_BYTES,
            );
            while let Some(read) = reads.next(self, stores, &keep, permit).await? {
                records.add(owner, table, &read.records);
            }
            records.reached.insert(table, after.max(head));
        }
        Ok(())
    }

    /// Lists a secret purge's steps once it has masked raw: one per session its matches sit in,
    /// and per harness or connector and raw table for the records that name none, so each
    /// re-derives from the masked raw. A purge whose records no harness or connector replays
    /// lists none, and ends once its partitions are rewritten.
    async fn list_secret_purge(
        &self,
        stores: &Stores,
        run: &UnlistedReplay,
    ) -> Result<(), ReplayError> {
        let SecretPurge {
            tenant_id,
            matches: SecretMatches { matches, readers },
        } = stores
            .postgres
            .read_secret_purge(run.replay)
            .await
            .map_err(ReplayError::ReadMatches)?;
        self.mask_secret(stores, run.replay, tenant_id, &matches)
            .await?;
        let steps = secret_purge_steps(tenant_id, &readers);
        stores
            .postgres
            .list_steps(run.replay, &steps)
            .await
            .map_err(ReplayError::ListSteps)?;
        debug!(replay = %run.key, steps_total = steps.len(), "secret purge listed");
        Ok(())
    }

    /// Masks `matches`, of `tenant`, in raw, and adds the raw partitions holding them to those
    /// `replay`'s purge rewrites once its last step is done.
    async fn mask_secret(
        &self,
        stores: &Stores,
        replay: ReplayId,
        tenant: TenantId,
        matches: &[PurgeMatch],
    ) -> Result<(), ReplayError> {
        let Stores {
            clickhouse,
            postgres,
        } = stores;
        self.wait_for_headroom(stores).await?;
        clickhouse
            .mask_raw_matches(tenant, matches)
            .await
            .map_err(ReplayError::MaskRaw)?;
        let mut records: BTreeMap<RawTable, BTreeSet<RawPlace>> = BTreeMap::new();
        for found in matches {
            records
                .entry(found.place.raw_table())
                .or_default()
                .insert(found.record);
        }
        for (table, places) in records {
            let places: Vec<RawPlace> = places.into_iter().collect();
            let partitions: BTreeSet<TablePartition> = clickhouse
                .read_raw_partitions(table, tenant, &places)
                .await
                .map_err(ReplayError::ReadPartitions)?
                .into_iter()
                .map(|partition| TablePartition {
                    table: PurgedTable::Raw(table),
                    partition,
                })
                .collect();
            postgres
                .add_purge_partitions(replay, &partitions)
                .await
                .map_err(ReplayError::RecordPartitions)?;
        }
        Ok(())
    }
}

/// What a session purge does with the session's usage, and whether no try before has recorded what
/// it deletes, after which its rows may be gone in part.
#[derive(Clone, Copy, Debug)]
struct KeptUsage {
    usage: StoredUsage,
    is_first_try: bool,
}

/// Stores what the purge of `step`'s session is about to delete, its `records` and the rows of it,
/// of its `units` and of its records that name no session, per table, and the partitions all that
/// sits in, before any delete: a retry keeps the first try's counts and adds its partitions to every
/// earlier try's, so a record that arrived between tries is rewritten too. The first try stores the
/// call lines `kept` keeps anew, from the session's rows while they are whole.
async fn record_purged_rows(
    stores: &Stores,
    step: &SessionPurgeStep,
    units: &[EventId],
    records: &SessionRecords,
    kept: KeptUsage,
) -> Result<(), ReplayError> {
    let Stores {
        clickhouse,
        postgres,
    } = stores;
    let (tenant, session, replay) = (step.tenant_id(), step.session_id(), step.queued().replay);
    let KeptUsage {
        usage,
        is_first_try,
    } = kept;
    let mut purged = clickhouse
        .read_purged_rows(tenant, session, units, usage)
        .await
        .map_err(ReplayError::CountRows)?;
    let has_calls = [CoreTable::LlmCall, CoreTable::LlmCallOtel]
        .iter()
        .any(|&table| purged.counts.contains_key(&PurgedTable::Core(table)));
    if usage == StoredUsage::Kept && is_first_try && has_calls {
        store_kept_call_lines(stores, tenant, session)
            .await
            .map_err(ReplayError::StoreUsage)?;
    }
    for (&table, places) in &records.nameless {
        let rows = clickhouse
            .read_sessionless_rows(table, tenant, places)
            .await
            .map_err(ReplayError::CountRows)?;
        purged.merge(rows);
    }
    for (&table, places) in &records.found {
        let partitions = clickhouse
            .read_raw_partitions(table, tenant, places)
            .await
            .map_err(ReplayError::ReadPartitions)?;
        purged.add(PurgedTable::Raw(table), places.len() as u64, partitions);
    }
    postgres
        .record_deleted_counts(replay, &purged.counts)
        .await
        .map_err(ReplayError::RecordCounts)?;
    postgres
        .add_purge_partitions(replay, &purged.partitions)
        .await
        .map_err(ReplayError::RecordPartitions)
}

/// A session purge's raw records found so far: their places per raw table, those of a harness's
/// that name no session, whose rows name none either, the last block read in each, and when the
/// newest record came.
#[derive(Default)]
struct SessionRecords {
    found: BTreeMap<RawTable, Vec<RawPlace>>,
    nameless: BTreeMap<RawTable, Vec<RawPlace>>,
    reached: BTreeMap<RawTable, u64>,
    newest: Option<DateTime<Utc>>,
}

impl SessionRecords {
    /// Adds `records`, `owner`'s from `table`, to those found.
    fn add(&mut self, owner: &OwnerReplay, table: RawTable, records: &[RawRecord]) {
        if records.is_empty() {
            return;
        }
        let place = |record: &RawRecord| RawPlace {
            block: record.block,
            offset: record.offset,
        };
        self.found
            .entry(table)
            .or_default()
            .extend(records.iter().map(place));
        if owner.harness.is_some() {
            let nameless = records
                .iter()
                .filter(|record| owner.session_of(record).is_none());
            self.nameless
                .entry(table)
                .or_default()
                .extend(nameless.map(place));
        }
        self.newest = self.newest.max(records.iter().map(RawRecord::time).max());
    }

    /// The records of each of `owners`, the session's harness first, whose newest record alone says
    /// when the session was last in use.
    fn merged(owners: impl IntoIterator<Item = Self>) -> Self {
        owners
            .into_iter()
            .reduce(|mut all, of_connector| {
                for (table, places) in of_connector.found {
                    all.found.entry(table).or_default().extend(places);
                }
                all
            })
            .unwrap_or_default()
    }

    /// Deletes the records, all of `tenant`'s, after the rows only they lead to.
    async fn delete(&self, clickhouse: &ClickHouse, tenant: TenantId) -> Result<(), ReplayError> {
        for (&table, places) in &self.nameless {
            clickhouse
                .delete_sessionless_rows(table, tenant, places)
                .await
                .map_err(ReplayError::DeleteRows)?;
        }
        for (&table, places) in &self.found {
            clickhouse
                .delete_raw(table, tenant, places)
                .await
                .map_err(ReplayError::DeleteRaw)?;
        }
        Ok(())
    }
}

/// The kind of step a swap belongs to, which decides what the swap does beside swapping rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SwapKind {
    /// A secret purge's step, whose old rows hold the secret: the swap records the partitions
    /// holding them, and a session's swap deletes the derived rows of the session and of every
    /// session sharing a call with it, to be stored again from the masked rows.
    SecretPurge,
    /// A replay's step.
    Replay,
}

impl SwapKind {
    /// The kind of a swap of a run started by `trigger`.
    const fn of(trigger: StoredTriggerKind) -> Self {
        match trigger {
            StoredTriggerKind::PurgeSecret => Self::SecretPurge,
            StoredTriggerKind::VersionBump
            | StoredTriggerKind::Session
            | StoredTriggerKind::Owner
            | StoredTriggerKind::All
            | StoredTriggerKind::PurgeSession => Self::Replay,
        }
    }

    /// Of `sessions`, those whose rows a step rewrites, the ones whose derived rows its swap
    /// re-derives ([`swap`]): all of them for a secret purge, none for a replay.
    const fn rederived(self, sessions: &[SessionId]) -> &[SessionId] {
        match self {
            Self::SecretPurge => sessions,
            Self::Replay => &[],
        }
    }
}

/// Swaps `scope`'s staged rows in for its old ones, and `counts`, the counts of its records the
/// step made, in for those of every normalizer and version before, holding `cursors`, the
/// owner's scan cursors, and the monitor runs' lock alone for the swap only, so no monitor run
/// reads `scope` while its rows are out. A secret purge's swap first adds the partitions holding
/// the old rows, which the swap's delete leaves on disk, to those its purge rewrites; the new rows
/// hold only masked text. It does the same for the derived tables' rows of each of `rederived`,
/// the sessions whose rows a secret purge's step rewrites and keeps out of settling (empty for
/// any other step), and then deletes them, for their consumers to store again from the masked
/// rows once the step relinks its sessions, and those of each session outside the step sharing a
/// call with one of them ([`rederive_sharing_sessions`]). A block step's sessions are those its
/// rows name before and after: a connector's row, such as a T3 Code thread title, reaches its
/// session's facts.
async fn swap(
    stores: &Stores,
    queued: &QueuedStep,
    staged: StagedSwap<'_>,
    rederived: &[SessionId],
    cursors: &LockedCursors,
    kind: SwapKind,
    counts: Vec<PipelineRangeRow>,
) -> Result<(), ReplayError> {
    let scope = staged.scope();
    let tenant = scope.tenant_id();
    if kind == SwapKind::SecretPurge {
        record_scope_partitions(stores, queued, scope).await?;
        // Before the swap, while the sessions' old rows still name the calls they share.
        record_monitor_match_sessions(stores, queued, tenant, rederived).await?;
    }
    // Read before the swap, while the sessions' rows still name the calls the sharing sessions'
    // stored lines read; a sharing session of the batch is purged with it.
    let sharing = if rederived.is_empty() {
        Vec::new()
    } else {
        record_derived_partitions(stores, queued, tenant, rederived).await?;
        stores
            .clickhouse
            .read_sessions_sharing_calls(tenant, rederived)
            .await
            .map_err(ReplayError::ReadSharingSessions)?
    };
    // Last, after the permit and the cursors: a monitor run holds no other lock, so the swap's
    // fixed order is the only one that matters.
    let monitor_runs = stores
        .postgres
        .exclude_monitor_runs()
        .await
        .map_err(ReplayError::ExcludeMonitorRuns)?;
    stores
        .clickhouse
        .swap_staged(staged, SWAP_GROUP_BYTES, cursors, &monitor_runs)
        .await
        .map_err(ReplayError::Swap)?;
    stores
        .clickhouse
        .swap_range_counts(scope, counts, cursors, &monitor_runs)
        .await
        .map_err(ReplayError::SwapCounts)?;
    if !rederived.is_empty() {
        stores
            .clickhouse
            .delete_derived_session_rows(tenant, rederived)
            .await
            .map_err(ReplayError::DeleteDerived)?;
    }
    monitor_runs
        .release()
        .await
        .map_err(ReplayError::ReleaseMonitorRuns)?;
    rederive_sharing_sessions(stores, queued, tenant, &sharing).await
}

/// Submits `rewrite` of `partition`, holding off settle passes on the tables they write. Returns
/// why ClickHouse refused it, if it did.
async fn submit_rewrite(
    Stores {
        clickhouse,
        postgres,
    }: &Stores,
    partition: &TablePartition,
    rewrite: PartitionRewrite,
) -> Result<Result<(), ClickHouseError>, ReplayError> {
    // The settle passes delete nothing from raw, and a raw merge may take minutes.
    if matches!(partition.table, PurgedTable::Raw(_)) {
        return Ok(clickhouse.submit_rewrite(partition, rewrite).await);
    }
    let settles = postgres
        .exclude_settle_passes()
        .await
        .map_err(ReplayError::WaitForSettlePasses)?;
    let submitted = clickhouse.submit_rewrite(partition, rewrite).await;
    settles
        .release()
        .await
        .map_err(ReplayError::WaitForSettlePasses)?;
    Ok(submitted)
}

/// Deletes the derived rows of `sessions`, `tenant`'s sessions sharing a call with a secret
/// purge's session, adds the partitions holding them to those `queued`'s purge rewrites, and
/// queues the sessions for each derived table's consumer, which stores them again from the masked
/// rows.
async fn rederive_sharing_sessions(
    stores: &Stores,
    queued: &QueuedStep,
    tenant: TenantId,
    sessions: &[SessionId],
) -> Result<(), ReplayError> {
    if sessions.is_empty() {
        return Ok(());
    }
    let Stores {
        clickhouse,
        postgres,
    } = stores;
    // A settle pass that took an entry before the swap may still store a sharing session's lines
    // from the purged session's unmasked rows; an entry taken later reads the masked rows.
    postgres
        .wait_for_settle_passes()
        .await
        .map_err(ReplayError::WaitForSettlePasses)?;
    record_derived_partitions(stores, queued, tenant, sessions).await?;
    clickhouse
        .delete_derived_session_rows(tenant, sessions)
        .await
        .map_err(ReplayError::DeleteDerived)?;
    enqueue_derived(postgres, tenant, sessions).await
}

/// Queues for each derived table's consumer the sessions a step that replayed `tenant`'s
/// `sessions` can leave with stale derived rows and no new block or linker batch to queue them:
/// each session not in `with_rows`, those with rows now, whose derived rows are stored deleted,
/// and each session whose derived rows can read a row the step removed.
async fn enqueue_stale_derived(
    stores: &Stores,
    tenant: TenantId,
    sessions: &[SessionId],
    with_rows: &BTreeSet<SessionId>,
) -> Result<(), ReplayError> {
    let mut stale = stores
        .clickhouse
        .read_related_sessions(tenant, sessions)
        .await
        .map_err(ReplayError::ReadRelatedSessions)?;
    stale.extend(
        sessions
            .iter()
            .filter(|session| !with_rows.contains(session)),
    );
    if stale.is_empty() {
        return Ok(());
    }
    enqueue_derived(&stores.postgres, tenant, &stale).await
}

/// Queues `tenant`'s `sessions` for each derived table's consumer, due at once, to store them
/// again from their rows as they stand.
async fn enqueue_derived(
    postgres: &Postgres,
    tenant: TenantId,
    sessions: &[SessionId],
) -> Result<(), ReplayError> {
    let entries: Vec<Enqueue> = sessions
        .iter()
        .map(|&session| Enqueue {
            tenant_id: tenant,
            unit: Unit::Session(session),
            seen_at: link::now(),
            ended: true,
        })
        .collect();
    for DerivedTable {
        consumer, version, ..
    } in PurgedTable::DERIVED
    {
        let consumer: LinkerId = consumer.parse().expect("a valid linker id");
        postgres
            .enqueue(&consumer, version, CursorPass::Live, &entries)
            .await
            .map_err(ReplayError::EnqueueDerived)?;
    }
    Ok(())
}

/// Adds the partitions holding `scope`'s rows to those `queued`'s purge rewrites.
async fn record_scope_partitions(
    stores: &Stores,
    queued: &QueuedStep,
    scope: &ReplayScope,
) -> Result<(), ReplayError> {
    let partitions = stores
        .clickhouse
        .read_scope_partitions(scope)
        .await
        .map_err(ReplayError::ReadPartitions)?;
    stores
        .postgres
        .add_purge_partitions(queued.replay, &partitions)
        .await
        .map_err(ReplayError::RecordPartitions)
}

/// Adds `tenant`'s `sessions` and each session sharing a call's `event_id` with one of them
/// to those whose kept match rows `queued`'s purge deletes as it ends.
async fn record_monitor_match_sessions(
    stores: &Stores,
    queued: &QueuedStep,
    tenant: TenantId,
    sessions: &[SessionId],
) -> Result<(), ReplayError> {
    if sessions.is_empty() {
        return Ok(());
    }
    let sharing = stores
        .clickhouse
        .read_sessions_sharing_monitor_match_inputs(tenant, sessions)
        .await
        .map_err(ReplayError::ReadMonitorMatchSharingSessions)?;
    let affected: Vec<SessionId> = sessions.iter().copied().chain(sharing).collect();
    stores
        .postgres
        .add_purge_monitor_match_sessions(queued.replay, &affected)
        .await
        .map_err(ReplayError::RecordMonitorMatchSessions)
}

/// Adds the partitions holding `tenant`'s derived rows of any of `sessions` to those `queued`'s
/// purge rewrites.
async fn record_derived_partitions(
    stores: &Stores,
    queued: &QueuedStep,
    tenant: TenantId,
    sessions: &[SessionId],
) -> Result<(), ReplayError> {
    let partitions = stores
        .clickhouse
        .read_derived_partitions(tenant, sessions)
        .await
        .map_err(ReplayError::ReadPartitions)?;
    stores
        .postgres
        .add_purge_partitions(queued.replay, &partitions)
        .await
        .map_err(ReplayError::RecordPartitions)
}

/// What a session's replay or purge waits for while a scan has a saved plan, read from `rows`,
/// rows of the cursors a replay or purge holds, a harness's and each connector's: the saved
/// plan's scan cursor and its last block.
fn saved_plan_wait(rows: &[CursorRow]) -> Option<String> {
    rows.iter().find_map(|row| {
        let is_saved_scan =
            matches!(row.key(), CursorKey::Scan { .. }) && row.landed_hi() > row.done_hi();
        is_saved_scan.then(|| {
            format!(
                "the session waits for the scan {} to finish its saved plan up to block {}",
                row.key(),
                row.landed_hi()
            )
        })
    })
}

/// The units of `session` `linker` links: the session for a session linker, and for a turn
/// linker its turns in `turns`, the turns of the session each turn linker links.
fn linked_units(linker: &dyn Linker, session: SessionId, turns: &LinkedTurns) -> BTreeSet<Unit> {
    match linker.unit() {
        UnitKind::Session => BTreeSet::from([Unit::Session(session)]),
        UnitKind::Turn => turns
            .get(linker.id())
            .into_iter()
            .flatten()
            .map(|&turn| Unit::Turn { session, turn })
            .collect(),
    }
}

/// Writes `sessions`' records through `writer`, their writer, in the blocks the session index
/// lists for any of them up to each scan's block in `marked`, every one of which the index holds.
async fn write_up_to_mark(
    writer: &mut Writer<'_>,
    harness: &OwnerReplay,
    sessions: &[SessionId],
    marked: &BTreeMap<CursorKey, u64>,
) -> Result<(), ReplayError> {
    let mut blocks = writer
        .stores
        .clickhouse
        .read_session_blocks(writer.scope.tenant_id(), sessions, SESSION_INDEX_VERSION)
        .await
        .map_err(ReplayError::ReadBlocks)?;
    for (&table, streams) in &harness.streams {
        let Some((_, last)) = harness.scan_window(table, &BTreeMap::new(), marked) else {
            continue;
        };
        let listed: Vec<u64> = blocks
            .remove(&table)
            .unwrap_or_default()
            .into_iter()
            .filter(|&block| block <= last)
            .collect();
        writer
            .write_blocks(harness, table, streams, &listed)
            .await?;
    }
    Ok(())
}

/// Each scan's last block whose rows may have landed when `queued`'s batch of sessions was
/// marked, read once the live and settle passes that began before the mark are done: from then
/// on every live pass leaves the sessions' rows to their replay, and no settle pass links them. A saved plan's
/// inserts may have landed in part, so its records count as written up to the plan's last block.
/// A saved plan whose read later goes over the read budget shrinks below that block; nothing of
/// it had landed, so no row is lost or doubled, but the live passes over the blocks between its
/// new end and the mark count the sessions' records as duplicates rather than mapped. `None`
/// while a scan of `harness` has a saved plan, which under the locks is one a failed pass
/// left: the batch then waits for it, still marked, before it stages anything it would only
/// throw away at its swap ([`Runner::lock_for_session_swap`]).
async fn landed_at_mark(
    postgres: &Postgres,
    queued: &QueuedStep,
    harness: &OwnerReplay,
) -> Result<Option<BTreeMap<CursorKey, u64>>, ReplayError> {
    let barrier = postgres
        .lock_cursors(&harness.scan_keys())
        .await
        .map_err(ReplayError::LockCursors)?;
    let wait = saved_plan_wait(barrier.rows());
    let marked = landed_his(barrier.rows());
    barrier.release().await.map_err(ReplayError::Release)?;
    if let Some(wait) = wait {
        postgres
            .wait_step(queued, &wait)
            .await
            .map_err(ReplayError::WaitStep)?;
        return Ok(None);
    }
    postgres
        .wait_for_settle_passes()
        .await
        .map_err(ReplayError::WaitForSettlePasses)?;
    Ok(Some(marked))
}

/// Each cursor's `done_hi`.
fn done_his(rows: &[CursorRow]) -> BTreeMap<CursorKey, u64> {
    rows.iter()
        .map(|row| (row.key().clone(), row.done_hi()))
        .collect()
}

/// Each cursor's last block whose rows may be stored ([`CursorRow::landed_hi`]).
fn landed_his(rows: &[CursorRow]) -> BTreeMap<CursorKey, u64> {
    rows.iter()
        .map(|row| (row.key().clone(), row.landed_hi()))
        .collect()
}

/// Which permit a step's reads hold.
#[derive(Clone, Copy)]
pub(crate) enum Permit {
    /// Each read takes one of the runner's permits and returns it after.
    EachRead,
    /// The caller holds one through every read, as the tail does under the cursor locks.
    Held,
}

/// The records each normalizer counted in one batch, by raw table and normalizer.
type BatchCounts = BTreeMap<RawTable, NormalizerCounts>;

/// Re-maps one batch's records and stages its rows, group by group, each group under its own
/// tokens, counting the records as it goes.
struct Writer<'r> {
    runner: &'r Runner,
    stores: &'r Stores,
    queued: &'r QueuedStep,
    /// The batch's rows: it maps only its tenant's records, and stages only its sessions' rows,
    /// or the rows of no session.
    scope: &'r ReplayScope,
    group: u32,
    written: usize,
    /// The sessions it mapped rows of.
    sessions: BTreeSet<SessionId>,
    counts: BatchCounts,
    /// The record that first wrote each staged row outside the extra fields, which a record's
    /// count reads as a live pass's does.
    first_writers: BTreeSet<RawRef>,
    /// The table, tenant and event of each row a purge removed that it mapped, so only the first
    /// record of each counts as its writer.
    purged_events: PurgedEvents,
}

impl<'r> Writer<'r> {
    const fn new(
        runner: &'r Runner,
        stores: &'r Stores,
        queued: &'r QueuedStep,
        scope: &'r ReplayScope,
    ) -> Self {
        Self {
            runner,
            stores,
            queued,
            scope,
            group: 0,
            written: 0,
            sessions: BTreeSet::new(),
            counts: BatchCounts::new(),
            first_writers: BTreeSet::new(),
            purged_events: BTreeSet::new(),
        }
    }

    /// Takes the batch's record counts, leaving the writer none: a `core_pipeline_range` row per
    /// key each normalizer of `owner` counted, its id apart from every pass's
    /// ([`NormalizerTable::replay_count_id`]).
    fn take_range_count_rows(&mut self, owner: &OwnerReplay) -> Vec<PipelineRangeRow> {
        let versions = owner
            .harness
            .as_ref()
            .map(|harness| &harness.def().versions);
        std::mem::take(&mut self.counts)
            .into_iter()
            .flat_map(|(table, counts)| {
                range_count_rows(
                    counts,
                    &owner.normalizers,
                    versions,
                    table,
                    &self.first_writers,
                    |normalizer| {
                        let replayed = NormalizerTable {
                            normalizer: normalizer.id().clone(),
                            version: normalizer.version(),
                            table,
                        };
                        move |key| replayed.replay_count_id(key)
                    },
                )
            })
            .collect()
    }

    /// Writes the batch's records in the listed `blocks` of `table`, a group of rows per
    /// [`ListedReads`] read, holding a permit for each.
    async fn write_blocks(
        &mut self,
        owner: &OwnerReplay,
        table: RawTable,
        streams: &[StreamName],
        blocks: &[u64],
    ) -> Result<(), ReplayError> {
        let scope = self.scope;
        let keep = |record: &RawRecord| owner.is_in_scope(record, scope);
        let mut reads = ListedReads::new(
            table,
            streams,
            blocks,
            LISTED_BLOCKS_PER_READ,
            RAW_READ_BUDGET_BYTES,
        );
        while let Some(read) = reads.next(self.runner, self.stores, &keep).await? {
            self.write(owner, table, read.records).await?;
        }
        Ok(())
    }

    /// Writes the batch's records in the blocks after `after` and up to `last` of `table`, a
    /// [`RangeReads`] read each, under `permit`.
    async fn write_range(
        &mut self,
        harness: &OwnerReplay,
        table: RawTable,
        streams: &[StreamName],
        after: u64,
        last: u64,
        permit: Permit,
    ) -> Result<(), ReplayError> {
        let scope = self.scope;
        let mut reads = RangeReads::new(
            table,
            streams,
            after,
            last,
            self.runner.blocks_max,
            RAW_READ_BUDGET_BYTES,
        );
        let keep = |record: &RawRecord| harness.is_in_scope(record, scope);
        while let Some(read) = reads.next(self.runner, self.stores, &keep, permit).await? {
            self.write(harness, table, read.records).await?;
        }
        Ok(())
    }

    /// Maps `records` of `table`, the batch's own, with `owner`'s normalizers as its scan of the
    /// table does, and stages the batch's rows of them as one group, a few tables at a time:
    /// once the rows a purge removed are left out, the first row per (table, tenant, `event_id`)
    /// in block order, whichever normalizer maps it.
    async fn write(
        &mut self,
        owner: &OwnerReplay,
        table: RawTable,
        records: Vec<RawRecord>,
    ) -> Result<(), ReplayError> {
        let (stores, scope) = (self.stores, self.scope);
        let (normalizers, harness) = (owner.normalizers.clone(), owner.harness.clone());
        let mut counts = self.counts.remove(&table).unwrap_or_default();
        let sessions = match scope {
            ReplayScope::Sessions { session_ids, .. } => Some(session_ids.clone()),
            _ => None,
        };
        let (mapped, counts) = run_off_workers(move || {
            let mapped = map_records(
                &normalizers,
                &records,
                &mut counts,
                harness.as_deref(),
                None,
                sessions.as_deref(),
            );
            (mapped, counts)
        })
        .await;
        self.counts.insert(table, counts);
        let (purged, rows): (Vec<CoreRow>, Vec<CoreRow>) = mapped
            .into_iter()
            .filter(|row| scope.has_session(row.session_id()))
            .partition(|row| scope.is_purged(row));
        // A record whose rows a purge removed counts as the live pass counted it: the first of
        // each event in block order wrote the row, and each later one found it stored.
        note_purged_writers(&purged, &mut self.purged_events, &mut self.first_writers);
        self.sessions
            .extend(rows.iter().filter_map(CoreRow::session_id));
        let insert_group = self.queued.insert_group(self.group);
        self.group += 1;

        for (table, staged) in stage(stores, scope, TableRows::group(rows), insert_group).await? {
            self.written += staged.row_count;
            self.first_writers.extend(writers_of(table, staged));
        }
        Ok(())
    }
}

/// Stages `tables` in `scope`'s staging under `insert_group`'s tokens, a few at a time, and
/// returns what each table staged, in the order the tables finished.
async fn stage(
    stores: &Stores,
    scope: &ReplayScope,
    tables: Vec<TableRows>,
    insert_group: ReplayInsertGroup,
) -> Result<Vec<(CoreTable, Written)>, ReplayError> {
    // ClickHouse commits an insert whose body it received even once its request is dropped, so a
    // failed table returns only once every other begun table's insert has ended, rather than
    // leave one to land in staging after the next try's.
    run_until_first_failure(tables, TABLES_STAGED_AT_ONCE, |table_rows| async move {
        let table = table_rows.table();
        let staged = stores
            .clickhouse
            .stage_replayed_core(table_rows, insert_group, scope)
            .await
            .map_err(|source| ReplayError::Stage { table, source })?;
        Ok((table, staged))
    })
    .await
}

/// A clock of a batch's phases, for its progress event: each lap runs from the previous one's
/// end, or from the start.
struct Stopwatch {
    lap_start: Instant,
}

impl Stopwatch {
    fn start() -> Self {
        Self {
            lap_start: monotonic_now(),
        }
    }

    /// The time since the current lap started.
    fn lap(&mut self) -> Duration {
        let now = monotonic_now();
        now.duration_since(std::mem::replace(&mut self.lap_start, now))
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "a batch's phase times go only to its progress event; no row depends on them"
)]
fn monotonic_now() -> Instant {
    Instant::now()
}

/// How often the compaction after a replay and the link sweep check whether their mutation is done
/// and whether a run has started.
const COMPACTION_POLL: Duration = Duration::from_millis(200);

/// How often a pass runs with no run left, to kill a failed rewrite, apply due patch parts and sweep
/// the links.
const UPKEEP_EVERY: Duration = Duration::from_mins(1);

/// How many times the runner's memory headroom must be free for a link sweep to start: 1 GiB at
/// the default 256 MiB, as a first sweep of tens of millions of rows peaked at 824 MiB.
const LINK_SWEEP_HEADROOMS: u64 = 4;

/// The most staged bytes one table's swap of a batch takes at once, so a reader misses a
/// session's rows of the table for under about 1 s: about half a second at the slowest insert
/// rate measured, 29 MiB/s.
const SWAP_GROUP_BYTES: u64 = 16 << 20;

/// The most tables one group of a batch's rows stages at once. The batch holds one of the scan
/// passes' permits meanwhile, and each table's existence checks and inserts carry one
/// read's rows of its sessions, which the read budget bounds as it bounds a live pass's, so a few
/// at a time cut the batch's round trips without loading ClickHouse much more than one pass does.
const TABLES_STAGED_AT_ONCE: NonZeroUsize = NonZeroUsize::new(4).expect("4 is not zero");

/// The most listed blocks one read of a step's blocks takes. Such a read costs about what a read
/// of 8 blocks does, as each reads the block number of every row of their parts and a row's other
/// columns only where its block is listed, and each read is a group of staged rows, whose
/// existence checks cost a query per core table.
const LISTED_BLOCKS_PER_READ: usize = 4096;

/// A step's reads of its listed blocks of one raw table, in block order: up to a number of
/// blocks each, a number halved for that read and every later one whenever a read streams more
/// than its budget of records. The reads after the first halving are bounded by their blocks'
/// times, so a step of many small reads doesn't scan its parts whole for each.
pub(crate) struct ListedReads<'b> {
    table: RawTable,
    streams: &'b [StreamName],
    groups: BlockGroups<'b>,
    budget_bytes: usize,
    /// The least and greatest time of the records of `streams` in each block left at the first
    /// halving, read then; `None` before it.
    block_times: Option<BTreeMap<u64, RangeInclusive<DateTime<Utc>>>>,
}

/// One read of [`ListedReads`]: the records it kept, with the permit it holds until it is
/// dropped.
pub(crate) struct StepRead<'r> {
    _permit: Option<SemaphorePermit<'r>>,
    pub(crate) records: Vec<RawRecord>,
}

/// One read of [`RangeReads`]: the blocks it read and the records it kept, with the permit it
/// holds until it is dropped.
pub(crate) struct RangeRead<'r> {
    _permit: Option<SemaphorePermit<'r>>,
    pub(crate) range: BlockRange,
    pub(crate) records: Vec<RawRecord>,
}

impl<'b> ListedReads<'b> {
    /// The reads of `blocks` of `streams` in `table`, of up to `blocks_per_read` blocks each,
    /// each streaming at most `budget_bytes` of records.
    pub(crate) fn new(
        table: RawTable,
        streams: &'b [StreamName],
        blocks: &'b [u64],
        blocks_per_read: usize,
        budget_bytes: usize,
    ) -> Self {
        Self {
            table,
            streams,
            groups: BlockGroups::new(blocks, blocks_per_read),
            budget_bytes,
            block_times: None,
        }
    }

    /// The next read's records that `keep` accepts, read holding one of `runner`'s permits once
    /// ClickHouse has its headroom free; `None` once every block is read.
    pub(crate) async fn next<'r>(
        &mut self,
        runner: &'r Runner,
        stores: &Stores,
        keep: &(dyn Fn(&RawRecord) -> bool + Sync),
    ) -> Result<Option<StepRead<'r>>, ReplayError> {
        while let Some(blocks) = self.groups.next() {
            let read_times = match &self.block_times {
                None => ReadTimes::Any,
                Some(times) => match times_of(blocks, times) {
                    Some(times) => ReadTimes::Within(times),
                    // No block of the group holds a record of the streams.
                    None => continue,
                },
            };
            runner.wait_for_headroom(stores).await?;
            let permit = runner.acquire(Permit::EachRead).await;
            let read = stores
                .clickhouse
                .read_raw_blocks(
                    self.table,
                    blocks,
                    self.streams,
                    &read_times,
                    keep,
                    self.budget_bytes,
                )
                .await
                .map_err(ReplayError::ReadRaw)?;
            if let Some(read) = read {
                return Ok(Some(StepRead {
                    _permit: permit,
                    records: read.records,
                }));
            }
            self.groups.halve();
            if self.block_times.is_none() {
                let times = stores
                    .clickhouse
                    .read_block_times(self.table, self.groups.rest(), self.streams)
                    .await
                    .map_err(ReplayError::ReadRaw)?;
                self.block_times = Some(times);
            }
        }
        Ok(None)
    }
}

/// The least and greatest of the `times` of `blocks`; `None` when none of them has any.
fn times_of(
    blocks: &[u64],
    times: &BTreeMap<u64, RangeInclusive<DateTime<Utc>>>,
) -> Option<RangeInclusive<DateTime<Utc>>> {
    blocks
        .iter()
        .filter_map(|block| times.get(block).cloned())
        .reduce(|a, b| *a.start().min(b.start())..=*a.end().max(b.end()))
}

/// The groups of a step's listed blocks of one raw table, taken in block order.
struct BlockGroups<'b> {
    blocks: &'b [u64],
    /// How many of `blocks` the groups taken before the last one hold.
    start: usize,
    /// How many blocks the group taken last holds, until it is halved.
    taken: usize,
    /// The most blocks a group takes: halved with each group whose read passes its budget, and
    /// kept for every later group.
    blocks_per_read: usize,
}

impl<'b> BlockGroups<'b> {
    /// `blocks`, in order, in groups of up to `blocks_per_read`.
    fn new(blocks: &'b [u64], blocks_per_read: usize) -> Self {
        Self {
            blocks,
            start: 0,
            taken: 0,
            blocks_per_read,
        }
    }

    /// Puts back the group taken last, of two or more blocks, whose read passed its budget, and
    /// halves the blocks it and every later group take, so a step halves its groups down to a
    /// size that fits once, not once per group.
    fn halve(&mut self) {
        self.blocks_per_read = (std::mem::take(&mut self.taken) / 2).max(1);
    }

    /// The blocks after the groups taken before the last one.
    fn rest(&self) -> &'b [u64] {
        let (_, rest) = self.blocks.split_at(self.start);
        rest
    }
}

impl<'b> Iterator for BlockGroups<'b> {
    type Item = &'b [u64];

    /// The next group, after the one taken last unless that one was halved; `None` once every
    /// block is taken.
    fn next(&mut self) -> Option<Self::Item> {
        self.start += std::mem::take(&mut self.taken);
        let rest = self.rest();
        let (blocks, _) = rest.split_at(self.blocks_per_read.min(rest.len()));
        if blocks.is_empty() {
            return None;
        }
        self.taken = blocks.len();
        Some(blocks)
    }
}

/// A step's reads of the blocks of one raw table in a range, in block order, as a scan's pass
/// reads them ([`read_fitting`]): up to a number of blocks each, halved for that read and every
/// later one whenever a read streams more than its budget of records, down to a single block,
/// which is read whole.
pub(crate) struct RangeReads<'s> {
    table: RawTable,
    streams: &'s [StreamName],
    /// The last block read.
    done: u64,
    /// The last block to read.
    last: u64,
    blocks: PassBlocks,
    budget_bytes: usize,
}

impl<'s> RangeReads<'s> {
    /// The reads of `streams` in `table` after block `after` and up to `last`, of up to
    /// `blocks_max` blocks each, each streaming at most `budget_bytes` of records.
    pub(crate) const fn new(
        table: RawTable,
        streams: &'s [StreamName],
        after: u64,
        last: u64,
        blocks_max: NonZeroU64,
        budget_bytes: usize,
    ) -> Self {
        Self {
            table,
            streams,
            done: after,
            last,
            blocks: PassBlocks::new(blocks_max),
            budget_bytes,
        }
    }

    /// The next read's blocks, with their records that `keep` accepts in block order, read under
    /// `permit`: for [`Permit::EachRead`], holding one of `runner`'s permits once ClickHouse has
    /// its headroom free; `None` once every block is read.
    pub(crate) async fn next<'r>(
        &mut self,
        runner: &'r Runner,
        stores: &Stores,
        keep: &(dyn Fn(&RawRecord) -> bool + Sync),
        permit: Permit,
    ) -> Result<Option<RangeRead<'r>>, ReplayError> {
        let blocks = self.blocks.count().get();
        let read_last = self.last.min(self.done.saturating_add(blocks));
        let Ok(range) = BlockRange::new(self.done + 1, read_last) else {
            return Ok(None);
        };
        // A read under a held permit is the tail's, under the cursor locks, which live passes
        // wait on: it never waits for memory.
        if matches!(permit, Permit::EachRead) {
            runner.wait_for_headroom(stores).await?;
        }
        let held = runner.acquire(permit).await;
        let read = read_fitting(
            range,
            &self.blocks,
            self.budget_bytes,
            |range, budget_bytes| {
                stores
                    .clickhouse
                    .read_raw(self.table, range, self.streams, keep, budget_bytes)
            },
        )
        .await
        .map_err(ReplayError::ReadRaw)?;
        self.done = read.range.hi();
        Ok(Some(RangeRead {
            _permit: held,
            range: read.range,
            records: read.records,
        }))
    }
}

/// A replay pass failed. A failure after its batch began leaves every step of it marked, and the
/// next pass tries the batch again.
#[derive(Debug, Error)]
pub(crate) enum ReplayError {
    /// Taking or releasing the replay pass's lock failed.
    #[error("cannot hold the replay pass lock")]
    HoldReplayPass(#[source] PostgresError),
    #[error("cannot record the replaced usage")]
    Usage(#[source] PostgresError),
    /// Reading the sessions whose stored rows a block step replaces failed.
    #[error("cannot read the block step's sessions")]
    ReadScopeSessions(#[source] ClickHouseError),
    /// Saving a block step's sessions and old turns failed.
    #[error("cannot save the block step's sessions and turns")]
    SaveBlockSessions(#[source] PostgresError),
    /// Reading the replay runs failed.
    #[error("cannot read the replay runs")]
    ReadRuns(#[source] PostgresError),
    /// Reading the turns the session's turn linkers link failed.
    #[error("cannot read the session's linked turns")]
    ReadTurns(#[source] ClickHouseError),
    /// Saving the turns the session's turn linkers link failed.
    #[error("cannot save the session's linked turns")]
    SaveTurns(#[source] PostgresError),
    /// Deleting the session's link batches failed.
    #[error("cannot delete the session's link batches")]
    DeleteLinks(#[source] ClickHouseError),
    /// Removing the queued entries of the session's gone units failed.
    #[error("cannot remove the queued entries of the session's gone units")]
    Dequeue(#[source] PostgresError),
    /// Queuing the session's units for its harness's linkers failed.
    #[error("cannot queue the session's units for relinking")]
    Enqueue(#[source] PostgresError),
    /// Reading ClickHouse's free memory failed.
    #[error("cannot read ClickHouse's free memory")]
    ReadHeadroom(#[source] ClickHouseError),
    /// Recording the runs' low-disk stalls failed.
    #[error("cannot record the replay runs' low-disk stalls")]
    RecordLowDiskStalls(#[source] PostgresError),
    /// Clearing the runs' low-disk stalls failed.
    #[error("cannot clear the replay runs' low-disk stalls")]
    ClearLowDiskStalls(#[source] PostgresError),
    /// Reading ClickHouse's free disk failed.
    #[error("cannot read ClickHouse's free disk")]
    ReadDisk(#[source] ClickHouseError),
    /// Reading where cursors stand failed.
    #[error("cannot read where the cursors stand")]
    ReadProgress(#[source] PostgresError),
    /// Reading a run's steps, from the session index or a connector's raw tables, failed.
    #[error("cannot read the run's steps")]
    ReadSteps(#[source] ClickHouseError),
    /// Reading which streams' session indexes are whole failed.
    #[error("cannot read which session indexes are whole")]
    ReadWholeIndexes(#[source] PostgresError),
    /// Rebuilding a stream's session index from raw failed.
    #[error("cannot rebuild the session index of {stream}")]
    RebuildIndex {
        /// The stream whose index it was rebuilding.
        stream: IndexedStream,
        #[source]
        source: Box<ReplayError>,
    },
    /// Inserting the session index rows of a rebuild's read failed.
    #[error("cannot insert the rebuilt session index rows")]
    InsertSessionBlocks(#[source] ClickHouseError),
    /// Recording a rebuilt stream's index version failed.
    #[error("cannot record the rebuilt stream's index version")]
    RecordIndexVersion(#[source] PostgresError),
    /// Listing a run's steps failed.
    #[error("cannot list the run's steps")]
    ListSteps(#[source] PostgresError),
    /// Swapping the step's record counts in failed.
    #[error("cannot swap the step's record counts in")]
    SwapCounts(#[source] ClickHouseError),
    /// Waiting for a pending mutation that removes rows failed.
    #[error("cannot wait for the mutations that remove rows")]
    WaitForRowRemovals(#[source] ClickHouseError),
    /// Beginning the next step failed.
    #[error("cannot begin the next step")]
    BeginStep(#[source] PostgresError),
    /// The step's harness or connector doesn't run on this server.
    #[error("harness or connector {0} doesn't run on this server")]
    UnknownOwner(ExtId),
    /// Locking the owner's cursors failed.
    #[error("cannot lock the owner's cursors")]
    LockCursors(#[source] PostgresError),
    /// Deleting a session's rows of the derived tables failed.
    #[error("cannot delete the session's derived rows")]
    DeleteDerived(#[source] ClickHouseError),
    /// Reading the sessions sharing a call with a secret purge's session failed.
    #[error("cannot read the sessions sharing a call with the session")]
    ReadSharingSessions(#[source] ClickHouseError),
    /// Reading the sessions whose derived rows can read the replayed sessions' rows failed.
    #[error("cannot read the sessions related to the replayed ones")]
    ReadRelatedSessions(#[source] ClickHouseError),
    /// Queuing a session a replay left with no rows, one related to a replayed session, or the
    /// sessions sharing a call with a secret purge's session, for the derived tables' consumers
    /// failed.
    #[error("cannot queue sessions for their derived rows")]
    EnqueueDerived(#[source] PostgresError),
    /// Waiting for the settle passes failed.
    #[error("cannot wait for the settle passes")]
    WaitForSettlePasses(#[source] PostgresError),
    /// Releasing the owner's cursors failed.
    #[error("cannot release the owner's cursors")]
    Release(#[source] PostgresError),
    /// Creating or emptying the staging tables failed.
    #[error("cannot create or empty the staging tables")]
    PrepareStaging(#[source] ClickHouseError),
    /// Holding monitor runs off for the swap failed.
    #[error("cannot hold monitor runs off for the swap")]
    ExcludeMonitorRuns(#[source] PostgresError),
    /// Letting monitor runs read again after the swap failed.
    #[error("cannot let monitor runs read again after the swap")]
    ReleaseMonitorRuns(#[source] PostgresError),
    /// Reading the sessions sharing a monitor match input's `event_id` with a session or secret
    /// purge's sessions failed.
    #[error("cannot read the sessions sharing a monitor match input with the purge's sessions")]
    ReadMonitorMatchSharingSessions(#[source] ClickHouseError),
    /// Recording the sessions whose kept monitor match rows the purge deletes failed.
    #[error("cannot record the sessions whose monitor match rows the purge deletes")]
    RecordMonitorMatchSessions(#[source] PostgresError),
    /// Swapping the step's staged rows in for its old ones failed.
    #[error("cannot swap the step's staged rows in")]
    Swap(#[source] ClickHouseError),
    /// Reading the session's blocks from the session index failed.
    #[error("cannot read the session's blocks")]
    ReadBlocks(#[source] ClickHouseError),
    /// Reading raw records failed.
    #[error("cannot read the step's raw records")]
    ReadRaw(#[source] ClickHouseError),
    /// Staging the step's rows of `table` failed.
    #[error("cannot stage the step's {table} rows")]
    Stage {
        /// The core table the rows belong to.
        table: CoreTable,
        /// The step of the insert that failed.
        #[source]
        source: InsertCoreError,
    },
    /// Marking the step done failed.
    #[error("cannot mark the step done")]
    FinishStep(#[source] PostgresError),
    /// Putting back a step that waits for its scan failed.
    #[error("cannot put the waiting step back in its queue")]
    HoldStep(#[source] PostgresError),
    /// Recording what a session's step waits for failed.
    #[error("cannot record what the step waits for")]
    WaitStep(#[source] PostgresError),
    /// Checking whether an expired session has gone on, or keeping one that has, failed.
    #[error("cannot check whether the expired session has gone on")]
    CheckExpiry(#[source] ExpiryError),
    /// Reading the purge of the step failed.
    #[error("cannot read the step's purge")]
    ReadPurge(#[source] PostgresError),
    /// The step's run has no purge.
    #[error("the step's run has no purge")]
    MissingPurge,
    /// Listing the session as deleted failed.
    #[error("cannot list the session as deleted")]
    ListDeleted(#[source] DeletedSessionsError),
    /// Storing the call lines that keep a deleted session's usage failed.
    #[error("cannot store the usage the session's deletion keeps")]
    StoreUsage(#[source] StoreCallLinesError),
    /// Reading the raw tables' heads failed.
    #[error("cannot read the raw tables' heads")]
    ReadHeads(#[source] ClickHouseError),
    /// A block replay's raw table is absent.
    #[error("raw table {0} is absent")]
    MissingRawTable(RawTable),
    /// Pinning the block step's source table identity failed.
    #[error("cannot pin the block step's raw table identity")]
    PinBlockSource(#[source] PostgresError),
    /// An earlier attempt did not record which raw-table incarnation it read.
    #[error("previously attempted block step of {0} has an unknown raw table identity")]
    UnknownRawIdentity(RawTable),
    /// A block replay cannot swap rows read from another raw-table incarnation.
    #[error("raw table {raw_table} changed identity from {expected} to {found:?}")]
    RawTableChanged {
        raw_table: RawTable,
        expected: Uuid,
        found: Option<Uuid>,
    },
    /// Counting the rows a session purge deletes failed.
    #[error("cannot count the session's rows")]
    CountRows(#[source] ClickHouseError),
    /// Reading the partitions a purge's writes touch failed.
    #[error("cannot read the partitions the purge touches")]
    ReadPartitions(#[source] ClickHouseError),
    /// Storing a session purge's counts failed.
    #[error("cannot store the purge's counts")]
    RecordCounts(#[source] PostgresError),
    /// Storing the partitions a purge's writes touch failed.
    #[error("cannot store the partitions the purge touches")]
    RecordPartitions(#[source] PostgresError),
    /// Deleting a session's raw records failed.
    #[error("cannot delete the session's raw records")]
    DeleteRaw(#[source] ClickHouseError),
    /// Deleting a session's rows, links or index failed.
    #[error("cannot delete the session's rows")]
    DeleteRows(#[source] ClickHouseError),
    /// Reading a secret purge's matches failed.
    #[error("cannot read the secret purge's matches")]
    ReadMatches(#[source] PostgresError),
    /// Masking a secret in raw failed.
    #[error("cannot mask the secret in raw")]
    MaskRaw(#[source] ClickHouseError),
    /// Reading how far a tenant's session purges reached failed.
    #[error("cannot read how far the tenant's session purges reached")]
    ReadPurgeReach(#[source] PostgresError),
    /// Reading the purges whose partitions wait to be rewritten failed.
    #[error("cannot read the purges to rewrite")]
    ReadPurges(#[source] PostgresError),
    /// Rewriting a purge's partitions without the old bytes failed.
    #[error("cannot rewrite the purge's partitions")]
    RewritePartitions(#[source] ClickHouseError),
    /// Ending a rewritten purge, which deletes its sessions' kept monitor match rows, failed.
    #[error("cannot end the rewritten purge")]
    EndPurge(#[source] PostgresError),
    /// Reading the partitions holding dead rows of the tables a replay deletes from failed.
    #[error("cannot read the partitions holding dead rows")]
    ReadPartitionsWithDeadRows(#[source] ClickHouseError),
    /// Reading the partitions of the superseded batches' tables holding patch parts not yet
    /// applied or masked rows failed.
    #[error("cannot read the partitions holding unapplied patch parts")]
    ReadPatchedPartitions(#[source] ClickHouseError),
    /// Deleting the superseded link batches failed.
    #[error("cannot delete the superseded link batches")]
    SweepLinks(#[source] ClickHouseError),
    /// Rewriting a partition without its dead rows failed.
    #[error(
        "cannot rewrite partition {} of {} without its dead rows",
        .partition.partition.as_str(),
        .partition.table
    )]
    Compact {
        /// The partition.
        partition: TablePartition,
        /// The rewrite that failed.
        rewrite: PartitionRewrite,
        /// Its submission's or its mutation's error.
        #[source]
        source: ClickHouseError,
    },
    /// Killing the failed partition rewrites and link sweep failed.
    #[error("cannot kill the failed partition rewrites")]
    KillFailedRewrites(#[source] ClickHouseError),
    /// Marking the ended replay runs compacted failed.
    #[error("cannot mark the replay runs compacted")]
    MarkCompacted(#[source] PostgresError),
    /// Reading what the agents said of files written anew, or where their lines are, failed.
    #[error("cannot read the files written anew")]
    ReadReadings(#[source] ClickHouseError),
    /// Storing or reading the known files written anew failed.
    #[error("cannot store the files written anew")]
    StoreReadings(#[source] PostgresError),
    /// Marking the records a file written anew replaced failed.
    #[error("cannot mark the replaced records")]
    MarkReplaced(#[source] ClickHouseError),
    /// Queuing every day's slow thresholds after a purge or replay ended failed.
    #[error("cannot queue every day's slow thresholds")]
    QueueEveryDay(#[source] link::QueueEveryDayError),
}

/// Whether a replay run, a purge's included, hasn't ended.
async fn has_unfinished_replay(postgres: &Postgres) -> Result<bool, ReplayError> {
    postgres
        .has_unfinished_replay()
        .await
        .map_err(ReplayError::ReadRuns)
}

/// Checks the current raw identity against the step's persisted pin and staged source, without
/// retargeting the step. The caller holds the scan locks and swaps only after this succeeds.
async fn check_block_source(
    stores: &Stores,
    step: &BlockStep,
    source_uuid: Uuid,
) -> Result<(), ReplayError> {
    let table = step.raw_table();
    let current_uuid = read_raw_heads(stores)
        .await?
        .get(&table)
        .map(|head| head.uuid);
    let expected = stores
        .postgres
        .pin_block_source(step.queued(), source_uuid)
        .await
        .map_err(ReplayError::PinBlockSource)?
        .ok_or(ReplayError::UnknownRawIdentity(table))?;
    if current_uuid != Some(expected) || expected != source_uuid {
        return Err(ReplayError::RawTableChanged {
            raw_table: table,
            expected,
            found: current_uuid,
        });
    }
    Ok(())
}

/// The identity and block span of every raw table present in the same head snapshot.
async fn read_raw_heads(stores: &Stores) -> Result<BTreeMap<RawTable, TableHead>, ReplayError> {
    let heads = stores
        .clickhouse
        .read_heads()
        .await
        .map_err(ReplayError::ReadHeads)?;
    Ok(RawTable::ALL
        .iter()
        .filter_map(|&table| Some((table, heads.get(SourceTable::Raw(table))?)))
        .collect())
}

/// Where each scan of `connector` stands, with the streams it reads of its raw table: the last
/// block whose rows its scan may have stored, a saved plan's included, 0 for a scan with no
/// cursor yet.
async fn read_scanned_up_to<'c>(
    stores: &Stores,
    connector: &'c OwnerReplay,
) -> Result<BTreeMap<RawTable, StreamsUpTo<'c>>, ReplayError> {
    // A saved plan's inserts may have landed in part, and its rerun inserts only rows not yet
    // stored, so the run lists its blocks too.
    let landed = landed_his(
        &stores
            .postgres
            .cursors(&connector.scan_keys())
            .await
            .map_err(ReplayError::ReadProgress)?,
    );
    Ok(connector
        .streams
        .iter()
        .map(|(&table, streams)| {
            let last = landed.get(&connector.scan_key(table)).copied().unwrap_or(0);
            (table, StreamsUpTo { streams, last })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use std::future::IntoFuture as _;
    use std::time::Duration;

    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::{TcpListener, TcpStream};
    use tower::ServiceExt as _;

    use super::*;

    #[test]
    fn a_shared_reply_is_purged_with_either_session_and_a_subagents_only_with_it() {
        let harness: Arc<dyn Harness> = Arc::new(scry_harness_claude_code::ClaudeCode::default());
        let owner = OwnerReplay::harness(&harness);
        let session = |name: &str| {
            SessionId::derive(
                scry_schema::Owner::Harness(&harness.def().kind),
                &[&name.parse().expect("valid session")],
            )
        };
        let record = |agent: Option<&str>| {
            let body = serde_json::json!({
                "type": "assistant", "timestamp": "2026-01-02T03:04:05Z", "sessionId": "fork",
                "requestSessionId": "original", "requestId": "call", "agentId": agent,
                "isSidechain": agent.is_some(), "message": {"model": "m", "id": "message"}
            });
            let mut raw = crate::fixtures::transcript_record(
                0,
                1,
                chrono::DateTime::UNIX_EPOCH,
                &body.to_string(),
                &[],
            );
            raw.stream = "claude-code.transcript".parse().expect("valid stream");
            raw
        };
        let fork = record(None);
        let child = record(Some("child"));
        let purge =
            |raw: &RawRecord, name| owner.is_purged_with(raw, raw.tenant_id, session(name), None);
        assert!(purge(&fork, "original"));
        assert!(purge(&fork, "fork"));
        assert!(!purge(&fork, "child"));
        assert!(purge(&child, "child"));
        assert!(!purge(&child, "fork"));
        assert!(!purge(&child, "original"));
    }

    #[test]
    fn replay_announces_a_facts_change_for_each_session_in_the_batch() {
        let (live, mut events) = broadcast::channel(4);
        let runner = Runner::new(&[], &[], &ServerConfig::default()).with_live(&live);
        let tenant_id = scry_store::test_util::site_tenant();
        let sessions = [1, 2].map(|id| SessionId::from_bytes([id; 16]));
        runner.announce_replaying(tenant_id, &sessions);
        for session_id in sessions {
            assert_eq!(
                events.try_recv().expect("a replay announcement"),
                LiveEvent::SessionChanged(SessionChange {
                    tenant_id,
                    session_id,
                    part: SessionPart::Facts { tree_id: None },
                })
            );
        }
        assert!(events.is_empty());
    }

    #[test]
    fn only_an_unfinished_scan_plan_holds_up_a_session() {
        let scan = |table| CursorKey::Scan {
            owner: "synthetic".parse().expect("valid owner"),
            table,
        };
        let linker = CursorKey::Linker {
            id: "synthetic.root_session".parse().expect("valid linker"),
            version: 1,
            table: CoreTable::Session,
            pass: CursorPass::Live,
        };
        let mut rows = vec![
            CursorRow::live_with_plan_for_test(linker, 1, 5),
            CursorRow::live_for_test(scan(RawTable::Traces), 8),
        ];
        assert_eq!(saved_plan_wait(&rows), None);
        rows.push(CursorRow::live_with_plan_for_test(
            scan(RawTable::Logs),
            4,
            9,
        ));
        assert_eq!(
            saved_plan_wait(&rows).as_deref(),
            Some(
                "the session waits for the scan synthetic/scan raw_otel_logs live to finish its saved plan up to block 9"
            )
        );
    }

    /// The real body check behind the real layer, without the stores a replay needs.
    fn admin_without_stores() -> Router {
        let replay = post(|request| async { parse(request).map(|_| StatusCode::ACCEPTED) });
        routes::<()>(replay)
    }

    async fn status_with_host(host: &str, content_type: &str, body: &'static str) -> StatusCode {
        let request = Request::post("/api/v0/admin/replay")
            .header(header::HOST, host)
            .header(header::CONTENT_TYPE, content_type)
            .body(Body::from(body))
            .expect("a valid request");
        admin_without_stores()
            .oneshot(request)
            .await
            .expect("the router is infallible")
            .status()
    }

    async fn status(content_type: &str, body: &'static str) -> StatusCode {
        status_with_host("127.0.0.1:4321", content_type, body).await
    }

    const ALL: &str = r#"{"scope":"all"}"#;

    #[tokio::test]
    async fn only_a_loopback_host_reaches_the_replay() {
        for host in [
            "127.0.0.1:4321",
            "localhost:4321",
            "[::1]:4321",
            "localhost",
        ] {
            assert_eq!(
                status_with_host(host, "application/json", ALL).await,
                StatusCode::ACCEPTED,
                "{host}"
            );
        }
        // A page that rebound its own name to 127.0.0.1 still sends that name.
        for host in ["evil.example:4321", "127.0.0.1.evil.example", ""] {
            assert_eq!(
                status_with_host(host, "application/json", ALL).await,
                StatusCode::BAD_REQUEST,
                "{host}"
            );
        }
    }

    #[tokio::test]
    async fn only_a_json_replay_request_reaches_the_replay() {
        // What a cross-origin form or no-cors fetch can send without a preflight.
        for simple in [
            "application/x-www-form-urlencoded",
            "text/plain",
            "multipart/form-data",
        ] {
            assert_eq!(
                status(simple, ALL).await,
                StatusCode::BAD_REQUEST,
                "{simple}"
            );
        }
        for invalid in [
            "{}",
            r#"{"scope":"all","extra":1}"#,
            r#"{"scope":"session"}"#,
            r#"{"scope":"session","session_id":"not hex"}"#,
            r#"{"scope":"owner"}"#,
            r#"{"scope":"owner","owner":"Not An Id"}"#,
        ] {
            assert_eq!(
                status("application/json", invalid).await,
                StatusCode::BAD_REQUEST,
                "{invalid}"
            );
        }
        assert_eq!(
            status(
                "application/json",
                r#"{"scope":"session","session_id":"0123456789abcdef0123456789abcdef"}"#
            )
            .await,
            StatusCode::ACCEPTED
        );
        assert_eq!(
            status("application/json", r#"{"scope":"owner","owner":"scry"}"#).await,
            StatusCode::ACCEPTED
        );
        assert_eq!(status("application/json", ALL).await, StatusCode::ACCEPTED);
    }

    #[tokio::test]
    async fn the_request_scry_replay_sends_reaches_the_replay() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("binds");
        let address = listener.local_addr().expect("a bound address");
        let server = tokio::spawn(axum::serve(listener, admin_without_stores()).into_future());
        let session = ReplayRequest::Session {
            session_id: SessionId::from_bytes([0xab; 16]),
        };
        for request in [ReplayRequest::All {}, session] {
            let mut connection = TcpStream::connect(address).await.expect("connects");
            connection
                .write_all(&request.to_http(&SignInKey::new("synthetic-key")))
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
            assert!(response.starts_with("HTTP/1.0 202"), "{response}");
        }
        server.abort();
    }

    #[test]
    fn listed_blocks_are_read_in_block_order_before_and_after_a_halving() {
        let blocks: Vec<u64> = (1..=10).collect();
        let mut groups = BlockGroups::new(&blocks, 4);

        // A halved group's first half comes next, and the later groups take as many blocks.
        assert_eq!(groups.next(), Some(&[1, 2, 3, 4][..]));
        groups.halve();
        assert_eq!(groups.next(), Some(&[1, 2][..]));
        assert_eq!(groups.next(), Some(&[3, 4][..]));
        assert_eq!(groups.next(), Some(&[5, 6][..]));

        // Halving down to single blocks takes one block a group.
        groups.halve();
        for block in [5, 6, 7, 8, 9, 10] {
            assert_eq!(groups.next(), Some(&[block][..]));
        }
        assert_eq!(groups.next(), None);
    }

    #[test]
    fn a_step_halves_its_listed_reads_down_to_the_size_that_fits_once() {
        // (blocks, the most blocks a read fits, the reads over budget, the reads within it)
        let cases = [
            (16_384, 4096, 0, 4),
            (16_384, 512, 3, 32),
            (10_000, 600, 3, 20),
            (16_384, 1, 12, 16_384),
            (100, 512, 0, 1),
        ];
        for (count, fits, over_budget, within_budget) in cases {
            let blocks: Vec<u64> = (1..=count).collect();
            let mut groups = BlockGroups::new(&blocks, 4096);
            let (mut over, mut within, mut read) = (0, 0, Vec::new());
            while let Some(group) = groups.next() {
                if group.len() > fits {
                    over += 1;
                    groups.halve();
                } else {
                    within += 1;
                    read.extend_from_slice(group);
                }
            }
            assert_eq!(
                (over, within),
                (over_budget, within_budget),
                "{count} blocks fitting {fits}"
            );
            assert_eq!(read, blocks, "{count} blocks fitting {fits}");
        }
    }

    #[test]
    fn a_failed_step_names_its_whole_cause() {
        #[derive(Debug, Error)]
        #[error("cannot begin the next step")]
        struct Outer(#[source] std::io::Error);
        let error = Outer(std::io::Error::other("connection reset"));
        assert_eq!(
            failed_step(&error),
            Problem::detailed(
                ProblemKind::Internal,
                "cannot begin the next step: connection reset".to_owned()
            )
        );
    }
}
