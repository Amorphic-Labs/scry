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

fn session(name: &str) -> SessionId {
    SessionId::derive(
        Owner::Harness(&HarnessKind::ClaudeCode),
        &[&name.parse().expect("a valid session")],
    )
}

async fn history(lines: &[Value], ids: &[SessionId]) -> (Replaying, Arc<dyn Harness>, Arc<App>) {
    let mut r = Replaying::new("fork-facts").await;
    let tenant = site_tenant();
    scry_store::test_util::add_tenant(&r.stores.postgres, tenant).await;
    r.tenant = *tenant.as_uuid();
    seed_prices(&r.stores, tenant).await.expect("seeds prices");
    r.stores
        .clickhouse
        .reload_price_dictionaries()
        .await
        .expect("loads prices");
    let harness: Arc<dyn Harness> = Arc::new(scry_harness_claude_code::ClaudeCode::default());
    let stream = "claude-code.transcript".parse().expect("a stream");
    let lines: Vec<_> = lines.iter().map(Value::to_string).collect();
    r.insert_on(
        &stream,
        &lines
            .iter()
            .map(|line| (r.tenant, line.as_str()))
            .collect::<Vec<_>>(),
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
    settle_sessions(&r.stores, &root, tenant, ids)
        .await
        .expect("links the sessions");
    // Each root batch queues call lines, which must settle before the facts.
    settle_facts_after_inputs(&r.stores, std::slice::from_ref(&harness), &[]).await;
    let api = purge::app(&r, &[&harness]);
    (r, harness, api)
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_next_day_fork_keeps_its_own_duration_and_survives_purging_the_original() {
    let original = session("original");
    let fork = session("fork");
    let start = "2026-01-02T18:00:00Z";
    let fork_start = "2026-01-03T14:00:00Z";
    let mut copy = prompt("fork", "copy", start);
    copy["forkedFrom"] = json!({ "sessionId": "original", "messageUuid": "first" });
    let lines = [
        copy,
        json!({"type":"user", "sessionId":"fork", "uuid":"untimed", "message":{"role":"user","content":"No time"}}),
        prompt("fork", "third", fork_start),
        prompt("fork", "fourth", "2026-01-03T14:00:09Z"),
        prompt("original", "first", start),
        prompt("original", "second", "2026-01-02T18:00:21Z"),
        json!({"type":"custom-title","sessionId":"original","customTitle":"Check the CSV export"}),
    ];
    let (r, harness, api) = history(&lines, &[original, fork]).await;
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

    let expired = r
        .stores
        .clickhouse
        .read_expired_sessions(
            site_tenant(),
            "2026-01-03T00:00:00Z".parse().unwrap(),
            SESSION_INDEX_VERSION,
        )
        .await
        .expect("lists expired sessions");
    assert_eq!(
        expired.iter().map(|s| s.session_id).collect::<Vec<_>>(),
        [original]
    );
    let detail = async || {
        let path = format!("/api/v0/sessions/{fork}?include_tree=true");
        let (status, _, body) = send(&api, "GET", &path, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    };
    assert_eq!(
        detail().await["fork_parent"]["title"],
        "Check the CSV export"
    );

    let body = json!({ "session_id": original, "drop_usage": true }).to_string();
    let (status, _, purge) = send(&api, "POST", "/api/v0/purges/sessions", Some(&body)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{purge}");
    assert!(!detail().await.to_string().contains("Check the CSV export"));
    r.replay(&runner(&harness)).await;
    assert_eq!(detail().await["fork_parent"], Value::Null);
    let after = listed(&api).await;
    assert_eq!(after["session_count"], 1);
    assert_eq!(after["items"][0]["session"]["id"], fork.to_string());
    assert_eq!(after["items"][0]["tree"]["duration_ms"], 9_000);
}

fn answer(holder: &str, request: &str, second: u8) -> Value {
    let mut line: Value = serde_json::from_str(&copies::reply(holder, None)).unwrap();
    line["timestamp"] = json!(format!("2026-01-02T03:04:{second:02}Z"));
    line["uuid"] = json!(request);
    line["requestId"] = json!(request);
    line["message"]["id"] = json!(request);
    line
}

fn copied(mut answer: Value, holder: &str) -> Value {
    answer["forkedFrom"] = json!({"sessionId": answer["sessionId"], "messageUuid": answer["uuid"]});
    answer["sessionId"] = json!(holder);
    answer
}

#[tokio::test]
#[ignore = "needs the services"]
async fn splitting_forks_preserves_calls_tokens_and_cost() {
    let ids = ["original", "worker", "fork", "next", "orphan", "resumed"].map(session);
    let worker = |request, second| {
        let mut line = answer("original", request, second);
        line["agentId"] = json!("worker");
        line["isSidechain"] = json!(true);
        line
    };
    let lines = [
        answer("original", "one", 1),
        worker("two", 2),
        copied(answer("original", "one", 1), "fork"),
        answer("fork", "three", 3),
        worker("four", 4),
        copied(answer("fork", "three", 3), "next"),
        answer("next", "five", 5),
        copied(prompt("gone", "old", "2026-01-02T03:04:01Z"), "orphan"),
        answer("orphan", "six", 6),
        answer("resumed", "seven", 7),
        answer("resumed", "eight", 50),
    ];
    let (r, harness, api) = history(&lines, &ids).await;
    let tenant = site_tenant();
    let count = crate::counter::Inputs::default().tick(&api, tenant).await;
    let mut total = scry_count::Sum::default();
    for (id, expected) in ids.into_iter().zip([1, 2, 1, 1, 1, 2]) {
        let calls = count.table.calls(id);
        assert_eq!(calls.len(), expected, "{id}");
        for call in calls {
            total += call.sum;
        }
    }
    assert_eq!(total.calls, 8);
    assert_eq!(total.tokens, [64, 0, 0, 0, 40, 0]);
    assert_eq!(total.unpriced, 0);
    let page = listed(&api).await;
    let mut sums = [0_u64; 4];
    for item in page["items"].as_array().unwrap() {
        let tree = &item["tree"];
        sums[0] += tree["llm_call_count"].as_u64().unwrap();
        sums[1] += tree["tokens"]["input_uncached"].as_u64().unwrap();
        sums[2] += tree["tokens"]["output"].as_u64().unwrap();
        sums[3] += tree["cost_estimated_nano_usd"]
            .as_object()
            .unwrap()
            .values()
            .map(|n| n.as_u64().unwrap())
            .sum::<u64>();
    }
    assert_eq!(&sums[..3], &[8, 64, 40]);
    assert_eq!(sums[3], 1_056_000);
    assert_eq!(u128::from(sums[3]), total.cost.nano_usd());

    let body = json!({ "session_id": session("fork"), "drop_usage": true }).to_string();
    let (status, _, purge) = send(&api, "POST", "/api/v0/purges/sessions", Some(&body)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{purge}");
    r.replay(&runner(&harness)).await;
    let after = listed(&api).await;
    let rows = after["items"].as_array().unwrap();
    assert!(
        rows.iter()
            .any(|item| item["session"]["id"] == ids[0].to_string()
                && item["tree"]["llm_call_count"] == 3)
    );
    assert!(
        rows.iter()
            .any(|item| item["session"]["id"] == ids[3].to_string())
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn startup_separates_forks_before_the_old_root_links_are_replaced() {
    let r = Replaying::new("fork-startup").await;
    let client = client_on(&r.database);
    // A full statement of old facts. Session 2's clock jumps back after its first new message.
    for sql in [
        "INSERT INTO core_session (tenant_id, event_id, ts, harness, stream, parent_session_id, relation) \
         SELECT {tenant:UUID}, MD5(toString(number)), '2026-01-02 03:00:00', 'claude-code', \
            'claude-code.transcript', if(number IN (2,3), MD5('1'), NULL), \
            if(number IN (2,3), 'fork', NULL) FROM numbers(1,400)",
        "INSERT INTO core_message (tenant_id, event_id, ts, session_id, stream, source_offset) \
         SELECT {tenant:UUID}, MD5(toString(number)), \
            if(number = 1, '2026-01-03 04:00:00', '2026-01-03 03:00:00'), \
            MD5('2'), 'claude-code.transcript', number FROM numbers(1,2)",
        "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, kind, child_event_id, parent_event_id) \
         SELECT tenant_id, 'claude-code.root_session', 1, event_id, 1, \
            arrayJoin(['batch','root_session']), event_id, parent_session_id FROM core_session WHERE relation = 'fork'",
        "INSERT INTO core_session_fact (tenant_id, session_id, linker_version, generation, root_session_id, start) \
         SELECT tenant_id, event_id, 10, 2, coalesce(parent_session_id,event_id), ts FROM core_session",
        "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, kind) \
         SELECT tenant_id, 'core.session_facts', 10, event_id, 2, 'batch' FROM core_session",
    ] {
        client
            .query(sql)
            .param("tenant", r.tenant.to_string())
            .execute()
            .await
            .expect("seeds old sessions");
    }
    let facts = Arc::new(LinkConsumer::session_facts());
    let running: Vec<_> = LinkCursor::for_consumer(&facts)
        .map(|c| c.key().clone())
        .collect();
    link::prepare(&r.stores, &[facts], &running)
        .await
        .expect("upgrades");
    let upgraded = client
        .query(
            "SELECT count(), countIf(root_session_id = session_id), \
         countIf(session_id = MD5('2') AND start = '2026-01-03 04:00:00'), \
         countIf(session_id = MD5('3') AND start = '2026-01-02 03:00:00') \
         FROM core_session_fact FINAL WHERE linker_version = {version:UInt32}",
        )
        .param("version", scry_schema::SESSION_FACTS_VERSION)
        .fetch_one::<(u64, u64, u64, u64)>()
        .await
        .expect("reads the new facts");
    assert_eq!(upgraded, (400, 400, 1, 1));
}
