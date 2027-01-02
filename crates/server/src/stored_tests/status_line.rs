//! What a status line shows, from the stores and the latest count.

use scry_store::test_util::HeldTable;
use serde_json::{Value, json};

use super::*;
use crate::counter::Inputs;

async fn line(app: &Arc<App>) -> Value {
    let path = "/api/v0/status-line?from=2026-01-01T01:00:00%2B01:00";
    let (status, _, body) = send(app, "GET", path, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// The day's cost, once an answer has it: one that waited too long for the stores leaves it out.
async fn cost(app: &Arc<App>) -> Value {
    loop {
        let today = line(app).await["today"].take();
        if !today.is_null() {
            return today;
        }
    }
}

/// Whether none of many answers has the day's cost.
async fn has_no_cost(app: &Arc<App>) -> bool {
    for _ in 0..50 {
        if !line(app).await["today"].is_null() {
            return false;
        }
    }
    true
}

/// Stores a fact and a step of each session with a call: one of months ago without them reads as
/// history being imported.
async fn store_facts(database: &DatabaseName, tenant: TenantId) {
    for insert in [
        "core_session_fact (tenant_id, session_id, generation, llm_call_count) \
         SELECT tenant_id, session_id, 1, 1",
        "core_session_step (tenant_id, session_id, event_id, kind) \
         SELECT tenant_id, session_id, event_id, 'llm_call'",
    ] {
        client_on(database)
            .query(&format!(
                "INSERT INTO {insert} FROM core_llm_call WHERE tenant_id = '{tenant}'"
            ))
            .execute()
            .await
            .expect("writes");
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_line_has_the_days_cost_and_quota_until_a_deletion_on_any_server() {
    let tenant = site_tenant();
    let mut r = Replaying::new("status-line").await;
    scry_store::test_util::add_tenant(&r.stores.postgres, tenant).await;
    r.tenant = *tenant.as_uuid();
    let harness: Arc<dyn Harness> = Arc::new(scry_harness_claude_code::ClaudeCode::default());
    let stream = "claude-code.transcript".parse().expect("a stream");
    r.insert_on(&stream, &[(r.tenant, &copies::reply("original", None))])
        .await;
    #[expect(
        clippy::disallowed_methods,
        reason = "the route reads the readings of the days before now"
    )]
    let hour = chrono::Utc::now().timestamp() / 3600 * 3600;
    let time = |seconds| chrono::DateTime::from_timestamp(hour + seconds, 0).expect("a time");
    let [fetched, resets] = [time(-1800), time(7200)];
    let [stored, until] = [fetched, resets].map(|at| at.format("%F %T"));
    client_on(&r.database)
        .query(&format!(
            "INSERT INTO core_quota_sample (tenant_id, event_id, ts, stream, harness, account, \
             window, used_basis_points, resets_at, fetched_at, source) VALUES ('{tenant}', \
             unhex('{:032x}'), '{stored}', 'claude-code.quota', 'claude-code', 'login', \
             'five_hour', 4150, '{until}', '{stored}', 'cached_usage')",
            1
        ))
        .execute()
        .await
        .expect("writes a reading");
    let app = app_on(Arc::clone(&r.stores), tenant);
    let scans: Vec<_> = Scan::for_harness(&harness, &r.live, blocks(8))
        .into_iter()
        .map(|scan| scan.with_counters(&app.counters))
        .collect();
    let owner = ExtId::from(&harness.def().kind);
    r.run_scans(&scans, &owner, &harness.storage_normalizers())
        .await;

    store_facts(&r.database, tenant).await;

    // No pass has found a session's state yet and nothing is counted.
    let mut first = line(&app).await;
    assert_eq!(
        (&first["waiting"], &first["today"]),
        (&Value::Null, &Value::Null)
    );
    // A slow first read goes on behind the answer.
    while first["quota"].is_null() {
        tokio::task::yield_now().await;
        first = line(&app).await;
    }
    assert_eq!(
        first["quota"],
        json!([{
            "harness": "claude-code", "account": "login", "email": null, "window": "five_hour",
            "used_percent": 41.5, "resets_at": resets, "fetched_at": fetched,
        }])
    );

    let mut inputs = Inputs::default();
    inputs.tick(&app, tenant).await;
    let today = cost(&app).await;
    let none = "0.000000000000000";
    assert_eq!(
        today,
        json!({
            "cost_usd": "0.000132000000000",
            "billing": {
                "metered": none, "overflow": none, "included": none,
                "unknown": "0.000132000000000",
            },
            "is_incomplete": false,
        })
    );

    // A slow read of the progress, here the first of a server that just started, leaves the cost.
    let slow = HeldTable::take(&r.stores.postgres, "replays").await;
    let started = app_on(Arc::clone(&r.stores), tenant);
    Inputs::default().tick(&started, tenant).await;
    let unknown = cost(&started).await;
    assert_eq!(unknown["cost_usd"], today["cost_usd"]);
    assert_eq!(unknown["is_incomplete"], true, "it may leave calls out");
    slow.commit().await;

    // A store that hangs takes the cost, which can't be checked, and nothing else.
    let held = HeldTable::take(&r.stores.postgres, "purges").await;
    let without = line(&app).await;
    assert_eq!(
        (&without["today"], &without["quota"]),
        (&Value::Null, &first["quota"])
    );
    held.commit().await;
    assert_eq!(cost(&app).await, today);

    let counter = app.counters.get(tenant).expect("one tenant");
    counter.invalidate().await;
    assert!(has_no_cost(&app).await);
    inputs.tick(&app, tenant).await;
    assert_eq!(cost(&app).await, today);

    let peer = app_on(Arc::clone(&r.stores), tenant);
    let session = SessionId::derive(
        Owner::Harness(&harness.def().kind),
        &[&"original".parse().expect("session")],
    );
    let body = json!({ "session_id": session }).to_string();
    let (status, _, purge) = send(&peer, "POST", "/api/v0/purges/sessions", Some(&body)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{purge}");
    assert!(has_no_cost(&app).await);
}
