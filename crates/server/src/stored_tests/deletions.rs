//! Deleted sessions against the dev stores: one that goes on, is replayed or comes back with a
//! restored backup stays deleted, and the usage its deletion keeps holds none of its text.

use std::path::Path;

use scry_pipeline::{DeletedSession, DeletedSessions, DeletionCause};

use super::*;
use crate::deletions::{Deletions, find_unlisted};
use crate::expiry::BATCH_SESSIONS;

/// The id of an event no other test writes.
fn event_id() -> EventId {
    EventId::from_bytes(random().to_be_bytes())
}

/// A word no other test writes.
fn planted() -> String {
    format!("planted{}", hex())
}

/// A list of its own, and what follows it.
fn following() -> (Arc<DeletedSessions>, Arc<Deletions>) {
    let list = Arc::new(DeletedSessions::default());
    let deletions = Arc::new(Deletions::new(Arc::clone(&list)));
    (list, deletions)
}

/// An entry of [`EventsHarness`]'s session `native` that a person deleted.
fn deleted(native: &str, keeps_usage: bool) -> DeletedSession {
    DeletedSession {
        session_id: EventsHarness::session(native),
        harness: EventsHarness::kind(),
        deleted_at: at(0),
        cause: DeletionCause::Asked,
        keeps_usage,
    }
}

impl Replaying {
    fn tenant_id(&self) -> TenantId {
        TenantId::from_uuid(self.tenant)
    }

    /// Runs `harness`'s and [`EventsConnector`]'s scans, following `deletions`, until each is idle.
    async fn normalize_following(&self, harness: &Arc<dyn Harness>, deletions: &Arc<Deletions>) {
        let connector = EventsConnector::new(1);
        let scans = [
            (
                Scan::for_harness(harness, &self.live, blocks(8)),
                ExtId::from(&harness.def().kind),
                harness.storage_normalizers(),
            ),
            (
                Scan::for_connector(&connector, &self.live, blocks(8)),
                connector.id().clone(),
                connector.normalizers(),
            ),
        ];
        for (scans, owner, normalizers) in scans {
            let scans: Vec<Scan> = scans
                .into_iter()
                .map(|scan| scan.with_deletions(deletions))
                .collect();
            self.run_scans(&scans, &owner, &normalizers).await;
        }
    }

    /// Asks the API, following `deletions`, to purge session `native`, and answers its status.
    async fn ask_purge(
        &self,
        deletions: &Arc<Deletions>,
        native: &str,
        drop_usage: bool,
    ) -> StatusCode {
        let app = app_on(Arc::clone(&self.stores), self.tenant_id());
        let mut app = Arc::into_inner(app).expect("the only reference");
        app.deletions = Arc::clone(deletions);
        let body = serde_json::json!({
            "session_id": EventsHarness::session(native),
            "drop_usage": drop_usage,
        });
        let (status, _, _) = send(
            &Arc::new(app),
            "POST",
            "/api/v0/purges/sessions",
            Some(&body.to_string()),
        )
        .await;
        status
    }

    /// Writes a model call of `session` that put out `output` tokens.
    async fn write_call(&self, native: &str, call: EventId, output: u64) {
        client_on(&self.database)
            .query(
                "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, stream, \
                    session_id, requested_model, output) \
                 SELECT {tenant:UUID}, toFixedString(unhex({event:String}), 16), \
                   toDateTime64('2026-01-02 03:04:05', 9), toDateTime64('2026-01-02 03:04:05', 9), \
                   'claude-code.transcript', toFixedString(unhex({session:String}), 16), \
                   'claude-test', {output:UInt64}",
            )
            .param("tenant", self.tenant.to_string())
            .param("event", call.to_string())
            .param("session", EventsHarness::session(native).to_string())
            .param("output", output)
            .execute()
            .await
            .expect("inserts the call");
    }

    /// The output tokens the totals count of session `native`, as the usage views read its newest
    /// batch of call lines.
    async fn counted_output(&self, native: &str) -> u64 {
        client_on(&self.database)
            .query(
                "SELECT sum(ifNull(output, 0)) FROM core_llm_call_line \
                 WHERE tenant_id = {tenant:UUID} \
                   AND session_id = toFixedString(unhex({session:String}), 16) \
                   AND (session_id, linker_version, generation) IN ( \
                     SELECT unit, newest.1, newest.2 FROM ( \
                       SELECT unit, max((linker_version, generation)) AS newest FROM core_link \
                       WHERE tenant_id = {tenant:UUID} AND linker = 'core.call_lines' \
                         AND kind = 'batch' GROUP BY unit))",
            )
            .param("tenant", self.tenant.to_string())
            .param("session", EventsHarness::session(native).to_string())
            .fetch_one()
            .await
            .expect("reads the call lines")
    }

