//! The list of deleted sessions as the server follows it: a pass stores no row of a session on
//! it, and whatever the stores hold of one again, as after a restore, is purged again.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use scry_pipeline::{DeletedSession, DeletedSessions, DeletedSessionsError, DeletionCause};
use scry_schema::{HarnessKind, SessionBlockRow, SessionId, TenantId};
use scry_store::server::deleted::{EndedPurge, REQUESTED_BY as RETURNED};
use scry_store::server::expiry::{ExpiredSession, REQUESTED_BY as EXPIRY};
use scry_store::server::purge::{PurgeReach, StoredUsage};
use scry_store::{ClickHouseError, PostgresError};
use thiserror::Error;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{Instrument as _, info, info_span, warn};

use crate::expiry::{self, BATCH_SESSIONS, ExpiryError};
use crate::failures::LoopKey;
use crate::link;
use crate::repeat::{IdleWait, Progress, repeat};
use crate::session_index::SESSION_INDEX_VERSION;
use crate::{App, Stores};

/// How long the sweep waits between looks that no pass asked for, and after one that failed.
const POLL: Duration = Duration::from_mins(10);

/// How long the sweep waits after a batch that left sessions for the next one.
const BATCH_WAIT: Duration = Duration::from_mins(1);

/// How long a start waits for the next of the sessions a restored backup brought back to go: a
/// backup of an older release first has its session index rebuilt from every raw record.
const NEXT_GONE_WITHIN: Duration = Duration::from_mins(10);

/// The list, with the sign a pass gives the sweep when records of a session on it arrive.
// The list names no tenant: an install has one, and a session's id is a hash of its harness's own.
#[derive(Debug, Default)]
pub(crate) struct Deletions {
    list: Arc<DeletedSessions>,
    returned: watch::Sender<()>,
    #[cfg(test)]
    pub(crate) waiting_for_purge: tokio::sync::Notify,
}

impl Deletions {
    pub(crate) fn new(list: Arc<DeletedSessions>) -> Self {
        Self {
            list,
            returned: watch::Sender::default(),
            #[cfg(test)]
            waiting_for_purge: tokio::sync::Notify::new(),
        }
    }

    /// The deletion of `session`; `None` when it isn't deleted.
    pub(crate) fn get(&self, session: SessionId) -> Option<DeletedSession> {
        self.list.listed().get(session).cloned()
    }

