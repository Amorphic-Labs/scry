//! The live pass and a fresh load must assemble the same holders.

use super::*;
use crate::counter::Inputs;

const RANGE: &str = "/api/v0/usage/total?from=2026-01-01T00:00:00Z&to=2026-01-03T00:00:00Z";

#[tokio::test]
#[ignore = "needs the services"]
async fn a_count_survives_reversed_arrival_restart_replay_and_a_price_edit() {
    let tenant = site_tenant();
    let harness: Arc<dyn Harness> = Arc::new(scry_harness_claude_code::ClaudeCode::default());
    let stream = "claude-code.transcript".parse().expect("a stream");
    let mut reference: Option<Arc<crate::counter::Counted>> = None;
    for order in [["original", "fork"], ["fork", "original"]] {
        let mut r = Replaying::new("counted").await;
        scry_store::test_util::add_tenant(&r.stores.postgres, tenant).await;
        r.tenant = *tenant.as_uuid();
        let mut app = app_on(Arc::clone(&r.stores), tenant);
        let mut inputs = Inputs::default();
        assert_eq!(
            send(&app, "GET", RANGE, None).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        let mut previous = inputs.tick(&app, tenant).await;
        assert_eq!(
            previous.number,
            inputs.tick(&app, tenant).await.number,
            "an idle tick"
        );
        for name in order {
            let reply = copies::reply(name, (name == "fork").then_some("original"));
            r.insert_on(&stream, &[(r.tenant, &reply)]).await;
            let scans: Vec<_> = Scan::for_harness(&harness, &r.live, blocks(8))
                .into_iter()
                .map(|scan| scan.with_counters(&app.counters))
                .collect();
            r.run_scans(
                &scans,
                &ExtId::from(&harness.def().kind),
                &harness.storage_normalizers(),
            )
            .await;
            let current = inputs.tick(&app, tenant).await;
            assert!(current.number > previous.number);
            let pinned = format!("{RANGE}&table={}", previous.number);
            assert_eq!(send(&app, "GET", &pinned, None).await.0, StatusCode::OK);
            check_rankings(&app, current.number).await;
            // Drop the in-memory lists in the middle of the import.
            app = app_on(Arc::clone(&r.stores), tenant);
            inputs = Inputs::default();
            previous = inputs.tick(&app, tenant).await;
            assert!(previous.number > current.number);
            assert_eq!(previous.table, current.table);
            assert_gone(&app, &pinned).await;
            assert_gone(&app, &pinned.replace("total?", "sessions?")).await;
            assert_gone(&app, &pinned.replace("total?", "work?group_by=repository&")).await;
        }
        if let Some(first) = &reference {
            assert_eq!(previous.table, first.table);
        }
        let answer = filtered_total(&app).await;

        let id = SessionId::derive(
            Owner::Harness(&harness.def().kind),
            &[&"original".parse().expect("session")],
        );
        assert_eq!(previous.table.calls(id).len(), 1);
        // Simulate a reader that also emitted an extra request for this record. A replay
        // that only joined the corrected reading would leave that second request in place.
        client_on(&r.database)
            .query(
                "INSERT INTO core_call_copy SELECT * REPLACE (MD5('old') AS event_id, \
                MD5('old') AS source_id, MD5('old') AS call_id) FROM core_call_copy \
                WHERE session_id = unhex({id:String}) AND kind = 'request'",
            )
            .param("id", id.to_string())
            .execute()
            .await
            .expect("adds the old reading");
        inputs = Inputs::default();
        let extra = inputs.tick(&app, tenant).await;
        assert_eq!(extra.table.calls(id).len(), 2);
        r.stores
            .postgres
            .start_replay(&ReplayTrigger::Session {
                tenant_id: tenant,
                harness: harness.def().kind.clone(),
                session_id: id,
            })
            .await
            .expect("queues replay");
        r.replay(&runner(&harness).with_counters(&app.counters))
            .await;
        let replayed = inputs.tick(&app, tenant).await;
        assert!(replayed.number > extra.number);
        assert_eq!(replayed.table, previous.table);
        reference = Some(previous);

        let price = r#"{"model":"claude-opus-5-5","bucket":"output","speed":"standard","service_tier":"","region":"","prompt_tier":"base","effective_from":null,"nano_usd_per_mtok":123}"#;
        assert_eq!(
            send(&app, "POST", "/api/v0/prices", Some(price)).await.0,
            StatusCode::CREATED
        );
        let edited = inputs.tick(&app, tenant).await;
        assert!(edited.number > replayed.number);
        let (_, _, latest) = send(&app, "GET", RANGE, None).await;
        assert_eq!(latest["total"]["cost_usd"], "0.000032000000615");
        let pinned = format!("{RANGE}&table={}", replayed.number);
        assert_eq!(
            send(&app, "GET", &pinned, None).await.2["total"],
            answer["total"]
        );
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn unread_follows_the_tenants_cursor_and_a_new_call_batch_replaces_unknown_facts() {
    let tenant = site_tenant();
    let mut r = Replaying::new("pending-calls").await;
    scry_store::test_util::add_tenant(&r.stores.postgres, tenant).await;
    r.tenant = *tenant.as_uuid();
    let harness: Arc<dyn Harness> = Arc::new(scry_harness_claude_code::ClaudeCode::default());
    let mut app = app_on(Arc::clone(&r.stores), tenant);
    let scan = Scan::for_harness(&harness, &r.live, blocks(8))
        .into_iter()
        .find(|scan| scan.key() == &logs_scan(&harness))
        .expect("a log scan")
        .with_counters(&app.counters);
    let state = Arc::get_mut(&mut app).expect("only this reader");
    state.running = vec![scan.key().clone()].into();
    state.normalizer_inputs = scan.normalizer_inputs().collect();
    let mut inputs = Inputs::default();
    inputs.tick(&app, tenant).await;
    let peer = app_on(Arc::clone(&r.stores), tenant);
    let mut peer_inputs = Inputs::default();
    peer_inputs.tick(&peer, tenant).await;
    let stream = "claude-code.transcript".parse().expect("a stream");
    let text = copies::reply("original", None);
    r.insert_on(&stream, &[(r.tenant, &text), (Uuid::from_u128(9), &text)])
        .await;
    let (_, _, waiting) = send(&app, "GET", RANGE, None).await;
    assert_eq!(waiting["unread"]["raw_records"], 1, "{waiting}");
    assert_eq!(
        scan.pass(&r.stores, &r.heads).await.expect("passes"),
        Progress::Advanced
    );
    let (_, _, stored) = send(&app, "GET", RANGE, None).await;
    assert_eq!(stored["unread"]["raw_records"], 0);
    assert_eq!(stored["unread"]["pending"], true);
    let before = inputs.tick(&app, tenant).await;
    let (_, _, delayed) = send(&peer, "GET", RANGE, None).await;
    assert_eq!(delayed["unread"]["pending"], true, "{delayed}");
    assert_eq!(peer_inputs.tick(&peer, tenant).await.table, before.table);
    let id = before.table.sessions().next().expect("the original");
    assert_eq!(
        before.table.calls(id)[0].cell.class,
        scry_count::ClassId::default()
    );
    let consumer = Arc::new(LinkConsumer::call_lines().with_counters(&app.counters));
    settle_sessions(&r.stores, &consumer, tenant, &[id])
        .await
        .expect("stores the batch");
    let after = inputs.tick(&app, tenant).await;
    assert_eq!(peer_inputs.tick(&peer, tenant).await.table, after.table);
    assert!(after.number > before.number);
    let class = after.table.calls(id)[0].cell.class;
    assert!(after.classes.contains_key(&class));
    let kind = &after.classes[&class].billing_kind;
    let selected = format!("{RANGE}&filter=billing_kind:{kind}");
    let (_, _, current) = send(&app, "GET", &selected, None).await;
    assert_eq!(current["total"]["calls"], 1, "{current}");
    let pinned = format!(
        "{RANGE}&table={}&filter=billing_kind:unknown",
        before.number
    );
    let (_, _, old) = send(&app, "GET", &pinned, None).await;
    assert_eq!(old["total"]["calls"], 1, "{old}");
    assert_eq!(old["unread"]["pending"], true);
    assert_eq!(
        before.table.calls(id)[0].cell.class,
        scry_count::ClassId::default()
    );
    assert_eq!(
        after.table,
        Inputs::default()
            .tick(&app_on(Arc::clone(&r.stores), tenant), tenant)
            .await
            .table
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_load_waits_for_a_swap_and_follows_a_scan_before_tenant_discovery() {
    let tenant = site_tenant();
    let mut r = Replaying::new("usage-discovery").await;
    scry_store::test_util::add_tenant(&r.stores.postgres, tenant).await;
    r.tenant = *tenant.as_uuid();
    let app = app_on(Arc::clone(&r.stores), tenant);
    let mut inputs = Inputs::default();
    let old = {
        let swapping = r
            .stores
            .postgres
            .exclude_monitor_runs()
            .await
            .expect("swap");
        let first = inputs.tick(&app, tenant);
        tokio::pin!(first);
        tokio::select! {
            _ = &mut first => panic!("read while a swap could split the copies from their facts"),
            () = scry_store::test_util::wait_for_blocked_advisory_lock(&r.stores.postgres) => (),
        }
        swapping.release().await.expect("swap finished");
        first.await
    };
    let harness: Arc<dyn Harness> = Arc::new(scry_harness_claude_code::ClaudeCode::default());
    let stream = "claude-code.transcript".parse().expect("a stream");
    r.insert_on(&stream, &[(r.tenant, &copies::reply("original", None))])
        .await;
    let scan = Scan::for_harness(&harness, &r.live, blocks(8))
        .into_iter()
        .find(|scan| scan.key() == &logs_scan(&harness))
        .expect("a log scan")
        .with_counters(&crate::counter::Counters::new(Vec::new()));
    assert_eq!(
        scan.pass(&r.stores, &r.heads).await.expect("pass"),
        Progress::Advanced
    );
    assert_eq!(
        send(&app, "GET", RANGE, None).await.2["unread"]["pending"],
        true
    );
    let fresh = inputs.tick(&app, tenant).await;
    assert!(fresh.number > old.number);
    assert_eq!(send(&app, "GET", RANGE, None).await.2["total"]["calls"], 1);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn daily_usage_obeys_calendar_limits_and_local_clock_changes() {
    let tenant = site_tenant();
    let r = Replaying::new("usage-days").await;
    scry_store::test_util::add_tenant(&r.stores.postgres, tenant).await;
    let app = app_on(Arc::clone(&r.stores), tenant);
    Inputs::default().tick(&app, tenant).await;
    for (from, to) in [("2020-01-01", "2025-06-23"), ("1800-01-01", "1800-01-02")] {
        let path = format!("/api/v0/usage/total?from={from}T00:00:00Z&to={to}T00:00:00Z&bucket=1d");
        assert_eq!(
            send(&app, "GET", &path, None).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    let zone = app
        .time_zones
        .get("America/Los_Angeles")
        .expect("configured zone");
    for (start, hours) in [
        ("2026-03-08T00:00:00-08:00", 23),
        ("2026-11-01T00:00:00-07:00", 25),
    ] {
        let first = start
            .parse::<chrono::DateTime<chrono::Utc>>()
            .expect("instant");
        let range = scry_query::TimeRange::new(
            first - chrono::TimeDelta::seconds(1),
            first + chrono::TimeDelta::hours(hours) + chrono::TimeDelta::seconds(1),
        )
        .expect("a day and two seconds");
        let days = r
            .stores
            .clickhouse
            .quarter_dates(range, &zone)
            .await
            .expect("calendar");
        assert_eq!(
            days.len(),
            usize::try_from(hours * 4 + 2).expect("positive")
        );
        assert_ne!(days[0], days[1]);
        assert!(days[1..days.len() - 1].iter().all(|day| *day == days[1]));
        assert_ne!(days[days.len() - 1], days[1]);
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn in_flight_reads_lose_their_numbers_during_deletion() {
    use scry_store::test_util::{HeldTable, wait_for_blocked_table_lock};

    let tenant = site_tenant();
    let r = Replaying::new("revoked-reads").await;
    scry_store::test_util::add_tenant(&r.stores.postgres, tenant).await;
    let app = app_on(Arc::clone(&r.stores), tenant);
    let count = Inputs::default().tick(&app, tenant).await;
    let counter = app.counters.get(tenant).expect("one tenant");
    let locked = HeldTable::take(&r.stores.postgres, "replays").await;
    let mut reads = tokio::task::JoinSet::new();
    for _ in 0..32 {
        let reader = Arc::clone(&app);
        let path = format!("{RANGE}&table={}", count.number);
        reads.spawn(async move { send(&reader, "GET", &path, None).await.0 });
    }
    wait_for_blocked_table_lock(&r.stores.postgres).await;
    counter.invalidate().await;
    locked.commit().await;
    let mut gone = 0;
    while let Some(read) = reads.join_next().await {
        match read.expect("read completes") {
            StatusCode::GONE => gone += 1,
            StatusCode::SERVICE_UNAVAILABLE => (),
            status => panic!("revoked read returned {status}"),
        }
    }
    assert!(gone > 0);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_count_revoked_while_encoding_is_never_sent() {
    use crate::counter::{Counter, UsageRead};
    use axum::response::IntoResponse as _;

    struct Revoke(Arc<Counter>);
    impl serde::Serialize for Revoke {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            // This also fails if encoding runs on an async worker.
            tokio::runtime::Handle::current().block_on(self.0.invalidate());
            serializer.serialize_str("revoked")
        }
    }

    let tenant = site_tenant();
    let r = Replaying::new("revoked-encoding").await;
    scry_store::test_util::add_tenant(&r.stores.postgres, tenant).await;
    let app = app_on(Arc::clone(&r.stores), tenant);
    let count = Inputs::default().tick(&app, tenant).await;
    let (_, read) = UsageRead::start(&app, tenant, Some(count.number)).expect("live");
    let body = Revoke(app.counters.get(tenant).expect("tenant"));
    let error = crate::metrics::counted::json(&app, Some(read), body)
        .await
        .expect_err("revoked during encoding");
    assert_eq!(error.into_response().status(), StatusCode::GONE);
}

// Both before and after the original arrives the request has exactly one owner.
async fn check_rankings(app: &Arc<App>, number: u64) {
    for path in [
        "sessions?",
        "sessions?tree=true&",
        "work?group_by=repository&",
    ] {
        let url = format!("{}&table={number}", RANGE.replace("total?", path));
        let (status, _, page) = send(app, "GET", &url, None).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_eq!(page["items"].as_array().expect("rows").len(), 1);
        let costs = &page["items"][0]["cost_usd"];
        assert_eq!(costs, &page["total_usd"]);
        assert!(
            costs
                .as_object()
                .expect("billing kinds")
                .values()
                .any(|v| v == "0.000132000000000")
        );
    }
}

async fn assert_gone(app: &Arc<App>, pinned: &str) {
    let (status, _, gone) = send(app, "GET", pinned, None).await;
    assert_eq!(status, StatusCode::GONE);
    assert_eq!(gone["type"], "/problems/table-gone");
    assert!(
        gone["detail"]
            .as_str()
            .expect("recovery instructions")
            .contains("without `table`")
    );
}

async fn filtered_total(app: &Arc<App>) -> serde_json::Value {
    let path = format!(
        "{RANGE}&filter=harness:claude-code&filter=model:claude-opus-5-5&filter=model:other&time_zone=America%2FLos_Angeles"
    );
    let (status, _, answer) = send(app, "GET", &path, None).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["total"]["calls"], 1);
    assert_eq!(answer["total"]["input_uncached"], 8);
    assert_eq!(answer["total"]["output"], 5);
    assert_eq!(answer["total"]["cost_usd"], "0.000132000000000");
    assert_eq!(answer["days"][0]["day"], "2026-01-01");
    assert_eq!(answer["days"][0]["total"], answer["total"]);
    let (_, _, excluded) = send(app, "GET", &format!("{RANGE}&filter=harness:codex"), None).await;
    assert_eq!(excluded["total"]["calls"], 0);
    answer
}
