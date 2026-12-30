//! Session expiry against the dev stores: which sessions a pass queues for deletion, and what
//! holds a pass back.

use scry_store::server::purge::PurgeTarget;
use scry_store::server::replay::{BatchScope, QueuedBatch};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use super::*;
use crate::expiry::{pass, spawn, withdraw_queued};

/// When [`Replaying::insert`] says each record came.
fn arrival() -> DateTime<Utc> {
    at(5)
}

impl Replaying {
    /// Stores the facts of `session`, in the tree of `root`: last active at `active`, and stored
    /// at `settled`.
    async fn write_activity(
        &self,
        session: &str,
        root: &str,
        active: DateTime<Utc>,
        settled: DateTime<Utc>,
    ) {
        client_on(&self.database)
            .query(
                "INSERT INTO core_session_fact (tenant_id, session_id, root_session_id, \
                    generation, start, last_activity_at, settled_at) \
                 SELECT {tenant:UUID}, toFixedString(unhex({session:String}), 16), \
                    toFixedString(unhex({root:String}), 16), 1, toDateTime64('2026-01-01', 9), \
                    fromUnixTimestamp64Second({active:Int64}, 'UTC'), \
                    fromUnixTimestamp64Second({settled:Int64}, 'UTC')",
            )
            .param("tenant", self.tenant.to_string())
            .param("session", EventsHarness::session(session).to_string())
            .param("root", EventsHarness::session(root).to_string())
            .param("active", active.timestamp())
            .param("settled", settled.timestamp())
            .execute()
            .await
            .expect("writes a session's facts");
    }