    pub(crate) fn listed(&self) -> watch::Ref<'_, scry_pipeline::Listed> {
        self.list.listed()
    }

    /// Has `reach` leave out every row of a deleted session of `tenants`.
    pub(crate) fn withhold(
        &self,
        reach: &mut PurgeReach,
        tenants: impl IntoIterator<Item = TenantId>,
    ) {
        let listed = self.list.listed();
        if listed.is_empty() {
            return;
        }
        for tenant in tenants {
            reach.withhold(tenant, listed.clone());
        }
    }

    /// Wakes the sweep when `blocks`, which a pass just stored, hold a deleted session's records.
    pub(crate) fn note_returned(&self, blocks: &[SessionBlockRow]) {
        let listed = self.list.listed();
        let has_returned = blocks
            .iter()
            .filter_map(|block| block.session_id)
            .any(|session| listed.get(session).is_some());
        drop(listed);
        if has_returned {
            self.returned.send_replace(());
        }
    }

    /// Puts `harness`'s `session` on the list, on disk before this returns. One already there keeps
    /// its entry, unless `usage` drops what that one kept.
    pub(crate) async fn add(
        &self,
        session: SessionId,
        harness: HarnessKind,
        cause: DeletionCause,
        usage: StoredUsage,
    ) -> Result<(), DeletedSessionsError> {
        let deleted = DeletedSession {
            session_id: session,
            harness,
            deleted_at: link::now(),
            cause,
            keeps_usage: usage == StoredUsage::Kept,
        };
        let list = Arc::clone(&self.list);
        tokio::task::spawn_blocking(move || list.add(deleted))
            .await
            .unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()))
    }

    /// What the purge of `harness`'s `session` that `requested_by` asked for does with its usage:
    /// what the list says, or, for one not on it yet, which is listed first, expiry keeps the
    /// usage and any other purge deletes it.
    pub(crate) async fn list_purged(
        &self,
        session: SessionId,
        harness: &HarnessKind,
        requested_by: &str,
    ) -> Result<StoredUsage, DeletedSessionsError> {
        if let Some(deleted) = self.get(session) {
            return Ok(if deleted.keeps_usage {
                StoredUsage::Kept
            } else {
                StoredUsage::Deleted
            });
        }
        let cause = cause_of(requested_by);
        let usage = match cause {
            DeletionCause::Asked => StoredUsage::Deleted,
            DeletionCause::Expired => StoredUsage::Kept,
        };
        self.add(session, harness.clone(), cause, usage).await?;
        Ok(usage)
    }

    /// Imports the previous purges together before serving requests.
    async fn import(&self, deleted: Vec<DeletedSession>) -> Result<(), DeletedSessionsError> {
        let list = Arc::clone(&self.list);
        tokio::task::spawn_blocking(move || list.import(deleted))
            .await
            .unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()))
    }

    /// Takes `session`, an expired one in use again, off the list.
    pub(crate) async fn take_back(&self, session: SessionId) -> Result<(), DeletedSessionsError> {
        let list = Arc::clone(&self.list);
        tokio::task::spawn_blocking(move || list.resume_expired(session, link::now()).map(drop))
            .await
            .unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()))
    }

    /// Fills a list that was never written, as on the first start of a release that keeps one or
    /// after the file was lost, with the deletions [`find_unlisted`] finds.
    pub(crate) async fn seed(
        &self,
        stores: &Stores,
        tenant: TenantId,
    ) -> Result<(), FollowDeletionsError> {
        if self.list.listed().last_number() > 0 {
            return Ok(());
        }
        let deleted = find_unlisted(stores, tenant, &self.list).await?;
        if deleted.is_empty() {
            return Ok(());
        }
        let session_count = deleted.len();
        self.import(deleted)
            .await
            .map_err(FollowDeletionsError::WriteList)?;
        info!(
            session_count,
            "listed the sessions deleted before this list was kept"
        );
        Ok(())
    }

    /// Queues the purges of the next batch of `tenant`'s deleted sessions that came back, and says
    /// whether it left any for another.
    pub(crate) async fn sweep(
        &self,
        stores: &Stores,
        tenant: TenantId,
    ) -> Result<Progress, FollowDeletionsError> {
        let (returned, _) = self.find_returned(stores, tenant).await?;
        let queued_count = queue_batch(stores, tenant, &returned).await?;
        Ok(if queued_count < returned.len() {
            Progress::Behind(BATCH_WAIT)
        } else {
            Progress::Idle
        })
    }

    /// Deletes again every session of `tenant` a restored backup brought back, a batch at a time,
    /// while the replay runner runs. A failed purge or no progress for [`NEXT_GONE_WITHIN`]
    /// ends the wait. The server then checks what remains before opening its listeners.
    pub(crate) async fn clear_returned(
        &self,
        stores: &Stores,
        tenant: TenantId,
    ) -> Result<(), FollowDeletionsError> {
        // Read once, so a session that its harness brings back meanwhile can't hold up the start.
        let (mut returned, _) = self.find_returned(stores, tenant).await?;
        if !returned.is_empty() {
            info!(
                session_count = returned.len(),
                "the stores hold deleted sessions, waiting for their purges before startup"
            );
        }
        loop {
            let queued_count = queue_batch(stores, tenant, &returned).await?;
            returned.drain(..queued_count);
            let is_gone = wait_until_gone(
                stores,
                tenant,
                #[cfg(test)]
                &self.waiting_for_purge,
            )
            .await?;
            if !is_gone || returned.is_empty() {
                return Ok(());
            }
        }
    }

    /// Answering on a restored backup would show what was deleted since, and allows cleanup to
    /// discard the copies needed for undo.
    /// On any other start, keep the purge API available even if a purge keeps failing.
    pub(crate) async fn check_remaining(
        &self,
        stores: &Stores,
        tenant: TenantId,
        restore_pending: bool,
    ) -> Result<(), FollowDeletionsError> {
        let (returned, pending) = self.find_returned(stores, tenant).await?;
        let remaining = returned.len() + pending;
        if remaining > 0 {
            if restore_pending {
                return Err(FollowDeletionsError::StillPresent);
            }
            warn!(
                "scry will continue deleting sessions in the background ({remaining} remaining). \
                 Check their purges at GET /api/v0/purges"
            );
        }
        Ok(())
    }

    /// The listed sessions to queue for deletion, and how many already have a purge pending.
    async fn find_returned(
        &self,
        stores: &Stores,
        tenant: TenantId,
    ) -> Result<(Vec<DeletedSession>, usize), FollowDeletionsError> {
        let mut deleted: Vec<DeletedSession> = self.list.listed().sessions().cloned().collect();
        if deleted.is_empty() {
            return Ok((deleted, 0));
        }
        let ids: Vec<SessionId> = deleted.iter().map(|deleted| deleted.session_id).collect();
        let stored = read_stored(stores, tenant, &ids).await?;
        let dropped: Vec<SessionId> = deleted
            .iter()
            .filter(|deleted| !deleted.keeps_usage)
            .map(|deleted| deleted.session_id)
            .collect();
        let counted = read_counted(stores, tenant, &dropped).await?;
        // Read after the stores, so a purge that ended meanwhile left nothing to find.
        let pending: BTreeSet<SessionId> = stores
            .postgres
            .read_pending_session_purges(tenant)
            .await
            .map_err(FollowDeletionsError::ReadPurges)?
            .into_iter()
            .map(|purge| purge.session_id)
            .collect();
        let queued = deleted
            .iter()
            .filter(|d| pending.contains(&d.session_id))
            .count();
        deleted.retain(|deleted| {
            let session = deleted.session_id;
            (stored.contains(&session) || counted.contains(&session)) && !pending.contains(&session)
        });
        Ok((deleted, queued))
    }
}

