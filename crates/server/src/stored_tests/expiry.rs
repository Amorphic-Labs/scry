//! Session expiry against the dev stores: which sessions a pass queues for deletion, what holds a
//! pass back, and which queued ones the runner keeps.

use std::fs::File;
use std::path::Path;
use std::time::{Duration, SystemTime};

use scry_store::server::purge::{PurgeTarget, PurgedTable};
use scry_store::server::replay::{BatchScope, QueuedBatch};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use super::*;
use crate::expiry::{ExpiryError, fit_on_disk, pass, spawn, withdraw_queued};
use crate::session_index::SESSION_INDEX_VERSION;

/// When [`Replaying::insert`] says each record came.
fn arrival() -> DateTime<Utc> {
    at(5)
}

/// Writes an empty file at `path`, last modified at `modified`.
fn write_file(path: &Path, modified: DateTime<Utc>) {
    File::create(path)
        .and_then(|file| file.set_modified(SystemTime::from(modified)))
        .expect("writes the file");
}

impl Replaying {
    /// Inserts a log with `body`, of the tenant on [`EventsHarness`]'s stream, that came at `at` from
    /// the file at `path`.
    pub(super) async fn insert_from(&self, path: &Path, body: &str, at: DateTime<Utc>) {
        client_on(&self.database)
            .query(
                "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes, Body, LogAttributes) \
                 SELECT fromUnixTimestamp64Second({at:Int64}, 'UTC'), \
                   map('scry.tenant_id', {tenant:String}, 'scry.stream', {stream:String}), \
                   {body:String}, map('scry.file', {path:String})",
            )
            .param("at", at.timestamp())
            .param("tenant", self.tenant.to_string())
            .param("stream", EventsHarness::stream().as_str())
            .param("body", body)
            .param("path", path.to_str().expect("a UTF-8 path"))
            .execute()
            .await
            .expect("inserts a log");
    }

    /// Stores the facts of `session`, in the tree of `root`: last active at `active`.
    async fn write_activity(&self, session: &str, root: &str, active: DateTime<Utc>) {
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
            .param("settled", at(3).timestamp())
            .execute()
            .await
            .expect("writes a session's facts");
    }

    /// Dates every ended run an hour back, past the rest a batch gives.
    async fn end_the_rest(&self) {
        execute_as_owner(
            &self.stores.postgres,
            "UPDATE replays SET ended_at = ended_at - interval '1 hour'",
        )
        .await;
    }

    /// Begins the queue's next batch.
    async fn begin(&self) -> QueuedBatch {
        self.stores
            .postgres
            .begin_next_batch(NonZeroU32::MIN, BatchScope::Any)
            .await
            .expect("begins")
            .expect("a step is left")
    }

