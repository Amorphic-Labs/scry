//! A fork's history names its original without extending the original's tree.

use serde_json::{Value, json};

use super::*;

fn prompt(session: &str, id: &str, timestamp: &str) -> Value {
    json!({
        "type": "user", "sessionId": session, "uuid": id, "promptId": id,
        "timestamp": timestamp, "message": { "role": "user", "content": "Check the change." }
    })
}

async fn listed(app: &Arc<App>) -> Value {
    let path = "/api/v0/sessions?from=2026-01-02T00:00:00Z&to=2026-01-04T00:00:00Z";
    let (status, _, page) = send(app, "GET", path, None).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    page
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_next_day_fork_keeps_its_own_duration_and_survives_purging_the_original() {
    let mut r = Replaying::new("fork-facts").await;
    let tenant = site_tenant();
    scry_store::test_util::add_tenant(&r.stores.postgres, tenant).await;
    r.tenant = *tenant.as_uuid();
    let harness: Arc<dyn Harness> = Arc::new(scry_harness_claude_code::ClaudeCode::default());
    let stream = "claude-code.transcript".parse().expect("a stream");
    let session = |name: &str| {
        SessionId::derive(
            Owner::Harness(&harness.def().kind),
            &[&name.parse().expect("a valid session")],
        )
    };
    let original = session("original");
    let fork = session("fork");
    let start = "2026-01-02T18:00:00Z";
    let fork_start = "2026-01-03T14:00:00Z";
    let mut copy = prompt("fork", "copy", start);
    copy["forkedFrom"] = json!({ "sessionId": "original", "messageUuid": "first" });
    let lines = [
        prompt("original", "first", start),
        prompt("original", "second", "2026-01-02T18:00:21Z"),
        copy,
        prompt("fork", "third", fork_start),
        prompt("fork", "fourth", "2026-01-03T14:00:09Z"),
    ]
    .map(|line| line.to_string());
    r.insert_on(
        &stream,
        &lines.each_ref().map(|line| (r.tenant, line.as_str())),
    )
    .await;
    r.normalize(&harness).await;

    let root = crate::link_consumers(
        std::slice::from_ref(&harness),
        &[],
        &r.live,
        &crate::counter::Counters::default(),
    )
    .into_iter()
    .find(|consumer| consumer.id().as_str() == "claude-code.root_session")
    .expect("the root linker");
    settle_sessions(&r.stores, &root, tenant, &[original, fork])
        .await
        .expect("links both sessions");
    // Each root batch queues call lines, which must settle before the facts.
    settle_facts_after_inputs(&r.stores, std::slice::from_ref(&harness), &[]).await;
    let api = purge::app(&r, &[&harness]);
    let before = listed(&api).await;
    let items = before["items"].as_array().expect("the list");
    let row = |id: SessionId| {
        items
            .iter()
            .find(|item| item["session"]["id"] == id.to_string())
            .unwrap_or_else(|| panic!("missing root {id} in {before}"))
    };
    assert_eq!(row(original)["tree"]["duration_ms"], 21_000);
    assert_eq!(items.len(), 2);
    let branch = row(fork);
    assert_eq!(branch["session"]["parent_session_id"], original.to_string());
    assert_eq!(branch["session"]["relation"], "fork");
    assert_eq!(branch["session"]["start"], fork_start);
    assert_eq!(branch["tree"]["duration_ms"], 9_000);

    let body = json!({ "session_id": original, "drop_usage": true }).to_string();
    let (status, _, purge) = send(&api, "POST", "/api/v0/purges/sessions", Some(&body)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{purge}");
    r.replay(&runner(&harness)).await;
    let after = listed(&api).await;
    assert_eq!(after["session_count"], 1);
    assert_eq!(after["items"][0]["session"]["id"], fork.to_string());
    assert_eq!(after["items"][0]["tree"]["duration_ms"], 9_000);
}