/// The deletions that `tenant`'s ended purges name and `list` lacks, leaving out a session that went
/// on since its purge and was stored again. One whose usage its purge kept still has it.
pub async fn find_unlisted(
    stores: &Stores,
    tenant: TenantId,
    list: &DeletedSessions,
) -> Result<Vec<DeletedSession>, FollowDeletionsError> {
    let mut purges = stores
        .postgres
        .read_ended_session_purges(tenant)
        .await
        .map_err(FollowDeletionsError::ReadPurges)?;
    purges.retain(|purge| list.listed().get(purge.session_id).is_none());
    let ids: Vec<SessionId> = purges.iter().map(|purge| purge.session_id).collect();
    let stored = read_stored(stores, tenant, &ids).await?;
    let counted = read_counted(stores, tenant, &ids).await?;
    Ok(purges
        .into_iter()
        .filter(|purge| !stored.contains(&purge.session_id))
        .map(|purge| {
            let keeps_usage = counted.contains(&purge.session_id);
            deleted_by(purge, keeps_usage)
        })
        .collect())
}

/// Queues a purge of each of the first of `tenant`'s `returned` sessions, at most
/// [`BATCH_SESSIONS`] and no more than the disk has the space to rewrite, and returns how many. One
/// goes whatever the disk, as a purge a person asks for does.
async fn queue_batch(
    stores: &Stores,
    tenant: TenantId,
    returned: &[DeletedSession],
) -> Result<usize, FollowDeletionsError> {
    let Stores {
        clickhouse,
        postgres,
    } = stores;
    let sessions: Vec<ExpiredSession> = returned
        .iter()
        .take(BATCH_SESSIONS)
        .map(|deleted| ExpiredSession {
            session_id: deleted.session_id,
            root_session_id: deleted.session_id,
            harness: deleted.harness.clone(),
        })
        .collect();
    if sessions.is_empty() {
        return Ok(0);
    }
    let free_bytes = clickhouse
        .read_disk()
        .await
        .map_err(FollowDeletionsError::ReadStored)?
        .unreserved_bytes;
    let mut batch: Vec<&ExpiredSession> = sessions.iter().collect();
    match expiry::fit_on_disk(clickhouse, tenant, &mut batch, free_bytes).await {
        Ok(()) | Err(ExpiryError::LowDisk { .. }) => {}
        Err(error) => return Err(FollowDeletionsError::FitOnDisk(error)),
    }
    let session_count = batch.len();
    for deleted in returned.iter().take(session_count) {
        let requested_by = match deleted.cause {
            DeletionCause::Asked => RETURNED,
            DeletionCause::Expired => EXPIRY,
        };
        postgres
            .start_session_purge(tenant, &deleted.harness, deleted.session_id, requested_by)
            .await
            .map_err(FollowDeletionsError::StartPurge)?;
    }
    info!(
        session_count,
        "deleted sessions came back and are deleted again"
    );
    Ok(session_count)
}

