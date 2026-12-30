//! Session expiry: with `delete_sessions_after_days` set, a loop queues the purge of each session
//! idle for longer, which the replay runner carries out as it does one a person asked for.

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use scry_schema::TenantId;
use scry_store::server::expiry::REQUESTED_BY;
use scry_store::server::replay::{ReplayRun, ReplayStallKind};
use scry_store::{ClickHouseError, PostgresError};
use thiserror::Error;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{Instrument as _, info, info_span};

use crate::failures::LoopKey;
use crate::link;
use crate::repeat::{IdleWait, Progress, repeat};
use crate::session_index::SESSION_INDEX_VERSION;
use crate::{App, ServerConfig, ServerError, Stores};

/// How long the loop waits after a start, so what the harnesses wrote while scry was down is in
/// before it looks for idle sessions.
const START_WAIT: Duration = Duration::from_mins(5);

/// How long the loop waits after a pass that found no expired session.
const POLL: Duration = Duration::from_hours(1);

/// How long the loop waits before it looks again whether the last batch is done, which leaves live
/// work and a replay asked for meanwhile room between two batches.
const BATCH_WAIT: Duration = Duration::from_mins(1);

/// The most sessions one batch deletes. A batch rewrites each partition its sessions sit in once,
/// so a larger one costs a backlog fewer rewrites, and a smaller one holds up a purge a person asks
/// for meanwhile for less time.
const BATCH_SESSIONS: u32 = 50;

/// Takes back the purges an earlier start queued, but one begun, so a restart under a longer limit,
/// or none, deletes nothing more. It must run before the replay runner starts.
pub(crate) async fn withdraw_queued(stores: &Stores) -> Result<(), ServerError> {
    stores
        .postgres
        .withdraw_expiry_purges()
        .await
        .map_err(ServerError::WithdrawExpiry)
}

/// Starts the loop on `tracker`, which deletes `tenant`'s expired sessions a batch at a time until
/// `cancel`; starts nothing while `config` sets no expiry.
pub(crate) fn spawn(
    app: &Arc<App>,
    config: &ServerConfig,
    tenant: TenantId,
    tracker: &TaskTracker,
    cancel: &CancellationToken,
) {
    let Some(expiry) = config.delete_sessions_after_days else {
        return;
    };
    let (stores, failures) = (Arc::clone(&app.stores), Arc::clone(&app.failures));
    let looped = repeat(
        cancel.clone(),
        POLL,
        IdleWait::Poll,
        move || {
            let stores = Arc::clone(&stores);
            let cutoff = expiry.cutoff(link::now().into()).into();
            async move { pass(&stores, tenant, cutoff).await }
        },
        move |ended| failures.record_now(&LoopKey::Expiry, ended),
    );
    let cancel = cancel.clone();
    tracker.spawn(
        async move {
            if cancel
                .run_until_cancelled(tokio::time::sleep(START_WAIT))
                .await
                .is_some()
            {
                looped.await;
            }
        }
        .instrument(info_span!("expiry")),
    );
}

/// Queues the purges of the next batch of `tenant`'s sessions with no activity since `cutoff`,
/// once no other run is left: the last batch is done, its partitions rewritten, and no replay is
/// working on a session. A replay paused for low disk doesn't count, since the purges free the
/// space it waits for.
pub(crate) async fn pass(
    stores: &Stores,
    tenant: TenantId,
    cutoff: DateTime<Utc>,
) -> Result<Progress, ExpiryError> {
    let runs = stores
        .postgres
        .read_unfinished_replays()
        .await
        .map_err(ExpiryError::ReadRuns)?;
    if !runs.iter().all(is_paused_for_disk) {
        return Ok(Progress::Behind(BATCH_WAIT));
    }
    let expired = stores
        .clickhouse
        .read_expired_sessions(tenant, cutoff, SESSION_INDEX_VERSION, BATCH_SESSIONS)
        .await
        .map_err(ExpiryError::ReadExpired)?;
    if expired.is_empty() {
        return Ok(Progress::Idle);
    }
    for session in &expired {
        stores
            .postgres
            .start_session_purge(tenant, &session.harness, session.session_id, REQUESTED_BY)
            .await
            .map_err(ExpiryError::StartPurge)?;
    }
    info!(session_count = expired.len(), %cutoff, "expired sessions queued for deletion");
    Ok(Progress::Behind(BATCH_WAIT))
}

/// Whether `run`, unfinished, is a replay paused for low disk, which no session purge ever is.
fn is_paused_for_disk(run: &ReplayRun) -> bool {
    run.stall
        .as_ref()
        .is_some_and(|stall| stall.kind == ReplayStallKind::LowDisk)
}

/// An expiry pass failed, at the step the variant names; the next pass tries again.
#[derive(Debug, Error)]
pub(crate) enum ExpiryError {
    /// Reading the unfinished runs failed.
    #[error("cannot read the unfinished replays")]
    ReadRuns(#[source] PostgresError),
    /// Reading the expired sessions failed.
    #[error("cannot read the expired sessions")]
    ReadExpired(#[source] ClickHouseError),
    /// Queueing a session's purge failed; the batch's earlier ones stay queued.
    #[error("cannot queue an expired session's purge")]
    StartPurge(#[source] PostgresError),
}
