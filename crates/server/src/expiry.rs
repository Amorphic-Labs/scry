//! Session expiry: with `delete_sessions_after_days` set, a loop queues the purge of each session
//! idle for longer, which the replay runner carries out as it does one a person asked for.

use std::collections::BTreeSet;
use std::io::{self, ErrorKind};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use scry_schema::{SessionId, TenantId};
use scry_store::server::expiry::{ExpiredSession, REQUESTED_BY, SessionFile};
use scry_store::server::purge::PurgeTarget;
use scry_store::server::replay::QueuedStep;
use scry_store::{ClickHouse, ClickHouseError, PostgresError};
use thiserror::Error;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{Instrument as _, info, info_span};

use crate::failures::LoopKey;
use crate::link;
use crate::repeat::{IdleWait, Progress, repeat};
use crate::session_index::SESSION_INDEX_VERSION;
use crate::{App, ServerConfig, ServerError, Stores};

/// How long the loop waits after a start, so what a harness wrote to a database while scry was down
/// is in before it looks for idle sessions. A session read from files needs no wait: the files tell
/// ([`written_since`]).
const START_WAIT: Duration = Duration::from_mins(5);

/// How long the loop waits after a pass that found no expired session.
const POLL: Duration = Duration::from_hours(1);

/// How long the loop waits before it looks again whether the last batch is done.
const BATCH_WAIT: Duration = Duration::from_mins(1);

/// How long after one batch ends the next may start: longer than ClickHouse keeps the parts a
/// rewrite replaced (`old_parts_lifetime`, 8 minutes), so a backlog never has two batches' copies on
/// the disk at once, and live work and a replay get the time between.
const BATCH_REST: Duration = Duration::from_mins(10);

/// The most sessions one batch deletes. A batch rewrites each partition its sessions sit in once,
/// so a larger one costs a backlog fewer rewrites, and a smaller one holds up a purge a person asks
/// for meanwhile for less time.
pub(crate) const BATCH_SESSIONS: usize = 50;

/// The copies a purge writes of each part holding a row it deletes: one as it applies the patches,
/// one as it drops the deleted rows.
const COPIES_PER_REWRITE: u64 = 2;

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

/// Queues the purges of the next batch of `tenant`'s sessions whose tree had no activity since
/// `cutoff`, a tree at a time, once the last batch has ended and rested. It leaves out each tree a
/// replay, another purge or a settle pass is working on a session of, or with a file written since:
/// what the file says hasn't reached ClickHouse yet. A purge that stopped advancing holds back
/// nothing but its place in a batch.
pub(crate) async fn pass(
    stores: &Stores,
    tenant: TenantId,
    cutoff: DateTime<Utc>,
) -> Result<Progress, ExpiryError> {
    let Stores {
        clickhouse,
        postgres,
    } = stores;
    let Some(stalled) = postgres
        .read_stalled_expiry_purges(BATCH_REST)
        .await
        .map_err(ExpiryError::ReadRuns)?
    else {
        return Ok(Progress::Behind(BATCH_WAIT));
    };
    let expired = clickhouse
        .read_expired_sessions(tenant, cutoff, SESSION_INDEX_VERSION)
        .await
        .map_err(ExpiryError::ReadExpired)?;
    let mut kept = postgres
        .read_busy_sessions(tenant)
        .await
        .map_err(ExpiryError::ReadRuns)?;
    let ids: Vec<SessionId> = expired.iter().map(|session| session.session_id).collect();
    let files = clickhouse
        .read_session_files(tenant, &ids)
        .await
        .map_err(ExpiryError::ReadFiles)?;
    kept.extend(written_since(&files, cutoff).await?);
    let mut batch: Vec<&ExpiredSession> = expired
        .chunk_by(|a, b| a.root_session_id == b.root_session_id)
        .filter(|tree| {
            !tree
                .iter()
                .any(|session| kept.contains(&session.session_id))
        })
        .flatten()
        .take(BATCH_SESSIONS.saturating_sub(usize::try_from(stalled).unwrap_or(usize::MAX)))
        .collect();
    let disk = clickhouse
        .read_disk()
        .await
        .map_err(ExpiryError::ReadDisk)?;
    fit_on_disk(clickhouse, tenant, &mut batch, disk.unreserved_bytes).await?;
    if batch.is_empty() {
        return Ok(Progress::Idle);
    }
    for session in &batch {
        postgres
            .start_session_purge(tenant, &session.harness, session.session_id, REQUESTED_BY)
            .await
            .map_err(ExpiryError::StartPurge)?;
    }
    info!(session_count = batch.len(), %cutoff, "expired sessions queued for deletion");
    Ok(Progress::Behind(BATCH_WAIT))
}