/// Waits until the purges of `tenant`'s sessions that came back have deleted them, those an earlier
/// start queued included, but not those that fail. Says whether they did: not when none went for
/// [`NEXT_GONE_WITHIN`].
async fn wait_until_gone(
    stores: &Stores,
    tenant: TenantId,
    #[cfg(test)] waiting: &tokio::sync::Notify,
) -> Result<bool, FollowDeletionsError> {
    let read_left = async || {
        let pending = stores
            .postgres
            .read_pending_session_purges(tenant)
            .await
            .map_err(FollowDeletionsError::ReadPurges)?;
        // A backup can include the original request, before its first try.
        let left = pending.into_iter().filter(|purge| !purge.is_failing);
        Ok::<BTreeSet<SessionId>, FollowDeletionsError>(
            left.map(|purge| purge.session_id).collect(),
        )
    };
    let mut left = read_left().await?;
    while !left.is_empty() {
        let next_gone = async {
            #[cfg(test)]
            waiting.notify_one();
            loop {
                tokio::time::sleep(Duration::from_millis(200)).await;
                let now = read_left().await?;
                if now != left {
                    return Ok::<_, FollowDeletionsError>(now);
                }
            }
        };
        let Ok(now) = tokio::time::timeout(NEXT_GONE_WITHIN, next_gone).await else {
            return Ok(false);
        };
        left = now?;
    }
    Ok(true)
}

/// The list's entry of a session `purge` deleted, whose usage the totals still hold when
/// `keeps_usage`.
fn deleted_by(purge: EndedPurge, keeps_usage: bool) -> DeletedSession {
    let EndedPurge {
        session_id,
        harness,
        requested_by,
        ended_at,
    } = purge;
    DeletedSession {
        session_id,
        harness,
        deleted_at: ended_at,
        cause: cause_of(&requested_by),
        keeps_usage,
    }
}

/// Why a purge that `requested_by` asked for deletes its session.
fn cause_of(requested_by: &str) -> DeletionCause {
    if requested_by == EXPIRY {
        DeletionCause::Expired
    } else {
        DeletionCause::Asked
    }
}

/// Sessions with a raw record or a core row beyond any kept usage.
async fn read_stored(
    stores: &Stores,
    tenant: TenantId,
    sessions: &[SessionId],
) -> Result<BTreeSet<SessionId>, FollowDeletionsError> {
    let clickhouse = &stores.clickhouse;
    let mut stored = clickhouse
        .read_indexed_sessions(tenant, sessions, SESSION_INDEX_VERSION)
        .await
        .map_err(FollowDeletionsError::ReadStored)?;
    stored.extend(
        clickhouse
            .read_sessions_with_rows(tenant, sessions)
            .await
            .map_err(FollowDeletionsError::ReadStored)?,
    );
    Ok(stored)
}