    /// Writes the OTel record of `call` in session `native`, which put out `output` tokens on
    /// account `acct-a`.
    async fn write_facet(&self, native: &str, call: EventId, output: u64) {
        client_on(&self.database)
            .query(
                "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
                    requested_model, check_output, account) \
                 SELECT {tenant:UUID}, toFixedString(unhex({event:String}), 16), \
                   toDateTime64('2026-01-02 03:04:05', 9), 'claude-code.otel', \
                   toFixedString(unhex({session:String}), 16), 'claude-test', {output:UInt64}, \
                   'acct-a'",
            )
            .param("tenant", self.tenant.to_string())
            .param("event", call.to_string())
            .param("session", EventsHarness::session(native).to_string())
            .param("output", output)
            .execute()
            .await
            .expect("inserts the facet");
    }

    /// Writes a reading of `acct-a`'s quota, taken 5 minutes after [`Self::write_call`]'s calls.
    async fn write_quota_sample(&self) {
        let fetched_at = "2026-01-02T03:09:05Z".parse().expect("a valid time");
        let origin = RowOrigin {
            tenant_id: self.tenant_id(),
            harness: HarnessKind::ClaudeCode,
            ts: fetched_at,
        };
        self.write_foreign([CoreRow::QuotaSample(Box::new(
            scry_schema::QuotaSampleRow {
                header: origin.header(event_id()),
                harness: origin.harness.clone(),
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
            },
        ))])
        .await;
    }

    /// Opens the call lines' cursors over the quota samples, as a start at a new version of them
    /// does.
    async fn open_quota_cursors(&self) {
        let samples = SourceTable::Core(CoreTable::QuotaSample);
        let consumer = LinkConsumer::call_lines();
        let head = head(&self.stores.clickhouse, samples).await;
        self.stores
            .postgres
            .open_linker_cursors(
                consumer.id(),
                consumer.version(),
                CoreTable::QuotaSample,
                head,
                BackfillStart::TableStart,
            )
            .await
            .expect("opens");
    }

    /// Runs the call lines' `pass` over the quota samples until it is idle and settles what it
    /// queued.
    async fn follow_quota_samples(&self, pass: CursorPass) {
        let samples = SourceTable::Core(CoreTable::QuotaSample);
        let consumer = Arc::new(LinkConsumer::call_lines());
        let cursor = LinkCursor::for_consumer(&consumer)
            .find(|cursor| cursor.key().table() == samples && cursor.key().pass() == pass)
            .expect("the consumer reads the quota samples");
        while cursor
            .pass(&self.stores, &fresh(), &settle_at_once())
            .await
            .expect("passes")
            == Progress::Advanced
        {}
        consumer
            .settle(&self.stores, &settle_at_once())
            .await
            .expect("settles");
    }

    /// The session purges that haven't deleted their session yet.
    async fn pending_purges(&self) -> usize {
        self.stores
            .postgres
            .read_pending_session_purges(self.tenant_id())
            .await
            .expect("reads the purges")
            .len()
    }

    /// Writes a call of session `native` at the offset `place` of its file that put out `output`
    /// tokens.
    async fn write_own_call(&self, native: &str, place: u64, output: u64) {
        self.write_rows(
            native,
            &format!(
                "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, \
                    source_offset, served_model, output) \
                 SELECT {{tenant:UUID}}, toFixedString(unhex({{event:String}}), 16), \
                   toDateTime64('2026-01-02 03:04:05', 9) + {place}, 'claude-code.transcript', \
                   toFixedString(unhex({{session:String}}), 16), {place}, 'claude-test', {output}"
            ),
        )
        .await;
    }

    /// Writes a reading of session `native`'s running total at the offset `place` of its file:
    /// `output` tokens so far, its subagents' among them.
    async fn write_total(&self, native: &str, place: u64, output: u64) {
        self.write_rows(
            native,
            &format!(
                "INSERT INTO core_session_metric (tenant_id, event_id, ts, stream, session_id, \
                    metric, temporality, is_monotonic, series_start, value, metric_attributes, \
                    attributes) \
                 SELECT {{tenant:UUID}}, toFixedString(unhex({{event:String}}), 16), \
                   toDateTime64('2026-01-02 03:04:05', 9), 'claude-code.transcript', \
                   toFixedString(unhex({{session:String}}), 16), 'cost-state.modelUsage', \
                   'cumulative', true, toDateTime64('2026-01-02 03:00:00', 9), {output}, \
                   map('model', 'claude-test', 'type', 'output'), \
                   map('claude-code.source_offset', '{place}')"
            ),
        )
        .await;
    }

    /// Makes session `native` a subagent of `root`, whose tool call names it when `is_named`.
    async fn write_subagent(&self, native: &str, root: &str, is_named: bool) {
        let child = EventsHarness::session(native);
        let root_session = EventsHarness::session(root);
        self.write_rows(
            native,
            &format!(
                "INSERT INTO core_session (tenant_id, event_id, ts, stream, native_id, harness, \
                    root_session_id, relation) \
                 SELECT {{tenant:UUID}}, toFixedString(unhex({{session:String}}), 16), \
                   toDateTime64('2026-01-02 03:04:05', 9), 'claude-code.transcript', '{native}', \
                   'claude-code', toFixedString(unhex('{root_session}'), 16), 'subagent' \
                 WHERE {{event:String}} != ''"
            ),
        )
        .await;
        if is_named {
            self.write_rows(
                root,
                &format!(
                    "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, \
                        end_time, status, spawned_session_id) \
                     SELECT {{tenant:UUID}}, toFixedString(unhex({{event:String}}), 16), \
                       toDateTime64('2026-01-02 03:04:05', 9), 'claude-code.transcript', \
                       toFixedString(unhex({{session:String}}), 16), \
                       toDateTime64('2026-01-02 03:04:05', 9), 'ok', \
                       toFixedString(unhex('{child}'), 16)"
                ),
            )
            .await;
        }
    }

    /// Runs `statement`, which inserts a row of session `native` under a new event.
    async fn write_rows(&self, native: &str, statement: &str) {
        client_on(&self.database)
            .query(statement)
            .param("tenant", self.tenant.to_string())
            .param("event", event_id().to_string())
            .param("session", EventsHarness::session(native).to_string())
            .execute()
            .await
            .expect("inserts the row");
    }

    /// Settles the call lines of session `native`.
    async fn settle_call_lines(&self, native: &str) {
        settle_sessions(
            &self.stores,
            &Arc::new(LinkConsumer::call_lines()),
            self.tenant_id(),
            &[EventsHarness::session(native)],
        )
        .await
        .expect("settles");
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn two_simultaneous_deletions_remove_late_connector_records_and_leave_the_neighbor() {
    let r = Replaying::new("deletions-concurrent").await;
    let harness = events_harness(1);
    let (_, deletions) = following();
    let (gone, kept) = (planted(), planted());
    r.insert(&["a:1:x", "b:1:y", "c:1:z"]).await;
    r.normalize_following(&harness, &deletions).await;
    let concurrent = ["a:2:late", "b:2:late", "c:2:later"];
    let (a, b, ()) = tokio::join!(
        r.ask_purge(&deletions, "a", false),
        r.ask_purge(&deletions, "b", true),
        r.insert(&concurrent),
    );
    assert_eq!((a, b), (StatusCode::ACCEPTED, StatusCode::ACCEPTED));
    let purging = Runner::new(
        &[Arc::clone(&harness)],
        &[Box::new(EventsConnector::new(1))],
        &replay_config(),
    )
    .with_deletions(&deletions);
    r.replay(&purging).await;
    let late = format!("a:3:{gone}");
    let other = format!("c:3:{kept}");
    r.insert_on(
        &EventsConnector::stream(),
        &[(r.tenant, &late), (r.tenant, &other)],
    )
    .await;
    r.normalize_following(&harness, &deletions).await;
    deletions.sweep(&r.stores, r.tenant_id()).await.unwrap();
    r.replay(&purging).await;
    assert!(r.titles("a").await.is_empty() && r.titles("b").await.is_empty());
    assert!(r.titles("c").await.contains(&format!("v1:{kept}")));
    assert_eq!(r.tables_holding(&gone).await, Vec::<String>::new());
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_failed_purge_of_restored_text_prevents_serving_it() {
    let r = Replaying::new("deletions-failed").await;
    let harness = events_harness(1);
    r.insert(&["a:1:private"]).await;
    r.normalize(&harness).await;
    let app = app_on(Arc::clone(&r.stores), r.tenant_id());
    assert_eq!(
        r.ask_purge(&app.deletions, "a", false).await,
        StatusCode::ACCEPTED
    );
    execute_as_owner(&r.stores.postgres,
        "UPDATE replays SET stall_kind = 'failing', stalled_since = now(), stall_reason = 'retry' WHERE ended_at IS NULL").await;
    assert!(
        crate::clear_returned(
            &app,
            r.tenant_id(),
            true,
            &tokio_util::task::TaskTracker::new(),
            &tokio_util::sync::CancellationToken::new()
        )
        .await
        .is_err()
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_failing_purge_without_a_restore_allows_two_starts() {
    for cause in [DeletionCause::Asked, DeletionCause::Expired] {
        let r = Replaying::new("deletions-restart").await;
        let harness = events_harness(1);
        r.insert(&["a:1:gone"]).await;
        r.normalize(&harness).await;
        let (list, deletions) = following();
        list.add(DeletedSession {
            cause,
            ..deleted("a", true)
        })
        .expect("lists");
        deletions
            .sweep(&r.stores, r.tenant_id())
            .await
            .expect("queues");
        execute_as_owner(
            &r.stores.postgres,
            "UPDATE replays SET stall_kind = 'failing', stalled_since = now(), \
             stall_reason = 'disk full' WHERE ended_at IS NULL",
        )
        .await;
        let captured = Captured::default();
        let writer = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_writer(move || writer.clone())
            .finish();
        let _traced = tracing::subscriber::set_default(subscriber);
        for _ in 0..2 {
            let app = app_on(Arc::clone(&r.stores), r.tenant_id());
            let mut app = Arc::into_inner(app).expect("the only reference");
            app.deletions = Arc::new(Deletions::new(Arc::clone(&list)));
            let cancel = CancellationToken::new();
            crate::clear_returned(&app, r.tenant_id(), false, &TaskTracker::new(), &cancel)
                .await
                .expect("a failed purge leaves the server available");
            assert!(!cancel.is_cancelled());
            assert_eq!(r.pending_purges().await, 1);
        }
        let log = String::from_utf8(captured.0.lock().expect("log").clone()).expect("text");
        assert_eq!(
            log.lines()
                .filter(|line| line.contains("1 remaining") && line.contains("GET /api/v0/purges"))
                .count(),
            2,
            "{log}"
        );
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn copied_volumes_finish_deleting_in_the_background_after_the_wait() {
    let r = Replaying::new("deletions-copied").await;
    let harness = events_harness(1);
    r.insert(&["a:1:gone", "b:1:kept"]).await;
    r.normalize(&harness).await;
    let (list, deletions) = following();
    list.add(deleted("a", true)).expect("lists");
    let app = app_on(Arc::clone(&r.stores), r.tenant_id());
    let mut app = Arc::into_inner(app).expect("the only reference");
    app.deletions = Arc::clone(&deletions);
    let cancel = CancellationToken::new();
    let tracker = TaskTracker::new();
    let starting = crate::clear_returned(&app, r.tenant_id(), false, &tracker, &cancel);
    tokio::pin!(starting);
    // Hold the replay runner back until the startup wait expires.
    tokio::select! {
        result = &mut starting => panic!("started without waiting: {result:?}"),
        waiting = tokio::time::timeout(Duration::from_secs(30), deletions.waiting_for_purge.notified()) =>
            waiting.expect("startup began waiting for the purge"),
    }
    tokio::time::pause();
    tokio::time::advance(Duration::from_mins(11)).await;
    tokio::time::resume();
    tokio::time::timeout(Duration::from_secs(10), starting)
        .await
        .expect("the wait is bounded")
        .expect("opens the server");
    assert!(!cancel.is_cancelled());
    assert_eq!(r.pending_purges().await, 1);
    r.replay(&runner(&harness).with_deletions(&deletions)).await;
    assert_eq!(r.titles("a").await, Vec::<String>::new());
    assert_eq!(r.titles("b").await, ["v1:kept"]);
    assert_eq!(r.pending_purges().await, 0);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn upgrading_a_version_three_index_finds_nameless_lines_on_both_starts() {
    let r = Replaying::new("deletions-upgrade").await;
    let harness = events_harness(1);
    r.insert_from(Path::new("/p/a.jsonl"), "-:2:private", at(1))
        .await;
    r.start(&harness).await;
    r.stores
        .postgres
        .record_index_version(&EventsHarness::indexed_stream(), 3)
        .await
        .expect("the previous index was complete");
    for _ in 0..2 {
        r.replay(&runner(&harness)).await;
        let session = EventsHarness::session("a");
        let indexed = r
            .stores
            .clickhouse
            .read_indexed_sessions(r.tenant_id(), &[session], SESSION_INDEX_VERSION)
            .await
            .expect("reads the index");
        assert!(indexed.contains(&session));
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_deleted_session_that_goes_on_is_stored_nowhere_and_its_records_go_again() {
    let r = Replaying::new("deletions-goes-on").await;
    let harness = events_harness(1);
    let (list, deletions) = following();
    let (before, after) = (planted(), planted());
    r.insert(&[&format!("a:1:{before}"), "b:1:z"]).await;
    r.normalize_following(&harness, &deletions).await;
    assert_eq!(r.titles("a").await, [format!("v1:{before}")]);

    let purging = runner(&harness).with_deletions(&deletions);
    assert_eq!(
        r.ask_purge(&deletions, "a", true).await,
        StatusCode::ACCEPTED
    );
    let listed = list
        .listed()
        .get(EventsHarness::session("a"))
        .cloned()
        .expect("listed before its purge ran");
    assert_eq!(
        (listed.cause, listed.keeps_usage),
        (DeletionCause::Asked, false)
    );
    r.replay(&purging).await;
    assert_eq!(r.tables_holding(&before).await, Vec::<String>::new());

    // The harness's file grows, a connector names the session, and the file is read again.
    r.insert(&[&format!("a:2:{after}"), &format!("a:1:{before}"), "b:2:y"])
        .await;
    r.insert_on(
        &EventsConnector::stream(),
        &[(r.tenant, "a:9:conn"), (r.tenant, "b:9:conn")],
    )
    .await;
    r.normalize_following(&harness, &deletions).await;
    assert_eq!(r.titles("a").await, Vec::<String>::new());
    assert_eq!(r.titles("b").await, ["v1:conn", "v1:y", "v1:z"]);
    // A replay of everything brings none of it back either.
    let replaying = Runner::new(
        &[Arc::clone(&harness)],
        &[Box::new(EventsConnector::new(1))],
        &replay_config(),
    )
    .with_deletions(&deletions);
    r.start_owner(&EventsConnector::ext_id()).await;
    r.replay(&replaying).await;
    assert_eq!(r.titles("a").await, Vec::<String>::new());

    // The records themselves go with the next sweep.
    assert_eq!(r.tables_holding(&after).await, ["raw_otel_logs"]);
    deletions
        .sweep(&r.stores, r.tenant_id())
        .await
        .expect("sweeps");
    r.replay(&purging).await;
    for word in [&before, &after] {
        assert_eq!(r.tables_holding(word).await, Vec::<String>::new());
    }
    assert_eq!(r.titles("b").await, ["v1:conn", "v1:y", "v1:z"]);

    // Nothing is left, so the next sweep queues nothing.
    deletions
        .sweep(&r.stores, r.tenant_id())
        .await
        .expect("sweeps");
    assert_eq!(r.pending_purges().await, 0);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn sessions_of_a_restored_backup_that_were_deleted_since_are_deleted_again() {
    let r = Replaying::new("deletions-restored").await;
    let harness = events_harness(1);
    let (list, deletions) = following();
    // The stores as a backup from before the deletion holds them, and the list, which no backup
    // replaces.
    let word = planted();
    r.insert(&[&format!("a:1:{word}"), "b:1:z"]).await;
    r.normalize(&harness).await;
    r.write_call("a", EventId::from_bytes(random().to_be_bytes()), 70)
        .await;
    list.add(deleted("a", true)).expect("lists");

    deletions
        .sweep(&r.stores, r.tenant_id())
        .await
        .expect("sweeps");
    // A second look queues no second purge while the first waits.
    deletions
        .sweep(&r.stores, r.tenant_id())
        .await
        .expect("sweeps");
    let (_, _, page) = send(
        &app_on(Arc::clone(&r.stores), r.tenant_id()),
        "GET",
        "/api/v0/purges",
        None,
    )
    .await;
    assert_eq!(page["items"].as_array().map(Vec::len), Some(1), "{page}");
    r.replay(&runner(&harness).with_deletions(&deletions)).await;
    assert_eq!(r.tables_holding(&word).await, Vec::<String>::new());
    assert_eq!(r.titles("b").await, ["v1:z"]);
    assert_eq!(r.counted_output("a").await, 70, "its usage was kept");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_deletion_keeps_copies_only_while_it_keeps_usage() {
    let r = Replaying::new("deletions-copies").await;
    let harness = events_harness(1);
    let (_, deletions) = following();
    r.insert(&["a:1:x"]).await;
    r.normalize(&harness).await;
    r.write_rows("a", "INSERT INTO core_call_copy (tenant_id, event_id, ts, session_id, source_id, kind, stream, output) \
        SELECT {tenant:UUID}, unhex({event:String}), toDateTime64('2026-01-02 03:04:05', 9), \
        unhex({session:String}), unhex({event:String}), 'request', 'test-replay.events', 5").await;
    let purging = runner(&harness).with_deletions(&deletions);
    for drop_usage in [false, true] {
        assert_eq!(
            r.ask_purge(&deletions, "a", drop_usage).await,
            StatusCode::ACCEPTED
        );
        r.replay(&purging).await;
        let rows = r.stored_session_rows("a", &[]).await;
        assert_eq!(
            rows.get("core_call_copy").copied(),
            (!drop_usage).then_some(1)
        );
        deletions
            .sweep(&r.stores, r.tenant_id())
            .await
            .expect("sweeps");
        assert_eq!(r.pending_purges().await, 0, "kept usage is no restore");
        let (_, rebuilt) = following();
        rebuilt.seed(&r.stores, r.tenant_id()).await.expect("seeds");
        let entry = rebuilt
            .get(EventsHarness::session("a"))
            .expect("still deleted");
        assert_eq!(entry.keeps_usage, !drop_usage);
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_purge_revokes_every_number_even_when_it_keeps_the_usage() {
    let mut r = Replaying::new("purged-table").await;
    scry_store::test_util::add_tenant(&r.stores.postgres, site_tenant()).await;
    r.tenant = *site_tenant().as_uuid();
    let harness = events_harness(1);
    let (_, deletions) = following();
    r.insert(&["a:1:x"]).await;
    r.normalize(&harness).await;
    r.write_rows("a", "INSERT INTO core_call_copy (tenant_id, event_id, ts, session_id, source_id, kind, stream, output, call_id, raw_ref) \
        SELECT {tenant:UUID}, unhex({event:String}), toDateTime64('2026-01-02 03:04:05', 9), \
        unhex({session:String}), unhex({event:String}), 'request', 'test-replay.events', 5, unhex({event:String}), ('raw_otel_logs', 1, 0)").await;
    let app = app_on(Arc::clone(&r.stores), r.tenant_id());
    let counter = app.counters.get(r.tenant_id()).expect("one tenant");
    let purging = runner(&harness)
        .with_deletions(&deletions)
        .with_counters(&app.counters);
    let mut inputs = crate::counter::Inputs::default();
    let peer = app_on(Arc::clone(&r.stores), r.tenant_id());
    let mut peer_inputs = crate::counter::Inputs::default();
    for drop_usage in [false, true] {
        let before = inputs.tick(&app, r.tenant_id()).await;
        let pinned = peer_inputs.tick(&peer, r.tenant_id()).await;
        // A client can still ask either server for its latest count. Only the server
        // that issued a number can serve that snapshot.
        let tokens =
            "/api/v0/metrics/scry.tokens?from=2026-01-01T00:00:00Z&to=2026-01-03T00:00:00Z";
        for (server, number) in [(&app, before.number), (&peer, pinned.number)] {
            let (status, _, body) = send(server, "GET", tokens, None).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["table"], number.to_string());
        }
        let foreign = format!("{tokens}&table={}", before.number);
        assert_eq!(send(&peer, "GET", &foreign, None).await.0, StatusCode::GONE);
        assert_eq!(
            before.table.calls(EventsHarness::session("a"))[0]
                .sum
                .tokens[4],
            5
        );
        assert_eq!(
            r.ask_purge(&deletions, "a", drop_usage).await,
            StatusCode::ACCEPTED
        );
        r.replay(&purging).await;
        assert!(counter.at(Some(before.number)).is_err());
        let range = "/api/v0/usage/total?from=2026-01-01T00:00:00Z&to=2026-01-03T00:00:00Z";
        let (status, _, gone) = send(
            &peer,
            "GET",
            &format!("{range}&table={}", pinned.number),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::GONE, "{gone}");
        assert_eq!(
            send(&peer, "GET", range, None).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_no_stale_usage(&peer, pinned.number).await;
        let after = inputs.tick(&app, r.tenant_id()).await;
        assert_eq!(
            peer_inputs.tick(&peer, r.tenant_id()).await.table,
            after.table
        );
        assert!(after.number > before.number);
        assert_eq!(
            after.table.calls(EventsHarness::session("a")).is_empty(),
            drop_usage
        );
        let restarted = app_on(Arc::clone(&r.stores), r.tenant_id());
        assert_eq!(
            after.table,
            crate::counter::Inputs::default()
                .tick(&restarted, r.tenant_id())
                .await
                .table
        );
    }
}

async fn assert_no_stale_usage(peer: &Arc<App>, table: u64) {
    let range = "from=2026-01-01T00:00:00Z&to=2026-01-03T00:00:00Z";
    for route in ["metrics/scry.tokens", "usage/figures"] {
        let latest = format!("/api/v0/{route}?{range}&bucket=1d");
        let pinned = format!("{latest}&table={table}");
        let (status, _, body) = send(peer, "GET", &pinned, None).await;
        assert_eq!(status, StatusCode::GONE, "{route}: {body}");
        assert_eq!(body["type"], "/problems/table-gone");
        let (status, _, body) = send(peer, "GET", &latest, None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{route}: {body}");
    }
    let query = serde_json::json!({
        "query": {"source": "metric", "metric_id": "scry.tokens", "value_name": "tokens", "filters": []},
        "group_by": [],
        "range_start": "2026-01-01T00:00:00Z",
        "range_end": "2026-01-03T00:00:00Z"
    });
    let (status, _, body) = send(peer, "POST", "/api/v0/query", Some(&query.to_string())).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_deletion_keeps_the_tokens_until_asked_to_drop_them_too() {
    let r = Replaying::new("deletions-usage").await;
    let harness = events_harness(1);
    let (_, deletions) = following();
    let word = planted();
    r.insert(&[&format!("a:1:{word}"), "b:1:z"]).await;
    r.normalize(&harness).await;
    let calls = [random(), random()].map(|id| EventId::from_bytes(id.to_be_bytes()));
    r.write_call("a", calls[0], 30).await;
    r.write_call("a", calls[1], 12).await;

    let purging = runner(&harness).with_deletions(&deletions);
    assert_eq!(
        r.ask_purge(&deletions, "a", false).await,
        StatusCode::ACCEPTED
    );
    r.replay(&purging).await;
    assert_eq!(r.tables_holding(&word).await, Vec::<String>::new());
    assert_eq!(r.counted_output("a").await, 42);
    let rows = r.stored_session_rows("a", &[]).await;
    assert_eq!(
        rows,
        BTreeMap::from([("core_llm_call_line".to_owned(), 2)]),
        "nothing else of the session is left"
    );

    // Its records are gone, so only the list still knows it.
    assert_eq!(
        r.ask_purge(&deletions, "a", false).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        r.ask_purge(&deletions, "a", true).await,
        StatusCode::ACCEPTED
    );
    r.replay(&purging).await;
    assert_eq!(r.counted_output("a").await, 0);
    assert!(r.stored_session_rows("a", &[]).await.is_empty());
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_list_never_written_is_filled_from_the_purges_of_sessions_still_gone() {
    let r = Replaying::new("deletions-seed").await;
    let harness = events_harness(1);
    r.insert(&["gone:1:x", "resumed:1:y", "kept:1:z"]).await;
    r.normalize(&harness).await;
    for (native, requested_by) in [("gone", "expiry"), ("resumed", "local")] {
        r.stores
            .postgres
            .start_session_purge(
                r.tenant_id(),
                &EventsHarness::kind(),
                EventsHarness::session(native),
                requested_by,
            )
            .await
            .expect("starts the purge");
    }
    // A release that kept no list stored a session again that went on after its purge.
    r.replay(&runner(&harness)).await;
    r.insert(&["resumed:2:later"]).await;
    r.normalize(&harness).await;

    let (list, deletions) = following();
    deletions
        .seed(&r.stores, r.tenant_id())
        .await
        .expect("fills the list");
    let listed: Vec<(SessionId, DeletionCause, bool)> = list
        .listed()
        .sessions()
        .map(|deleted| (deleted.session_id, deleted.cause, deleted.keeps_usage))
        .collect();
    assert_eq!(
        listed,
        [(
            EventsHarness::session("gone"),
            DeletionCause::Expired,
            false
        )]
    );

    // A list that was written is the newer word, whatever the purges say.
    list.take_back(EventsHarness::session("gone"), at(1))
        .expect("takes it back");
    deletions
        .seed(&r.stores, r.tenant_id())
        .await
        .expect("reads the list");
    assert!(list.listed().is_empty());
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_list_that_lost_entries_gets_them_back_from_the_purges() {
    let r = Replaying::new("deletions-unlisted").await;
    let harness = events_harness(1);
    r.insert(&["first:1:x", "second:1:y"]).await;
    r.normalize(&harness).await;
    let (list, deletions) = following();
    for native in ["first", "second"] {
        let status = r.ask_purge(&deletions, native, true).await;
        assert_eq!(status, StatusCode::ACCEPTED);
    }
    let receipt = list.receipt();
    r.replay(&runner(&harness).with_deletions(&deletions)).await;

    let older = DeletedSessions::default();
    older.add(deleted("first", false)).expect("lists");
    let unlisted = find_unlisted(&r.stores, r.tenant_id(), &older)
        .await
        .expect("reads the purges");
    let ids: Vec<SessionId> = unlisted.iter().map(|deleted| deleted.session_id).collect();
    assert_eq!(ids, [EventsHarness::session("second")]);
    assert!(!receipt.is_met_by(&older.listed(), &[]));
    assert!(receipt.is_met_by(&older.listed(), &unlisted));
}

#[tokio::test]
#[ignore = "needs the services"]
async fn postgres_keeps_what_the_list_holds_after_each_change() {
    let database = DedicatedDatabase::new("deletions-receipt");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let (list, deletions) = following();
    let mut app = Arc::into_inner(app_reading((*database).clone(), tenant).await)
        .expect("the only reference");
    app.deletions = deletions;
    let app = Arc::new(app);
    let postgres = &app.stores.postgres;
    execute_as_owner(
        postgres,
        "INSERT INTO install (install_id) VALUES (gen_random_uuid())",
    )
    .await;
    let read = async || postgres.read_list_receipt().await.expect("reads");
    assert_eq!(read().await, None);

    let (tracker, cancel) = (TaskTracker::new(), CancellationToken::new());
    crate::deletions::spawn_receipts(&app, &tracker, &cancel);
    for native in ["first", "second"] {
        list.add(deleted(native, true)).expect("lists");
        tokio::time::timeout(Duration::from_secs(60), async {
            while read().await != Some(list.receipt()) {}
        })
        .await
        .expect("Postgres holds the newest receipt");
    }
    cancel.cancel();
    tracker.close();
    tracker.wait().await;
}

#[tokio::test]
#[ignore = "needs the services"]
async fn an_expired_session_is_listed_once_it_is_deleted_and_keeps_its_usage() {
    let r = Replaying::new("deletions-expired").await;
    let harness = events_harness(1);
    let (list, deletions) = following();
    r.insert(&["a:1:x"]).await;
    r.normalize(&harness).await;
    r.write_call("a", EventId::from_bytes(random().to_be_bytes()), 5)
        .await;
    r.stores
        .postgres
        .start_session_purge(
            r.tenant_id(),
            &EventsHarness::kind(),
            EventsHarness::session("a"),
            "expiry",
        )
        .await
        .expect("starts the purge");
    assert!(list.listed().is_empty(), "it can still be kept");
    r.replay(&runner(&harness).with_deletions(&deletions)).await;
    let cause = list
        .listed()
        .get(EventsHarness::session("a"))
        .map(|deleted| deleted.cause);
    assert_eq!(cause, Some(DeletionCause::Expired));
    assert_eq!(r.titles("a").await, Vec::<String>::new());
    assert_eq!(r.counted_output("a").await, 5);
}

// Claude Code's `summary` line holds a session's title and names no session.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_line_that_names_no_session_goes_with_the_one_its_file_is_named_after() {
    let r = Replaying::new("deletions-file").await;
    let harness = events_harness(1);
    let (_, deletions) = following();
    let (gone, kept) = (planted(), planted());
    r.insert_from(Path::new("/p/a.jsonl"), "a:1:x", at(1)).await;
    r.normalize(&harness).await;
    r.insert_from(Path::new("/p/a.jsonl"), &format!("-:2:{gone}"), at(1))
        .await;
    r.insert_from(Path::new("/p/b.jsonl"), &format!("-:3:{kept}"), at(1))
        .await;
    // The index has to name the scanned line, and the purge finds the one no scan has read yet.
    r.normalize(&harness).await;
    r.insert_from(Path::new("/p/a.jsonl"), &format!("-:4:{gone}"), at(1))
        .await;
    assert_eq!(
        r.ask_purge(&deletions, "a", false).await,
        StatusCode::ACCEPTED
    );
    r.replay(&runner(&harness).with_deletions(&deletions)).await;
    assert_eq!(r.tables_holding(&gone).await, Vec::<String>::new());
    assert_eq!(
        r.tables_holding(&kept).await,
        ["core_quota_sample", "raw_otel_logs"]
    );
}

// Every reading of an account's quota stores the call lines of its recent calls' sessions again,
// live and, at a new version of the lines, over every reading there ever was.
#[tokio::test]
#[ignore = "needs the services"]
async fn the_kept_usage_outlives_the_next_quota_reading_and_a_new_version_of_the_lines() {
    for pass in [CursorPass::Live, CursorPass::Backfill] {
        let r = Replaying::new("deletions-quota").await;
        let harness = events_harness(1);
        let (_, deletions) = following();
        r.insert(&["a:1:x"]).await;
        r.normalize(&harness).await;
        let call = event_id();
        r.write_call("a", call, 42).await;
        r.write_facet("a", call, 42).await;
        assert_eq!(
            r.ask_purge(&deletions, "a", false).await,
            StatusCode::ACCEPTED
        );
        r.replay(&runner(&harness).with_deletions(&deletions)).await;
        assert_eq!(r.counted_output("a").await, 42);

        match pass {
            CursorPass::Live => {
                r.open_quota_cursors().await;
                r.write_quota_sample().await;
            }
            CursorPass::Backfill => {
                r.write_quota_sample().await;
                r.open_quota_cursors().await;
            }
        }
        r.follow_quota_samples(pass).await;
        assert_eq!(r.counted_output("a").await, 42, "{pass:?}");
    }
}

// Claude Code's OTel record of a subagent's call sits in the session that ran the subagent and
// counts as a call only where the transcript's is missing, which a deletion of the subagent's
// session makes it.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_subagents_kept_call_counts_once_whichever_sessions_are_deleted() {
    let r = Replaying::new("deletions-subagent").await;
    let harness = events_harness(1);
    let (_, deletions) = following();
    r.insert(&["sub:1:x", "root:1:y"]).await;
    r.normalize(&harness).await;
    let (shared, side) = (event_id(), event_id());
    r.write_call("sub", shared, 70).await;
    r.write_facet("root", shared, 70).await;
    // A side request, which no transcript holds.
    r.write_facet("root", side, 3).await;
    let counted = async || {
        [
            r.counted_output("sub").await,
            r.counted_output("root").await,
        ]
    };
    r.settle_call_lines("sub").await;
    r.settle_call_lines("root").await;
    assert_eq!(counted().await, [70, 3]);

    let purging = runner(&harness).with_deletions(&deletions);
    for deleted in ["sub", "root"] {
        assert_eq!(
            r.ask_purge(&deletions, deleted, false).await,
            StatusCode::ACCEPTED
        );
        r.replay(&purging).await;
        r.settle_call_lines("root").await;
        r.settle_call_lines("sub").await;
        assert_eq!(counted().await, [70, 3], "after {deleted} was deleted");
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn an_expired_session_that_goes_on_adds_to_the_usage_its_expiry_kept() {
    let r = Replaying::new("deletions-resumed").await;
    let harness = events_harness(1);
    let (list, deletions) = following();
    r.insert(&["a:1:x"]).await;
    r.normalize(&harness).await;
    let before = event_id();
    r.write_call("a", before, 42).await;
    list.add(DeletedSession {
        cause: DeletionCause::Expired,
        ..deleted("a", true)
    })
    .expect("lists");
    let purging = runner(&harness).with_deletions(&deletions);
    deletions
        .sweep(&r.stores, r.tenant_id())
        .await
        .expect("sweeps");
    r.replay(&purging).await;
    assert_eq!(r.counted_output("a").await, 42);

    // Its harness sends only what it wrote since.
    list.take_back(EventsHarness::session("a"), at(1))
        .expect("takes it back");
    r.write_call("a", event_id(), 5).await;
    r.settle_call_lines("a").await;
    assert_eq!(r.counted_output("a").await, 47);

    // Read again from its file's start, as after someone asked for it back, no call counts twice.
    r.write_call("a", before, 42).await;
    r.settle_call_lines("a").await;
    assert_eq!(r.counted_output("a").await, 47);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn dropped_usage_that_a_restored_backup_brings_back_is_dropped_again() {
    let r = Replaying::new("deletions-dropped").await;
    let harness = events_harness(1);
    let (_, deletions) = following();
    r.insert(&["a:1:x"]).await;
    r.normalize(&harness).await;
    r.write_call("a", event_id(), 42).await;
    let purging = runner(&harness).with_deletions(&deletions);
    r.ask_purge(&deletions, "a", false).await;
    r.replay(&purging).await;
    assert_eq!(r.counted_output("a").await, 42);

    // The stores as a backup from before the usage was dropped holds them, and the list, which no
    // backup replaces.
    let (list, newer) = following();
    list.add(deleted("a", false)).expect("lists");
    newer.sweep(&r.stores, r.tenant_id()).await.expect("sweeps");
    assert_eq!(r.pending_purges().await, 1);
    assert_eq!(
        r.ask_purge(&newer, "a", true).await,
        StatusCode::ACCEPTED,
        "as long as any of it counts"
    );
    r.replay(&runner(&harness).with_deletions(&newer)).await;
    assert_eq!(r.counted_output("a").await, 0);
    newer.sweep(&r.stores, r.tenant_id()).await.expect("sweeps");
    assert_eq!(r.pending_purges().await, 0);
    assert_eq!(r.ask_purge(&newer, "a", true).await, StatusCode::NOT_FOUND);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_lost_list_is_filled_with_the_usage_each_deletion_kept() {
    let r = Replaying::new("deletions-lost").await;
    let harness = events_harness(1);
    let (_, lost) = following();
    r.insert(&["kept:1:x", "dropped:1:y"]).await;
    r.normalize(&harness).await;
    for (native, drop_usage) in [("kept", false), ("dropped", true)] {
        r.write_call(native, event_id(), 7).await;
        r.ask_purge(&lost, native, drop_usage).await;
    }
    r.replay(&runner(&harness).with_deletions(&lost)).await;

    let (list, deletions) = following();
    deletions
        .seed(&r.stores, r.tenant_id())
        .await
        .expect("fills the list");
    for (native, keeps_usage) in [("kept", true), ("dropped", false)] {
        let listed = list.listed().get(EventsHarness::session(native)).cloned();
        assert_eq!(
            listed.map(|deleted| deleted.keeps_usage),
            Some(keeps_usage),
            "{native}"
        );
    }
}

// A connector's record can hold a session's text too, as T3 Code's thread title, and name several
// sessions.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_connectors_records_go_with_the_last_session_they_name() {
    let r = Replaying::new("deletions-connector").await;
    let harness = events_harness(1);
    let (_, deletions) = following();
    let (gone, kept) = (planted(), planted());
    r.insert(&["a:1:x", "b:1:z"]).await;
    r.insert_on(
        &EventsConnector::stream(),
        &[
            (r.tenant, &*format!("a:9:{gone}")),
            (r.tenant, &*format!("b:9:{kept}")),
        ],
    )
    .await;
    r.normalize_following(&harness, &deletions).await;
    // Read again, so its row names one of the two copies alone.
    r.insert_on(
        &EventsConnector::stream(),
        &[(r.tenant, &*format!("a:9:{gone}"))],
    )
    .await;
    assert_eq!(
        r.ask_purge(&deletions, "a", false).await,
        StatusCode::ACCEPTED
    );
    let purging = Runner::new(
        &[Arc::clone(&harness)],
        &[Box::new(EventsConnector::new(1))],
        &replay_config(),
    )
    .with_deletions(&deletions);
    r.replay(&purging).await;
    assert_eq!(r.tables_holding(&gone).await, Vec::<String>::new());
    assert_eq!(
        r.titles("b").await,
        [format!("v1:{kept}"), "v1:z".to_owned()]
    );
    assert!(
        r.tables_holding(&kept)
            .await
            .contains(&"raw_otel_logs".to_owned())
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_sessions_a_backup_brings_back_go_a_batch_at_a_time() {
    let r = Replaying::new("deletions-batches").await;
    let harness = events_harness(1);
    let (list, deletions) = following();
    let natives: Vec<String> = (0..=BATCH_SESSIONS).map(|n| format!("s{n}")).collect();
    let records: Vec<String> = natives
        .iter()
        .map(|native| format!("{native}:1:x"))
        .collect();
    r.insert(&records.iter().map(String::as_str).collect::<Vec<_>>())
        .await;
    r.normalize(&harness).await;
    for native in &natives {
        list.add(deleted(native, true)).expect("lists");
    }
    for (progress, pending) in [
        (Progress::Behind(Duration::from_mins(1)), BATCH_SESSIONS),
        (Progress::Idle, BATCH_SESSIONS + 1),
    ] {
        let swept = deletions
            .sweep(&r.stores, r.tenant_id())
            .await
            .expect("sweeps");
        assert_eq!((swept, r.pending_purges().await), (progress, pending));
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_start_waits_until_the_sessions_a_backup_brought_back_are_gone() {
    let r = Replaying::new("deletions-start").await;
    let harness = events_harness(1);
    let (list, deletions) = following();
    r.insert(&["a:1:x", "b:1:y", "kept:1:z"]).await;
    r.normalize(&harness).await;
    for native in ["a", "b"] {
        list.add(deleted(native, true)).expect("lists");
    }
    let purging = runner(&harness).with_deletions(&deletions);
    let running = async {
        loop {
            purging.pass(&r.stores).await.expect("passes");
        }
    };
    tokio::select! {
        () = running => {}
        cleared = deletions.clear_returned(&r.stores, r.tenant_id()) => cleared.expect("clears"),
    }
    for (native, titles) in [("a", vec![]), ("b", vec![]), ("kept", vec!["v1:z"])] {
        assert_eq!(r.titles(native).await, titles, "{native}");
    }

    // One whose purge fails doesn't hold up the start.
    r.insert(&["a:2:again"]).await;
    r.normalize(&harness).await;
    deletions
        .sweep(&r.stores, r.tenant_id())
        .await
        .expect("sweeps");
    execute_as_owner(
        &r.stores.postgres,
        "UPDATE replays SET stall_kind = 'failing', stalled_since = now(), \
           stall_reason = 'a synthetic failure' WHERE ended_at IS NULL",
    )
    .await;
    deletions
        .clear_returned(&r.stores, r.tenant_id())
        .await
        .expect("goes on");
    assert_eq!(r.pending_purges().await, 1);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_a_backup_brings_back_is_kept_once_it_has_gone_on_unless_a_person_deleted_it() {
    let r = Replaying::new("deletions-back").await;
    let harness = events_harness(1);
    let (list, deletions) = following();
    r.insert(&["a:1:x"]).await;
    r.normalize(&harness).await;
    list.add(DeletedSession {
        cause: DeletionCause::Expired,
        ..deleted("a", true)
    })
    .expect("lists");
    deletions
        .sweep(&r.stores, r.tenant_id())
        .await
        .expect("sweeps");
    let after = link::now() + TimeDelta::hours(1);
    r.insert_from(Path::new(""), "a:2:y", after).await;
    r.normalize(&harness).await;
    let purging = runner(&harness).with_deletions(&deletions);
    r.replay(&purging).await;
    assert_eq!(r.titles("a").await, ["v1:x", "v1:y"]);
    assert!(list.listed().is_empty(), "it is in use again");

    // One a person deleted goes, whoever queued its purge.
    list.add(deleted("a", true)).expect("lists");
    r.stores
        .postgres
        .start_session_purge(
            r.tenant_id(),
            &EventsHarness::kind(),
            EventsHarness::session("a"),
            "expiry",
        )
        .await
        .expect("starts the purge");
    r.replay(&purging).await;
    assert_eq!(r.titles("a").await, Vec::<String>::new());
    assert!(!list.listed().is_empty());
}

// Claude Code's running total of a session holds its subagents' calls, and goes on doing so after
// they are deleted and after the session itself is.
#[tokio::test]
#[ignore = "needs the services"]
async fn what_a_running_total_holds_past_the_listed_calls_stays_the_same_through_deletions() {
    // The agents of a Workflow run are named by no tool call, and go before the session that ran it.
    for is_named in [true, false] {
        let r = Replaying::new("deletions-total").await;
        let harness = events_harness(1);
        let (list, deletions) = following();
        r.insert(&["sub:1:x", "root:1:y"]).await;
        r.normalize(&harness).await;
        r.write_own_call("root", 100, 10).await;
        r.write_call("sub", event_id(), 70).await;
        r.write_subagent("sub", "root", is_named).await;
        r.write_total("root", 200, 100).await;
        r.settle_call_lines("sub").await;
        r.settle_call_lines("root").await;
        let counted = async || {
            [
                r.counted_output("sub").await,
                r.counted_output("root").await,
            ]
        };
        assert_eq!(counted().await, [70, 10 + 20]);

        let purging = runner(&harness).with_deletions(&deletions);
        let delete = async |native: &str| {
            let status = r.ask_purge(&deletions, native, false).await;
            assert_eq!(status, StatusCode::ACCEPTED);
            r.replay(&purging).await;
        };
        delete("sub").await;
        if is_named {
            r.write_own_call("root", 300, 5).await;
            r.write_total("root", 400, 130).await;
            r.settle_call_lines("root").await;
            assert_eq!(counted().await, [70, 15 + 20], "the subagent was deleted");
        }
        delete("root").await;
        let kept = if is_named { 15 } else { 10 } + 20;
        assert_eq!(counted().await, [70, kept], "both were deleted");

        // Taken back, the session goes on from the total it had.
        list.take_back(EventsHarness::session("root"), at(1))
            .expect("takes it back");
        r.write_own_call("root", 500, 3).await;
        r.write_total("root", 600, 200).await;
        r.settle_call_lines("root").await;
        assert_eq!(counted().await, [70, kept + 3], "the session goes on");
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_pending_deletion_hides_a_ranked_sessions_text_and_folder() {
    let database = DedicatedDatabase::new("deletions-cost-text");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    let client = client_on(&database);
    write_ranked_sessions(&app, &client, tenant).await;
    let [session, untitled, message] = [23, 24, 37].map(|id| id_literal_for(tenant, id));
    let row = format!("'{tenant}', {message}, '2026-11-01 10:15:00', 'codex.rollout', {untitled}");
    for insert in [
        format!(
            "INSERT INTO core_session_fact (tenant_id, session_id, root_session_id, harness, \
             start, title, cwd, turn_count) VALUES ('{tenant}', {session}, {session}, 'codex', \
             '2026-11-01 10:10:00', 'example title', '/example/project', 7)"
        ),
        format!(
            "INSERT INTO core_message (tenant_id, event_id, ts, stream, session_id, role, \
             is_injected) VALUES ({row}, 'user', false)"
        ),
        format!(
            "INSERT INTO core_content_messages (tenant_id, event_id, ts, stream, session_id, \
             blocks, text) VALUES ({row}, '[]', 'example prompt')"
        ),
    ] {
        client.query(&insert).execute().await.expect("inserts");
    }
    count_calls(&app, &client, tenant).await;
    let [named, unnamed] = [23, 24].map(|id| hex_id_for(tenant, id));
    let (list, deletions) = following();
    let mut app = Arc::into_inner(app).expect("the only reference");
    app.deletions = deletions;
    let app = Arc::new(app);
    for visible in [true, false] {
        if !visible {
            for id in [&named, &unnamed] {
                list.add(DeletedSession {
                    session_id: id.parse().expect("a valid id"),
                    ..deleted("a", true)
                })
                .expect("lists");
            }
        }
        for tree in ["", "&tree=true"] {
            let path = format!(
                "/api/v0/usage/sessions?from=2026-11-01T00:00:00Z&to=2026-11-02T00:00:00Z{tree}"
            );
            let (status, _, page) = send(&app, "GET", &path, None).await;
            assert_eq!(status, StatusCode::OK, "{page}");
            let items = page["items"].as_array().expect("a list");
            let ranked = |id: &str| {
                items
                    .iter()
                    .find(|item| item["session_id"] == id)
                    .expect("ranked")
            };
            let item = ranked(&named);
            assert_eq!(item["title"].is_string(), visible, "{item}");
            assert_eq!(item["cwd"].is_string(), visible, "{item}");
            assert_eq!(item["turn_count"], if visible { 7 } else { 0 });
            assert_eq!(item["token_count"], 1_000_000);
            assert_eq!(
                ranked(&unnamed)["first_prompt"].is_string(),
                visible,
                "{page}"
            );
        }
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_costliest_sessions_say_which_one_was_deleted() {
    let database = DedicatedDatabase::new("deletions-costliest");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    write_ranked_sessions(&app, &client_on(&database), tenant).await;
    count_calls(&app, &client_on(&database), tenant).await;
    let (list, deletions) = following();
    let gone = hex_id_for(tenant, 23);
    list.add(DeletedSession {
        session_id: gone.parse().expect("a valid id"),
        ..deleted("a", true)
    })
    .expect("lists");
    let mut app = Arc::into_inner(app).expect("the only reference");
    app.deletions = deletions;
    let app = Arc::new(app);
    for tree in ["", "&tree=true"] {
        let path = format!(
            "/api/v0/usage/sessions?from=2026-11-01T00:00:00Z&to=2026-11-02T00:00:00Z{tree}"
        );
        let (status, _, page) = send(&app, "GET", &path, None).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        let items = page["items"].as_array().expect("a list");
        assert!(items.len() > 1, "{page}");
        for item in items {
            assert_eq!(
                item["is_deleted"],
                item["session_id"] == gone.as_str(),
                "{item}"
            );
        }
    }
}