/// Cuts `batch` to sessions whose partitions `free_bytes` have the space to rewrite; an error when
/// they lack it for even the first one's.
pub(crate) async fn fit_on_disk(
    clickhouse: &ClickHouse,
    tenant: TenantId,
    batch: &mut Vec<&ExpiredSession>,
    free_bytes: u64,
) -> Result<(), ExpiryError> {
    while !batch.is_empty() {
        let sessions: Vec<SessionId> = batch.iter().map(|session| session.session_id).collect();
        let needed_bytes = COPIES_PER_REWRITE
            * clickhouse
                .read_purged_bytes(tenant, &sessions, SESSION_INDEX_VERSION)
                .await
                .map_err(ExpiryError::ReadDisk)?;
        if needed_bytes <= free_bytes {
            break;
        }
        if batch.len() == 1 {
            return Err(ExpiryError::LowDisk {
                needed_mib: needed_bytes >> 20,
                free_mib: free_bytes >> 20,
            });
        }
        batch.truncate(batch.len() / 2);
    }
    Ok(())
}

/// Makes `step`, the purge of `tenant`'s `session` whose newest record came at `newest`, a replay
/// when expiry queued it and the session has gone on since: that record came later, or a file of
/// the session's tree was written later. Says whether it did. A purge that an earlier try began to
/// delete for goes on.
pub(crate) async fn keep_resumed(
    stores: &Stores,
    step: &QueuedStep,
    tenant: TenantId,
    session: SessionId,
    newest: Option<DateTime<Utc>>,
) -> Result<bool, ExpiryError> {
    let Stores {
        clickhouse,
        postgres,
    } = stores;
    let purge = postgres
        .read_purge(tenant, step.key)
        .await
        .map_err(ExpiryError::ReadRuns)?;
    let Some(purge) = purge.filter(|purge| {
        purge.requested_by == REQUESTED_BY
            && matches!(&purge.target, PurgeTarget::Session { deleted, .. } if deleted.is_empty())
    }) else {
        return Ok(false);
    };
    if newest.is_none_or(|newest| newest <= purge.requested_at) {
        let tree = clickhouse
            .read_turn_sessions(tenant, session)
            .await
            .map_err(ExpiryError::ReadFiles)?;
        let files = clickhouse
            .read_session_files(tenant, &tree)
            .await
            .map_err(ExpiryError::ReadFiles)?;
        if written_since(&files, purge.requested_at).await?.is_empty() {
            return Ok(false);
        }
    }
    postgres
        .replay_instead_of_purge(step)
        .await
        .map_err(ExpiryError::KeepSession)?;
    Ok(true)
}

/// The sessions with one of `files` written since `since`. A file of another machine, or one its
/// harness deleted, can't be found or read here and says nothing.
async fn written_since(
    files: &[SessionFile],
    since: DateTime<Utc>,
) -> Result<BTreeSet<SessionId>, ExpiryError> {
    let since = SystemTime::from(since);
    let mut sessions = BTreeSet::new();
    for SessionFile { session_id, path } in files {
        // Codex compresses a file it leaves alone, and writes it plain again once it resumes it.
        let plain = path.strip_suffix(".zst").unwrap_or(path);
        for path in [plain, &format!("{plain}.zst")] {
            match tokio::fs::metadata(path).await.and_then(|m| m.modified()) {
                Ok(modified) if modified >= since => {
                    sessions.insert(*session_id);
                }
                Ok(_) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::NotFound
                            | ErrorKind::NotADirectory
                            | ErrorKind::PermissionDenied
                    ) => {}
                Err(e) => return Err(ExpiryError::StatFile(e)),
            }
        }
    }
    Ok(sessions)
}

/// An expiry pass, or the check of a purge it queued, failed, at the step the variant names; the
/// next one tries again.
#[derive(Debug, Error)]
pub enum ExpiryError {
    /// Reading the runs at work, or a purge, failed.
    #[error("cannot read the unfinished replays and purges")]
    ReadRuns(#[source] PostgresError),
    /// Reading the expired sessions failed.
    #[error("cannot read the expired sessions")]
    ReadExpired(#[source] ClickHouseError),
    /// Reading which files the sessions were read from failed.
    #[error("cannot read which files the expired sessions came from")]
    ReadFiles(#[source] ClickHouseError),
    /// Reading when a session's file was last written failed.
    #[error("cannot read when an expired session's file was last written")]
    StatFile(#[source] io::Error),
    /// Reading ClickHouse's free disk, or the size of what the batch rewrites, failed.
    #[error("cannot read the space the expired sessions' deletion takes")]
    ReadDisk(#[source] ClickHouseError),
    /// The disk lacks the space to rewrite the partitions of the longest idle session.
    #[error(
        "deleting the oldest expired session takes {needed_mib} MiB of free disk for a while, and \
         ClickHouse has {free_mib} MiB: free some space"
    )]
    LowDisk {
        /// What its deletion takes until ClickHouse drops the parts it replaces.
        needed_mib: u64,
        /// What ClickHouse's disk has free past its reserve.
        free_mib: u64,
    },
    /// Queueing a session's purge failed; the batch's earlier ones stay queued.
    #[error("cannot queue an expired session's purge")]
    StartPurge(#[source] PostgresError),
    /// Making the purge of a session that has gone on a replay failed.
    #[error("cannot keep the expired session that has gone on")]
    KeepSession(#[source] PostgresError),
}