    /// Runs an expiry pass at `cutoff`, then lists every session purge there is, oldest first, by
    /// which of `sessions` it deletes.
    async fn expire<'a>(&self, cutoff: DateTime<Utc>, sessions: &[&'a str]) -> Vec<&'a str> {
        let tenant = TenantId::from_uuid(self.tenant);
        pass(&self.stores, tenant, cutoff).await.expect("passes");
        self.purged(sessions).await
    }

    /// The session purges there are, oldest first, by which of `sessions` each deletes.
    async fn purged<'a>(&self, sessions: &[&'a str]) -> Vec<&'a str> {
        let purges = self
            .stores
            .postgres
            .read_purges(TenantId::from_uuid(self.tenant), None, 100)
            .await
            .expect("reads the purges");
        purges
            .iter()
            .rev()
            .map(|purge| {
                assert_eq!(purge.requested_by, "expiry");
                let PurgeTarget::Session { session_id, .. } = &purge.target else {
                    panic!("a session's purge")
                };
                *sessions
                    .iter()
                    .find(|session| EventsHarness::session(session) == *session_id)
                    .expect("one of the test's sessions")
            })
            .collect()
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_tree_goes_once_its_newest_session_is_idle_for_longer_than_the_limit() {
    const SESSIONS: [&str; 6] = ["old", "inside", "parent", "child", "resumed", "bare"];
    let r = Replaying::new("expiry-trees").await;
    let v1: Arc<dyn Harness> = Arc::new(EventsHarness::new(1));
    let bodies = SESSIONS.map(|session| format!("{session}:1:x"));
    r.insert(&bodies.each_ref().map(String::as_str)).await;
    r.normalize(&v1).await;
    let (cutoff, later) = (arrival(), at(50));
    r.write_activity("old", "old", at(4), later).await;
    r.write_activity("inside", "inside", at(6), later).await;
    r.write_activity("parent", "parent", at(0), later).await;
    r.write_activity("child", "parent", at(6), later).await;
    // Its record came after its facts were stored, so they don't count it. "bare" has none.
    r.write_activity("resumed", "resumed", at(0), at(3)).await;

    assert_eq!(r.expire(cutoff, &SESSIONS).await, ["old"]);
    // The next batch waits until this one is done.
    assert_eq!(r.expire(at(59), &SESSIONS).await, ["old"]);

    r.replay(&runner(&v1)).await;
    assert_eq!(r.session_rows("old", &[], true).await, BTreeMap::new());
    for kept in &SESSIONS[1..] {
        assert_eq!(r.titles(kept).await, ["v1:x"], "{kept}");
    }

    // The longest idle first, and a tree's first session after its subagents.
    let queued = r.expire(at(7), &SESSIONS).await;
    let (longest_idle, rest) = queued[1..].split_at(2);
    assert_eq!(
        BTreeSet::from_iter(longest_idle),
        BTreeSet::from([&"resumed", &"bare"])
    );
    let tree: Vec<&str> = rest
        .iter()
        .copied()
        .filter(|session| *session != "inside")
        .collect();
    assert_eq!((rest.len(), tree), (3, vec!["child", "parent"]));
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_batch_shares_its_rewrites_and_a_restart_takes_back_what_no_try_began() {
    const SESSIONS: [&str; 4] = ["a", "b", "c", "d"];
    let r = Replaying::new("expiry-batch").await;
    let v1: Arc<dyn Harness> = Arc::new(EventsHarness::new(1));
    let runner = runner(&v1);
    r.insert(&["a:1:x", "b:1:x", "c:1:x", "d:1:x"]).await;
    r.normalize(&v1).await;
    let queued = r.expire(at(6), &SESSIONS).await;
    assert_eq!(queued.len(), SESSIONS.len());
    let postgres = &r.stores.postgres;
    let unrewritten = async || {
        let purges = postgres.read_unrewritten_purges().await;
        purges.expect("reads the purges").len()
    };

    // The first two are deleted, and wait for the rest of the batch to be rewritten.
    for _ in 0..2 {
        assert_eq!(
            runner.pass(&r.stores).await.expect("deletes"),
            Progress::Advanced
        );
        assert_eq!(unrewritten().await, 0);
    }
    // The third fails its try, and the fourth never begins.
    let third = postgres
        .begin_next_batch(NonZeroU32::MIN, BatchScope::Any)
        .await
        .expect("begins")
        .expect("a step is left");
    assert!(matches!(third, QueuedBatch::SessionPurge(_)));
    postgres
        .fail_steps(third.steps(), "refused")
        .await
        .expect("fails the step");
    withdraw_queued(&r.stores).await.expect("takes back");
    assert_eq!(r.purged(&SESSIONS).await, queued[..3]);
    assert_eq!(unrewritten().await, 2);

    r.replay(&runner).await;
    for deleted in &queued[..3] {
        assert_eq!(r.session_rows(deleted, &[], true).await, BTreeMap::new());
    }
    assert_eq!(r.titles(queued[3]).await, ["v1:x"]);
    assert_eq!(postgres.read_unfinished_replays().await.expect("reads"), []);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn expiry_waits_for_a_replay_unless_the_replay_waits_for_disk() {
    let r = Replaying::new("expiry-replay").await;
    let v1: Arc<dyn Harness> = Arc::new(EventsHarness::new(1));
    r.insert(&["a:1:x", "b:1:x"]).await;
    r.normalize(&v1).await;
    r.start_session(&v1, "a").await;
    assert_eq!(r.expire(at(6), &["a", "b"]).await, [] as [&str; 0]);

    let paused = r
        .stores
        .postgres
        .record_low_disk_stalls("the disk is full")
        .await;
    assert_eq!(paused.expect("pauses the replay").len(), 1);
    assert_eq!(r.expire(at(6), &["a", "b"]).await.len(), 2);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn nothing_expires_without_the_setting() {
    let r = Replaying::new("expiry-off").await;
    let tenant = TenantId::from_uuid(r.tenant);
    let app = app_on(Arc::clone(&r.stores), tenant);
    let (tracker, cancel) = (TaskTracker::new(), CancellationToken::new());
    spawn(&app, &ServerConfig::default(), tenant, &tracker, &cancel);
    assert!(tracker.is_empty());

    let config = ServerConfig {
        delete_sessions_after_days: Some(90.try_into().expect("a valid expiry")),
        ..ServerConfig::default()
    };
    spawn(&app, &config, tenant, &tracker, &cancel);
    assert_eq!(tracker.len(), 1);
    cancel.cancel();
    tracker.close();
    tracker.wait().await;
}
