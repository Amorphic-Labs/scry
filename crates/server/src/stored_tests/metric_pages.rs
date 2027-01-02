//! The metric route's pages: each series once, in order, whatever the query's shape.

use serde_json::json;
use tracing_subscriber::fmt::format::FmtSpan;

use super::*;

/// The session of the calls that name none.
const NO_SESSION: SessionId = SessionId::from_bytes([0; 16]);

/// The status and JSON body of `GET /api/v0/metrics/scry.tokens?{query}` on `app`.
async fn get_tokens(app: &Arc<App>, query: &str) -> (StatusCode, serde_json::Value) {
    let uri = format!("/api/v0/metrics/scry.tokens?{query}");
    let (status, _, body) = send(app, "GET", &uri, None).await;
    (status, body)
}

/// An app on a database of its own, with 14 calls of 7 models in the first hour of 2026-01-01.
/// The database goes with its guard.
async fn app_with_calls(name: &str) -> (DedicatedDatabase, Arc<App>) {
    let database = DedicatedDatabase::new(name);
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    client_on(&database)
        .query(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, served_model, output) \
             SELECT {tenant:UUID}, toFixedString(unhex(leftPad(hex(number), 32, '0')), 16), \
             '2026-01-01 00:10:00', 'codex.rollout', concat('m-', toString(number % 7)), \
             number FROM numbers(14)",
        )
        .param("tenant", tenant.to_string())
        .execute()
        .await
        .expect("inserts the calls");
    store_call_lines_on(&client_on(&database), tenant, &[NO_SESSION]).await;
    count_calls(&app, &client_on(&database), tenant).await;
    (database, app)
}

// Seven models, read three series a page: the pages hold every series of the one-page
// answer once, in its order, for a series, totals and a table, and the last has no token.
#[tokio::test]
#[ignore = "needs the services"]
async fn the_pages_of_every_shape_hold_each_series_once_in_order() {
    let (_database, app) = app_with_calls("pages").await;
    let range = "from=2026-01-01T00:00:00Z&to=2026-01-01T02:00:00Z";
    // Descending, the table's order is the reverse of the dimensions'.
    for shape in ["&bucket=1h", "", "&order=tokens&direction=descending"] {
        let (status, whole) = get_tokens(&app, &format!("{range}{shape}&limit=1000")).await;
        assert_eq!(status, StatusCode::OK, "{shape}");
        assert_eq!(whole["series"].as_array().map(Vec::len), Some(7), "{shape}");
        assert_eq!(whole["next_page_token"], serde_json::Value::Null, "{shape}");

        let mut series = Vec::new();
        let mut sizes = Vec::new();
        let mut token: Option<String> = None;
        loop {
            // Each page holds a series at least, so a page past the seventh repeats one.
            assert!(
                sizes.len() < 7,
                "{shape}: more pages than series, of sizes {sizes:?}"
            );
            let page_token = token.map_or_default(|t| format!("&page_token={t}"));
            let (status, page) =
                get_tokens(&app, &format!("{range}{shape}&limit=3{page_token}")).await;
            assert_eq!(status, StatusCode::OK, "{shape}");
            let listed = page["series"].as_array().expect("a series list");
            sizes.push(listed.len());
            series.extend(listed.iter().cloned());
            token = page["next_page_token"].as_str().map(str::to_owned);
            if token.is_none() {
                break;
            }
        }
        assert_eq!(sizes, [3, 3, 1], "{shape}");
        assert_eq!(json!(series), whole["series"], "{shape}");
    }

    // A merged series is one page, its empty buckets answered with no records.
    let (status, merged) = get_tokens(
        &app,
        &format!("{range}&bucket=1h&group_by=&filter=model:none&limit=1"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        merged["series"],
        json!([{
            "dimensions": [],
            "points": [
                { "start": "2026-01-01T00:00:00Z", "samples": 0, "values": [0.0] },
                { "start": "2026-01-01T01:00:00Z", "samples": 0, "values": [0.0] },
            ],
        }])
    );
    assert_eq!(merged["next_page_token"], serde_json::Value::Null);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_page_token_of_another_query_is_refused() {
    let (_database, app) = app_with_calls("page-token").await;
    let range = "from=2026-01-01T00:00:00Z&to=2026-01-01T02:00:00Z&limit=1";
    let (_, page) = get_tokens(&app, &format!("{range}&bucket=1h")).await;
    let token = page["next_page_token"].as_str().expect("a second page");
    let other = format!("{range}&bucket=30m&page_token={token}");
    let (status, refused) = get_tokens(&app, &other).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        refused["detail"],
        "`page_token` must be the `next_page_token` of an earlier answer to this query"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_metric_query_runs_in_a_query_span() {
    let app = app(site_tenant()).await;
    count_usage(&app, site_tenant()).await;
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_span_events(FmtSpan::NEW)
        .with_writer(move || writer.clone())
        .finish();
    let traced = tracing::subscriber::set_default(subscriber);
    let range = "from=2026-01-01T00:00:00Z&to=2026-01-02T00:00:00Z";
    let (status, _) = get_tokens(&app, range).await;
    assert_eq!(status, StatusCode::OK);
    drop(traced);
    let traces =
        String::from_utf8(captured.0.lock().expect("no writer panicked").clone()).expect("text");
    assert!(traces.contains("query{metric=scry.tokens}"), "{traces}");
}