/// Those of `tenant`'s `sessions` whose usage the totals hold.
async fn read_counted(
    stores: &Stores,
    tenant: TenantId,
    sessions: &[SessionId],
) -> Result<BTreeSet<SessionId>, FollowDeletionsError> {
    stores
        .clickhouse
        .read_sessions_with_usage(tenant, sessions)
        .await
        .map_err(FollowDeletionsError::ReadStored)
}

/// Starts the sweep of `tenant` on `tracker`, which looks each time a pass stored records
/// of a deleted session, and every [`POLL`], until `cancel`.
pub(crate) fn spawn(
    app: &Arc<App>,
    tenant: TenantId,
    tracker: &TaskTracker,
    cancel: &CancellationToken,
) {
    let (stores, failures) = (Arc::clone(&app.stores), Arc::clone(&app.failures));
    let deletions = Arc::clone(&app.deletions);
    let returned = IdleWait::OnChange(deletions.returned.subscribe());
    tracker.spawn(
        repeat(
            cancel.clone(),
            POLL,
            returned,
            move || {
                let (stores, deletions) = (Arc::clone(&stores), Arc::clone(&deletions));
                async move { deletions.sweep(&stores, tenant).await }
            },
            move |ended| failures.record_now(&LoopKey::Deletions, ended),
        )
        .instrument(info_span!("deletions")),
    );
}

/// Starts keeping what the list holds in Postgres too, after each change, until `cancel`. A write
/// that fails leaves an older receipt, which the list still grew out of; the next change or start
/// writes again.
pub(crate) fn spawn_receipts(app: &Arc<App>, tracker: &TaskTracker, cancel: &CancellationToken) {
    let (stores, list) = (Arc::clone(&app.stores), Arc::clone(&app.deletions.list));
    let mut changes = list.subscribe();
    tracker.spawn(cancel.clone().run_until_cancelled_owned(async move {
        loop {
            if let Err(error) = stores.postgres.store_list_receipt(&list.receipt()).await {
                warn!(
                    error = &error as &dyn std::error::Error,
                    "cannot note in Postgres what the list of deleted sessions holds"
                );
            }
            if changes.changed().await.is_err() {
                return;
            }
        }
    }));
}

/// Following the list of deleted sessions failed, at the step the variant names; the next look
/// tries again.
#[derive(Debug, Error)]
pub enum FollowDeletionsError {
    /// At least one purge failed or made no progress.
    #[error(
        "scry could not finish deleting sessions from the restored backup, so it stays closed. Fix \
         the cause and start scry again. If the restore replaced stores, `scry down`, then \
         `scry restore --undo` puts them back"
    )]
    StillPresent,
    /// Reading what the stores hold of the deleted sessions failed.
    #[error("cannot read what is stored of the deleted sessions")]
    ReadStored(#[source] ClickHouseError),
    /// Reading the purges failed.
    #[error("cannot read the session purges")]
    ReadPurges(#[source] PostgresError),
    /// Reading the space the deletion takes failed.
    #[error("cannot read the space deleting the sessions again takes")]
    FitOnDisk(#[source] ExpiryError),
    /// Queueing a deleted session's purge failed; the earlier ones stay queued.
    #[error("cannot queue a deleted session's purge")]
    StartPurge(#[source] PostgresError),
    /// Writing the list failed.
    #[error("cannot write the sessions deleted before")]
    WriteList(#[source] DeletedSessionsError),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_failed_first_import_never_leaves_a_partial_list_on_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("deleted-sessions.jsonl");
        let list = Deletions::new(Arc::new(DeletedSessions::load(path.clone()).unwrap()));
        std::fs::create_dir(path.with_extension("sha256.new")).unwrap();
        let deleted = [1, 2].map(|id| DeletedSession {
            session_id: SessionId::from_bytes([id; 16]),
            harness: HarnessKind::Codex,
            deleted_at: chrono::DateTime::UNIX_EPOCH,
            cause: DeletionCause::Asked,
            keeps_usage: true,
        });
        assert!(list.import(deleted.to_vec()).await.is_err());
        let read = DeletedSessions::load(path).unwrap();
        assert_ne!(read.listed().last_number(), 1);
    }
}