    /// Begins the queue's next batch, which fails.
    async fn fail_next(&self) {
        let batch = self.begin().await;
        let failed = self.stores.postgres.fail_steps(batch.steps(), "refused");
        failed.await.expect("fails the step");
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
    const SESSIONS: [&str; 6] = ["old", "inside", "parent", "child", "bare", "unsettled"];
    let r = Replaying::new("expiry-trees").await;
    let v1: Arc<dyn Harness> = Arc::new(EventsHarness::new(1));
    let bodies = SESSIONS.map(|session| format!("{session}:1:x"));
    r.insert(&bodies.each_ref().map(String::as_str)).await;
    r.normalize(&v1).await;
    // Every record came at the cutoff, "old"'s too, as a file read twice brings its old records
    // again. "bare" has no facts, so only its record says when it was active.
    let cutoff = arrival();
    r.write_activity("old", "old", at(4)).await;
    r.write_activity("inside", "inside", at(6)).await;
    r.write_activity("parent", "parent", at(0)).await;
    r.write_activity("child", "parent", at(6)).await;
    // Rows of "unsettled" wait to be counted in its facts.
    r.write_activity("unsettled", "unsettled", at(0)).await;
    let entry = Enqueue {
        tenant_id: TenantId::from_uuid(r.tenant),
        unit: Unit::Session(EventsHarness::session("unsettled")),
        seen_at: later(),
        ended: false,
    };
    let postgres = &r.stores.postgres;
    postgres
        .enqueue(&SESSION_FACTS_ID, 1, CursorPass::Live, &[entry])
        .await
        .expect("queues the session");

    assert_eq!(r.expire(cutoff, &SESSIONS).await, ["old"]);
    // The next batch waits until this one is done.
    assert_eq!(r.expire(at(59), &SESSIONS).await, ["old"]);

    r.replay(&runner(&v1)).await;
    assert_eq!(r.session_rows("old", &[], true).await, BTreeMap::new());
    for kept in &SESSIONS[1..] {
        assert_eq!(r.titles(kept).await, ["v1:x"], "{kept}");
    }

    // The parts this batch replaced are still on the disk.
    assert_eq!(r.expire(at(59), &SESSIONS).await, ["old"]);
    r.end_the_rest().await;
    // The longest idle first, and a tree's first session after its subagents.
    let queued = r.expire(at(7), &SESSIONS).await;
    assert_eq!(queued[..2], ["old", "bare"]);
    let tree: Vec<&str> = queued[2..]
        .iter()
        .copied()
        .filter(|session| *session != "inside")
        .collect();
    assert_eq!((queued.len(), tree), (5, vec!["child", "parent"]));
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
    r.fail_next().await;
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
async fn a_replay_or_a_failing_purge_holds_back_only_its_own_session() {
    const SESSIONS: [&str; 3] = ["replayed", "failing", "idle"];
    let r = Replaying::new("expiry-others").await;
    let v1: Arc<dyn Harness> = Arc::new(EventsHarness::new(1));
    r.insert(&["replayed:1:x", "failing:1:x", "idle:1:x"]).await;
    r.normalize(&v1).await;
    for (session, active) in [("replayed", 0), ("failing", 1), ("idle", 3)] {
        r.write_activity(session, session, at(active)).await;
    }
    r.start_session(&v1, "replayed").await;
    let replayed = r.begin().await;

    assert_eq!(r.expire(at(2), &SESSIONS).await, ["failing"]);
    let replay = r.stores.postgres.hold_step(&replayed.steps()[0], "a scan");
    replay.await.expect("holds the replay");
    r.fail_next().await;
    r.begin().await;
    assert_eq!(r.expire(at(4), &SESSIONS).await, ["failing", "idle"]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_tree_with_a_file_written_since_the_cutoff_is_kept() {
    const SESSIONS: [&str; 6] = [
        "idle",
        "gone",
        "written",
        "compressed",
        "parent",
        "subagent",
    ];
    let r = Replaying::new("expiry-files").await;
    let v1: Arc<dyn Harness> = Arc::new(EventsHarness::new(1));
    let home = tempfile::tempdir().expect("a temporary folder");
    let file = |session: &str| home.path().join(format!("{session}.jsonl"));
    for (n, session) in (0..).zip(SESSIONS) {
        let body = format!("{session}:m0:x");
        r.insert_from(&file(session), &body, arrival()).await;
        let root = if session == "subagent" {
            "parent"
        } else {
            session
        };
        r.write_activity(session, root, at(n)).await;
    }
    r.normalize(&v1).await;
    let cutoff = at(30);
    for session in ["idle", "parent"] {
        write_file(&file(session), at(29));
    }
    for session in ["written", "subagent"] {
        write_file(&file(session), cutoff);
    }
    write_file(&home.path().join("compressed.jsonl.zst"), cutoff);

    assert_eq!(r.expire(cutoff, &SESSIONS).await, ["idle", "gone"]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_that_goes_on_after_its_purge_was_queued_is_kept_whole() {
    const SESSIONS: [&str; 4] = ["idle", "resumed", "written", "begun"];
    let r = Replaying::new("expiry-resumed").await;
    let v1: Arc<dyn Harness> = Arc::new(EventsHarness::new(1));
    let runner = runner(&v1);
    let home = tempfile::tempdir().expect("a temporary folder");
    let file = home.path().join("written.jsonl");
    write_file(&file, at(0));
    r.insert(&["idle:1:x", "resumed:1:x", "written:1:x", "begun:1:x"])
        .await;
    r.insert_from(&file, "written:m0:x", arrival()).await;
    r.normalize(&v1).await;
    r.write_activity("begun", "begun", at(0)).await;
    assert_eq!(r.expire(at(6), &SESSIONS).await.len(), SESSIONS.len());

    // An earlier try had begun to delete the first one's rows.
    let begun = r.begin().await;
    let [step] = begun.steps() else {
        panic!("one step")
    };
    let counts = BTreeMap::from([(PurgedTable::SessionBlock, 1)]);
    let postgres = &r.stores.postgres;
    postgres
        .record_deleted_counts(step.replay, &counts)
        .await
        .expect("stores the counts");
    for resumed in ["resumed:2:more", "begun:2:more"] {
        r.insert_from(Path::new(""), resumed, later()).await;
    }
    write_file(&file, later());
    r.replay(&runner).await;

    for deleted in ["idle", "begun"] {
        assert_eq!(r.session_rows(deleted, &[], true).await, BTreeMap::new());
    }
    r.normalize(&v1).await;
    assert_eq!(r.titles("resumed").await, ["v1:more", "v1:x"]);
    assert_eq!(r.titles("written").await, ["v1:x"]);
    assert_eq!(
        BTreeSet::from_iter(r.purged(&SESSIONS).await),
        BTreeSet::from(["idle", "begun"])
    );
    assert_eq!(postgres.read_unfinished_replays().await.expect("reads"), []);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_batch_takes_no_more_than_the_disk_has_space_to_rewrite() {
    let r = Replaying::new("expiry-disk").await;
    let v1: Arc<dyn Harness> = Arc::new(EventsHarness::new(1));
    let day = Duration::from_hours(24);
    for (session, came) in [("a", arrival()), ("b", arrival() + day)] {
        let body = format!("{session}:m0:x");
        r.insert_from(Path::new(""), &body, came).await;
    }
    r.normalize(&v1).await;
    let (clickhouse, tenant) = (&r.stores.clickhouse, TenantId::from_uuid(r.tenant));
    let expired = clickhouse
        .read_expired_sessions(tenant, at(6) + day, SESSION_INDEX_VERSION)
        .await
        .expect("reads the expired sessions");
    let first = [expired[0].session_id];
    let bytes = clickhouse
        .read_purged_bytes(tenant, &first, SESSION_INDEX_VERSION)
        .await
        .expect("reads the bytes");
    let fitted = async |free_bytes| {
        let mut batch = expired.iter().collect();
        fit_on_disk(clickhouse, tenant, &mut batch, free_bytes)
            .await
            .map(|()| batch.len())
    };

    assert_eq!(fitted(u64::MAX).await.expect("fits"), 2);
    assert_eq!(fitted(2 * bytes).await.expect("fits"), 1);
    assert!(matches!(
        fitted(2 * bytes - 1).await,
        Err(ExpiryError::LowDisk { .. })
    ));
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
