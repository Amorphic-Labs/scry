//! The stored view is an independent reference only where every original exists.
use super::*;

#[derive(serde::Deserialize)]
struct Reference {
    id: String,
    amount: u64,
}

async fn reference(app: &App) -> Vec<Reference> {
    let range = scry_query::TimeRange::new(
        "2026-11-01T10:00:00Z".parse().expect("start"),
        "2026-11-01T10:40:00Z".parse().expect("end"),
    )
    .expect("valid range");
    let sql = CompiledQuery::<Reference>::over(
        range,
        "SELECT lower(hex(session_id)) AS id, sum(ifNull(cost_estimated_nano_usd,0)) AS amount \
         FROM llm_usage_lines GROUP BY session_id ORDER BY amount DESC, id",
        vec![],
    );
    app.stores
        .clickhouse
        .fetch(&sql)
        .await
        .expect("stored estimates")
}

#[tokio::test]
#[ignore = "needs the services"]
async fn pages_match_stored_lines_without_forks_and_keep_their_table_during_import() {
    let database = DedicatedDatabase::new("ranking-pages");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    let client = client_on(&database);
    write_ranked_sessions(&app, &client, tenant).await;
    write_linked_pull_request(&client, tenant).await;
    count_calls(&app, &client, tenant).await;
    let expected = reference(&app).await;
    assert_eq!(expected.len(), 4);
    let window = "from=2026-11-01T10:00:00Z&to=2026-11-01T10:40:00Z&time_zone=UTC";
    let get = async |path: &str| {
        let (status, _, body) = send(&app, "GET", &format!("/api/v0/usage/{path}"), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    };
    let total = get(&format!("total?{window}")).await;
    let table = total["table"].as_str().expect("number");
    let mut page = get(&format!("sessions?{window}&limit=1&table={table}")).await;
    let token = page["next_page_token"].as_str().expect("another page");
    for extra in [
        "&table=0",
        "&tree=true",
        "&filter=harness:codex",
        "&rank_by=spent",
    ] {
        let path = format!("/api/v0/usage/sessions?{window}&page_token={token}{extra}");
        assert_eq!(
            send(&app, "GET", &path, None).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    // Change a ranking key without touching the original count.
    let work = get(&format!("work?{window}&group_by=repository&limit=1")).await;
    let next = work["next_page_token"]
        .as_str()
        .expect("another repository");
    let mut inputs = crate::counter::Inputs::default();
    inputs.tick(&app, tenant).await;
    let root = id_literal_for(tenant, 21);
    client.query(&format!("INSERT INTO core_session_fact (tenant_id,session_id,root_session_id,harness,start,generation,git_repository_url) VALUES ('{tenant}',{root},{root},'claude-code','2026-11-01 10:00:00',2,'https://github.com/org/new')"))
        .execute().await.expect("changed repository");
    app.counters
        .get(tenant)
        .expect("counter")
        .repositories_changed();
    let current = inputs.tick(&app, tenant).await;
    assert_ne!(current.number.to_string(), table);
    let old = get(&format!(
        "work?{window}&group_by=repository&page_token={next}"
    ))
    .await;
    assert_eq!(old["items"][0]["repository"], "github.com/org/repo");
    assert_eq!(old["table"], table);
    assert_eq!(old["omitted_usd"], work["items"][0]["cost_usd"]);
    assert_eq!(old["items"][0]["cost_usd"], work["omitted_usd"]);
    let latest = get(&format!("work?{window}&group_by=repository")).await;
    assert_eq!(latest["items"][1]["repository"], "github.com/org/new");
    let mut sum = 0;
    for (index, row) in expected.iter().enumerate() {
        assert_eq!(page["table"], table);
        let item = &page["items"][0];
        assert_eq!(item["session_id"], row.id);
        let nanos = item["cost_estimated_nano_usd"]
            .as_object()
            .expect("billing kinds")
            .values()
            .map(|n| n.as_u64().expect("amount"))
            .sum::<u64>();
        assert_eq!(nanos, row.amount);
        sum += nanos;
        if index + 1 == expected.len() {
            assert!(page["next_page_token"].is_null());
            break;
        }
        let next = page["next_page_token"].as_str().expect("another session");
        page = get(&format!("sessions?{window}&page_token={next}&limit=1")).await;
    }
    assert_eq!(
        total["total"]["cost_usd"],
        scry_count::Cost(u128::from(sum) * 1_000_000).to_string()
    );
    let filter = format!(
        "{window}&table={table}&repository=github.com/Org/Repo&filter=harness:claude-code&filter=billing_kind:metered"
    );
    let filtered = get(&format!("total?{filter}")).await;
    for route in [
        "sessions?tree=true",
        "work?group_by=repository",
        "work?group_by=branch",
        "work?group_by=pull_request",
    ] {
        let answer = get(&format!("{route}&{filter}")).await;
        assert_eq!(answer["items"].as_array().expect("rows").len(), 1);
        assert_eq!(answer["total_usd"]["metered"], "3.000000000000000");
        assert_eq!(
            answer["items"][0]["cost_usd"]["metered"],
            filtered["total"]["cost_usd"]
        );
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn usage_sorts_compare_lifetime_tree_totals_and_page_on_the_first_count() {
    let database = DedicatedDatabase::new("ranked-roots");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    let client = client_on(&database);
    write_ranked_sessions(&app, &client, tenant).await;
    // Stored estimates are all zero. The start range excludes the calls at 10:05 and later.
    for n in [23, 24] {
        let id = id_literal_for(tenant, n);
        client.query(&format!(
            "INSERT INTO core_session_fact (tenant_id,session_id,root_session_id,harness,start) \
             VALUES ('{tenant}',{id},{id},'codex','2026-11-01 10:00:00')"
        )).execute().await.expect("root");
    }
    count_calls(&app, &client, tenant).await;
    let path =
        "/api/v0/sessions?from=2026-11-01T10:00:00Z&to=2026-11-01T10:01:00Z&first_prompts=false";
    let read = async |query: &str| {
        let (status, _, body) = send(&app, "GET", &format!("{path}&{query}"), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    };
    let first = read("sort=cost&limit=1").await;
    assert_eq!(first["items"][0]["session"]["id"], hex_id_for(tenant, 24));
    let next = url::form_urlencoded::Serializer::new(String::new())
        .append_pair(
            "page_token",
            first["next_page_token"].as_str().expect("more"),
        )
        .finish();
    app.counters
        .get(tenant)
        .expect("count")
        .repositories_changed();
    count_usage(&app, tenant).await;
    let rest = read(&format!("sort=cost&{next}")).await;
    assert_eq!(rest["table"], first["table"]);
    assert!(rest["next_page_token"].is_null());
    assert_eq!(rest["items"][0]["session"]["id"], hex_id_for(tenant, 23));
    let root = &rest["items"][1];
    assert_eq!(root["session"]["id"], hex_id_for(tenant, 21));
    assert_eq!(root["tree"]["llm_call_count"], 3);
    assert_eq!(root["tree_cost_usd"]["metered"], "4.000000000000000");
    assert_eq!(root["own_cost_usd"]["metered"], "3.000000000000000");
    assert_eq!(
        root["tree"]["cost_estimated_nano_usd"]["metered"],
        4_000_000_000_u64
    );
    for sort in ["cost&basis=spent", "tokens&direction=asc"] {
        let ranked = read(&format!("sort={sort}")).await;
        assert_ne!(ranked["table"], first["table"]);
        assert_eq!(ranked["items"][0], *root);
    }
    // A deletion, a restart, another server and five minutes all retire the first page's count.
    app.counters.get(tenant).expect("count").invalidate().await;
    count_usage(&app, tenant).await;
    let later = read(&format!("sort=cost&{next}")).await;
    assert_ne!(later["table"], first["table"]);
    assert_eq!(later["items"], rest["items"]);
    let tools = read("sort=tools").await;
    assert_eq!(tools["session_count"], 3);
    assert!(tools["table"].is_string());
}
