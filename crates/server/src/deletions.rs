//! The list of deleted sessions as the server follows it: a pass stores no row of a session on
//! it, and whatever the stores hold of one again, as after a restore, is purged again.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use scry_pipeline::{DeletedSession, DeletedSessions, DeletedSessionsError, DeletionCause};
use scry_schema::{HarnessKind, SessionBlockRow, SessionId, TenantId};
use scry_store::server::deleted::EndedPurge;
use scry_store::server::expiry::REQUESTED_BY as EXPIRY;
use scry_store::server::purge::{PurgeReach, StoredUsage};
use scry_store::{ClickHouseError, PostgresError};
use thiserror::Error;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{Instrument as _, info, info_span};

use crate::failures::LoopKey;
use crate::link;
use crate::repeat::{IdleWait, Progress, repeat};
use crate::session_index::SESSION_INDEX_VERSION;
use crate::{App, Stores};

/// How long the sweep waits between looks that no pass asked for, and after one that failed.
const POLL: Duration = Duration::from_mins(10);

/// How long a start waits for the sessions a restored backup brought back to go.
const GONE_WITHIN: Duration = Duration::from_secs(30);

/// Who a purge says asked for it when the sweep queues it for a session a person deleted.
const DELETED_BEFORE: &str = "local";

/// The list, with the sign a pass gives the sweep when records of a session on it arrive.
// The list names no tenant: an install has one, and a session's id is a hash of its harness's own.
#[derive(Debug, Default)]
pub(crate) struct Deletions {
    list: Arc<DeletedSessions>,
    returned: watch::Sender<()>,
}

impl Deletions {
    pub(crate) fn new(list: Arc<DeletedSessions>) -> Self {
        Self {
            list,
            returned: watch::Sender::default(),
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
        tokio::task::spawn_blocking(move || list.seed(deleted))
            .await
            .unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()))
    }

    /// Readies the list for a start: [`Self::seed`], then [`Self::sweep`], whose count it returns.
    pub(crate) async fn start(
        &self,
        stores: &Stores,
        tenant: TenantId,
    ) -> Result<usize, FollowDeletionsError> {
        self.seed(stores, tenant).await?;
        self.sweep(stores, tenant).await
    }

    /// Fills a list that was never written, as on the first start of a release that keeps one or
    /// after the file was lost, from `tenant`'s ended purges, leaving out a session that went on
    /// since its purge and was stored again.
    pub(crate) async fn seed(
        &self,
        stores: &Stores,
        tenant: TenantId,
    ) -> Result<(), FollowDeletionsError> {
        if self.list.listed().last_number() > 0 {
            return Ok(());
        }
        let purges = stores
            .postgres
            .read_ended_session_purges(tenant)
            .await
            .map_err(FollowDeletionsError::ReadPurges)?;
        let ids: Vec<SessionId> = purges.iter().map(|purge| purge.session_id).collect();
        let stored = read_stored(stores, tenant, &ids).await?;
        let deleted: Vec<DeletedSession> = purges
            .into_iter()
            .filter(|purge| !stored.contains(&purge.session_id))
            .map(deleted_by)
            .collect();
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

    /// Queues a purge of each of `tenant`'s deleted sessions the stores hold anything of, but one
    /// whose purge is still to end, and returns how many it queued.
    pub(crate) async fn sweep(
        &self,
        stores: &Stores,
        tenant: TenantId,
    ) -> Result<usize, FollowDeletionsError> {
        let deleted: Vec<DeletedSession> = self.list.listed().sessions().cloned().collect();
        if deleted.is_empty() {
            return Ok(0);
        }
        let ids: Vec<SessionId> = deleted.iter().map(|deleted| deleted.session_id).collect();
        let stored = read_stored(stores, tenant, &ids).await?;
        // Read after the stores, so a purge that ended meanwhile left nothing to find.
        let purging = stores
            .postgres
            .read_sessions_being_purged(tenant)
            .await
            .map_err(FollowDeletionsError::ReadPurges)?;
        let back = deleted.iter().filter(|deleted| {
            stored.contains(&deleted.session_id) && !purging.contains(&deleted.session_id)
        });
        let mut session_count = 0_usize;
        for deleted in back {
            let requested_by = match deleted.cause {
                DeletionCause::Asked => DELETED_BEFORE,
                DeletionCause::Expired => EXPIRY,
            };
            stores
                .postgres
                .start_session_purge(tenant, &deleted.harness, deleted.session_id, requested_by)
                .await
                .map_err(FollowDeletionsError::StartPurge)?;
            session_count += 1;
        }
        if session_count > 0 {
            info!(
                session_count,
                "deleted sessions came back and are deleted again"
            );
        }
        Ok(session_count)
    }
}

/// Waits until the `returned_count` purges [`Deletions::start`] queued for `tenant` have ended, at
/// most [`GONE_WITHIN`] and not past `cancel`, so a start on a restored backup answers no one while
/// the sessions deleted since still show.
pub(crate) async fn wait_until_gone(
    stores: &Stores,
    tenant: TenantId,
    returned_count: usize,
    cancel: &CancellationToken,
) -> Result<(), FollowDeletionsError> {
    if returned_count == 0 {
        return Ok(());
    }
    let gone = async {
        while !stores
            .postgres
            .read_sessions_being_purged(tenant)
            .await
            .map_err(FollowDeletionsError::ReadPurges)?
            .is_empty()
        {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Ok(())
    };
    // Past the limit they go on in the background, as any purge does.
    match cancel
        .run_until_cancelled(tokio::time::timeout(GONE_WITHIN, gone))
        .await
    {
        Some(Ok(ended)) => ended,
        Some(Err(_)) | None => Ok(()),
    }
}

/// The list's entry of a session `purge` deleted, which kept no usage before the list existed.
fn deleted_by(purge: EndedPurge) -> DeletedSession {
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
        keeps_usage: false,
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

/// Those of `tenant`'s `sessions` with a raw record or a core row.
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
                async move {
                    deletions.sweep(&stores, tenant).await?;
                    Ok::<_, FollowDeletionsError>(Progress::Idle)
                }
            },
            move |ended| failures.record_now(&LoopKey::Deletions, ended),
        )
        .instrument(info_span!("deletions")),
    );
}

/// Following the list of deleted sessions failed, at the step the variant names; the next look
/// tries again.
#[derive(Debug, Error)]
pub enum FollowDeletionsError {
    /// Reading what the stores hold of the deleted sessions failed.
    #[error("cannot read what is stored of the deleted sessions")]
    ReadStored(#[source] ClickHouseError),
    /// Reading the purges failed.
    #[error("cannot read the session purges")]
    ReadPurges(#[source] PostgresError),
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
