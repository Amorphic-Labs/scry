//! The monitors unit's tests against the dev stores, run with `just test-int scry-server`. A test
//! that runs monitors does it under the site's tenant, the one the readers read, in a database of
//! its own, since a pass runs every monitor of its tenant; each counts `core_llm_call` rows of a
//! model name of its own.

mod backtest;
mod behaviour;

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use chrono::{DateTime, DurationRound as _, TimeDelta, Utc};
use scry_pipeline::envelope::{COLLECTOR_DATA_TYPE, COLLECTOR_QUEUE_SIZE};
use scry_query::{
    Dimension, EmptyBucket, MetricDef, MetricUnit, MetricValue, PAGE_SIZE_MAX, Registry,
    tenant_and_range_sql,
};
use scry_schema::{DataClass, MonitorRunRow, ReadStats, TenantId};
use scry_store::DatabaseName;
use scry_store::test_util::{
    DedicatedDatabase, TestStores, add_tenant, execute_as_owner, random, site_tenant,
    wait_for_blocked_advisory_lock,
};
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tower::ServiceExt as _;
use uuid::Uuid;

use super::runner::{
    PREVIEW_LIMITS, QueryError, claim_statement, query_answer, run_pass, run_range, run_tenant,
};
use super::{
    MetricSource, Monitor, NewMonitor, RunStatusKind, Source, StoredMonitor, compile_error,
    monitor_not_found, monitors_query, save_edit, source,
};
use crate::features::migration_sets;
use crate::live::LiveEvent;
use crate::stored_tests::{app_with, client_on, rfc3339, server_test_database};
use crate::{App, Stores, router};

/// The stream the tests' calls mostly come from, and so the group a monitor fires for.
const CODEX: &str = "codex.rollout";
/// Another stream, a second group.
const CLAUDE: &str = "claude-code.transcript";

/// `test.calls`: model calls per model and stream.
fn calls_metric() -> MetricDef {
    let dimension = |name: &str| Dimension {
        name: name.parse().expect("an identifier"),
        description: "A test dimension.".into(),
        class: DataClass::Meta,
        is_required: false,
    };
    MetricDef {
        id: "test.calls".parse().expect("a valid metric id"),
        description: "Model calls per model and stream.".into(),
        class: DataClass::Meta,
        dimensions: Box::new([dimension("model"), dimension("stream")]),
        source: scry_query::MetricSource::Sql(
            "SELECT tenant_id, ts, event_id AS sample, \
             CAST(served_model AS Nullable(String)) AS model, \
             CAST(stream AS Nullable(String)) AS stream FROM core_llm_call"
                .into(),
        ),
        values: Box::new([count_value("toFloat64(count())")]),
    }
}

/// A metric's one value, a count computed by `sql`.
fn count_value(sql: &str) -> MetricValue {
    MetricValue {
        name: "calls".parse().expect("an identifier"),
        description: "The calls.".into(),
        unit: MetricUnit::Count,
        sql: sql.into(),
        is_additive: true,
        empty_bucket: EmptyBucket::Zero,
    }
}

/// The records of `model`'s calls, with no dimension.
fn calls_of(model: &str) -> scry_query::MetricSource {
    scry_query::MetricSource::Sql(
        format!(
            "SELECT tenant_id, ts, event_id AS sample FROM core_llm_call \
             WHERE served_model = '{model}'"
        )
        .into(),
    )
}

/// The API's state on `database` as `tenant`, with the first-party registry and `test.calls`.
async fn app_on(database: DatabaseName, tenant: TenantId) -> Arc<App> {
    let first_party = crate::features::registry().expect("unique ids");
    let registry =
        Registry::new(first_party.iter().cloned().chain([calls_metric()])).expect("unique ids");
    app_with_registry(database, tenant, registry).await
}

/// The API's state on `database` as `tenant`, with `registry`.
async fn app_with_registry(
    database: DatabaseName,
    tenant: TenantId,
    registry: Registry,
) -> Arc<App> {
    let TestStores {
        clickhouse,
        postgres,
    } = TestStores::migrated(database, &migration_sets()).await;
    app_with(
        Arc::new(Stores {
            clickhouse,
            postgres,
        }),
        tenant,
        registry,
    )
}

/// A model name no other test uses.
fn model() -> String {
    format!("test.m{:08x}", random() >> 96)
}

/// `count` calls of `model` from `stream` for `tenant` at `at`, in `database`.
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse binds the calls' values"
)]
async fn insert_calls(
    database: &DatabaseName,
    tenant: TenantId,
    model: &str,
    stream: &str,
    count: u32,
    at: DateTime<Utc>,
) {
    client_on(database)
        .query(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, served_model) \
             SELECT {tenant:UUID}, unhex(replaceAll(toString(generateUUIDv4(number)), '-', '')), \
             fromUnixTimestamp64Nano({ts_ns:Int64}, 'UTC'), {stream:String}, {model:String} \
             FROM numbers({count:UInt32})",
        )
        .param("tenant", tenant.to_string())
        .param(
            "ts_ns",
            at.timestamp_nanos_opt()
                .expect("a test's instant fits nanoseconds"),
        )
        .param("stream", stream)
        .param("model", model)
        .param("count", count)
        .execute()
        .await
        .expect("inserts the calls");
}

/// Sends `method` to `uri` with `body`, returning the status, the `Location` header and the
/// JSON body (null when empty).
async fn send(
    app: &Arc<App>,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Option<String>, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
        .expect("a valid request");
    let response = router(Arc::clone(app))
        .oneshot(request)
        .await
        .expect("the router is infallible");
    let status = response.status();
    let location = response
        .headers()
        .get(header::LOCATION)
        .map(|value| value.to_str().expect("ASCII").to_owned());
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("reads the body");
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("a JSON body")
    };
    (status, location, body)
}

/// A threshold monitor on `test.calls` of `model`, run every minute, firing per stream at 3 or
/// more calls in 10 minutes, and resolving when a stream's calls stop.
fn calls_monitor(name: &str, model: &str) -> Value {
    json!({
        "name": name,
        "condition": {
            "kind": "threshold",
            "comparison": "at_least",
            "thresholds": { "critical": { "value": 3.0, "resolve_at": null }, "warning": null },
            "min_count": 0,
        },
        "query": {
            "source": "metric",
            "metric_id": "test.calls",
            "value_name": null,
            "filters": [{ "dimension": "model", "value": model }],
        },
        "group_by": ["stream"],
        "range_seconds": 600,
        "every_seconds": 60,
        "delay_seconds": 0,
        "trigger_after_runs": 1,
        "trigger_from_runs": 1,
        "on_no_data": "resolve",
        "is_per_group": true,
        "disabled_until": null,
        "category": "behaviour",
        "setting_key": null,
        "description": "",
        "is_enabled": true,
    })
}

/// `model`'s calls in the run's range, per stream, as monitor SQL reads them.
fn calls_sql(model: &str, columns: &str) -> String {
    format!(
        "SELECT {columns} FROM core_llm_call WHERE {} \
         AND served_model = '{model}' GROUP BY stream",
        tenant_and_range_sql()
    )
}

/// Creates `monitor` through the API, returning its id.
async fn create(app: &Arc<App>, monitor: Value) -> String {
    let (status, location, created) =
        send(app, Method::POST, "/api/v0/monitors", Some(monitor)).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let monitor_id = created["id"].as_str().expect("an id").to_owned();
    assert_eq!(location, Some(format!("/api/v0/monitors/{monitor_id}")));
    monitor_id
}

/// The alerts of the live events waiting on `events`, as (monitor id, state, the tenant whose feeds
/// carry it); the events of other kinds are dropped.
fn drained_alerts(events: &mut broadcast::Receiver<LiveEvent>) -> Vec<(Uuid, Value, TenantId)> {
    let mut drained = Vec::new();
    while let Ok(event) = events.try_recv() {
        let LiveEvent::Alert { tenant_id, alert } = event else {
            continue;
        };
        let state = serde_json::to_value(alert.state).expect("serializes");
        drained.push((alert.monitor_id, state, tenant_id));
    }
    drained
}

/// The live events waiting on `events`, as (state kind, group, value); a no-data alert's group
/// is null.
fn drained(events: &mut broadcast::Receiver<LiveEvent>) -> Vec<(Value, Value, Value)> {
    drained_alerts(events)
        .into_iter()
        .map(|(_, state, _)| {
            (
                state["kind"].clone(),
                state["target"]["group"].clone(),
                state["value"].clone(),
            )
        })
        .collect()
}

/// A random 16-byte id in hex, as monitors' SQL spells a session, turn or call.
fn hex_id() -> String {
    format!("{:032x}", random())
}

/// The kinds of the live events waiting on `events`.
fn drained_kinds(events: &mut broadcast::Receiver<LiveEvent>) -> Vec<Value> {
    drained(events).into_iter().map(|(kind, ..)| kind).collect()
}

/// The states of `monitor_id` that `GET /alerts` lists, as (state kind, group, value); a no-data
/// alert's group is null.
async fn listed(app: &Arc<App>, monitor_id: &str) -> Vec<(Value, Value, Value)> {
    let (status, _, body) = send(app, Method::GET, "/api/v0/alerts", None).await;
    assert_eq!(status, StatusCode::OK);
    body["alerts"]
        .as_array()
        .expect("a list")
        .iter()
        .filter(|alert| alert["monitor_id"] == monitor_id)
        .map(|alert| {
            let state = &alert["state"];
            (
                state["kind"].clone(),
                state["target"]["group"].clone(),
                state["value"].clone(),
            )
        })
        .collect()
}

/// When each test's clock starts: on a whole hour a day ago, read once, since ClickHouse drops a
/// run past `core_monitor_run`'s 7-day TTL as it lands.
fn start() -> DateTime<Utc> {
    static START: LazyLock<DateTime<Utc>> = LazyLock::new(|| {
        #[expect(
            clippy::disallowed_methods,
            reason = "the run log keeps only recent runs"
        )]
        let now = Utc::now();
        (now - TimeDelta::days(1))
            .duration_trunc(TimeDelta::hours(1))
            .expect("an hour divides a day")
    });
    *START
}

fn minutes(n: i64) -> DateTime<Utc> {
    start() + TimeDelta::minutes(n)
}

/// The group of the calls from `stream`.
fn stream(stream: &str) -> Value {
    json!([{ "dimension": "stream", "value": stream }])
}

/// One test's monitors and rows: the app on a database of its own, as the site's tenant.
struct Setup {
    database: DedicatedDatabase,
    tenant: TenantId,
    app: Arc<App>,
    model: String,
}

impl Setup {
    async fn new() -> Self {
        let database = DedicatedDatabase::new("monitors-run");
        let tenant = site_tenant();
        let app = app_on((*database).clone(), tenant).await;
        Self {
            database,
            tenant,
            app,
            model: model(),
        }
    }

    /// `count` calls of the test's model from `from` at `at`.
    async fn calls(&self, from: &str, count: u32, at: DateTime<Utc>) {
        insert_calls(&self.database, self.tenant, &self.model, from, count, at).await;
    }

    /// Dates each monitor's last change by this process's clock, as the database does where both
    /// keep the same time: its first run is due then.
    #[expect(
        clippy::disallowed_methods,
        reason = "the clock a test runs under can differ from the database's"
    )]
    async fn date_changes(&self) {
        let changed = format!("UPDATE monitors SET updated_at = '{}'", rfc3339(Utc::now()));
        execute_as_owner(&self.app.stores.postgres, &changed).await;
    }

    /// Runs the tenant's due monitors at `at`.
    async fn run(&self, live: &broadcast::Sender<LiveEvent>, at: DateTime<Utc>) {
        run_tenant(&self.app, live, self.tenant, at)
            .await
            .expect("runs");
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_monitor_fires_once_stays_firing_across_a_restart_and_resolves_once() {
    let setup = Setup::new().await;
    let app = &setup.app;
    // A pass walks every tenant in `tenants`, whose insert seeds the built-in monitors.
    app.stores
        .postgres
        .install_tenant(setup.tenant)
        .await
        .expect("inserts the tenant");
    assert_eq!(
        app.stores.postgres.fetch_tenants().await.expect("reads"),
        [setup.tenant]
    );
    let monitor_id = create(app, calls_monitor("Calls", &setup.model)).await;

    // Three Codex calls cross the threshold; one Claude Code call doesn't.
    setup.calls(CODEX, 3, start()).await;
    setup.calls(CLAUDE, 1, start()).await;
    let (live, mut events) = broadcast::channel(16);

    run_pass(app, &live, minutes(1)).await.expect("runs");
    let firing = |value: f64| (json!("firing"), stream(CODEX), json!(value));
    assert_eq!(drained(&mut events), [firing(3.0)]);
    assert_eq!(listed(app, &monitor_id).await, [firing(3.0)]);

    // A new server reads the open alert back, keeps it at the range's new value, and sends
    // nothing.
    setup.calls(CODEX, 2, minutes(2)).await;
    let restarted = app_on((*setup.database).clone(), setup.tenant).await;
    run_pass(&restarted, &live, minutes(3)).await.expect("runs");
    assert_eq!(drained(&mut events), []);
    assert_eq!(listed(&restarted, &monitor_id).await, [firing(5.0)]);

    // The range passes the calls, so the alert resolves, once, at its last value.
    for at in [20, 21] {
        run_pass(&restarted, &live, minutes(at))
            .await
            .expect("runs");
    }
    let resolved = (json!("resolved"), stream(CODEX), json!(5.0));
    assert_eq!(drained(&mut events), std::slice::from_ref(&resolved));
    assert_eq!(listed(&restarted, &monitor_id).await, [resolved]);

    // It fires again, and the list shows the new alert alone.
    setup.calls(CODEX, 4, minutes(30)).await;
    run_pass(&restarted, &live, minutes(31))
        .await
        .expect("runs");
    assert_eq!(drained(&mut events), [firing(4.0)]);
    assert_eq!(listed(&restarted, &monitor_id).await, [firing(4.0)]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn claude_body_setup_warns_only_for_sessions_without_bodies_and_resolves_on_recovery() {
    const SETUP: &str = "00000000-0000-4000-8000-000000000015";
    let setup = Setup::new().await;
    let app = &setup.app;
    app.stores
        .postgres
        .install_tenant(setup.tenant)
        .await
        .expect("inserts the tenant");
    let mut diagnostic = calls_monitor("Request deficit", &setup.model);
    diagnostic["query"] = json!({
        "source": "metric", "metric_id": "pipeline.missing_request_bodies",
        "value_name": null, "filters": []
    });
    diagnostic["group_by"] = json!([]);
    diagnostic["range_seconds"] = json!(3600);
    diagnostic["delay_seconds"] = json!(60);
    let custom = create(app, diagnostic).await;
    let (live, _) = broadcast::channel(16);
    let insert = async |session: u32, minute: i64, kind: &str, count: u32| {
        client_on(&setup.database)
            .query(
                "INSERT INTO core_pipeline_range (tenant_id, event_id, session_id, ts, stream, \
                 record_kind, mapped_count) VALUES (?, unhex(?), unhex(?), \
                 fromUnixTimestamp64Nano(?), 'claude-code.otel', ?, ?)",
            )
            .bind(setup.tenant.to_string())
            .bind(hex_id())
            .bind(format!("{session:032x}"))
            .bind(minutes(minute).timestamp_nanos_opt().expect("fits"))
            .bind(kind)
            .bind(count)
            .execute()
            .await
            .expect("inserts a batch");
    };

    // The first run covers [00:00, 01:00). One body batch precedes the hour its
    // completions fall in, and another session has a partial count gap.
    insert(1, -1, "api_request_body", 1).await;
    insert(1, 0, "api_request", 1).await;
    insert(2, 5, "api_request_body", 2).await;
    insert(2, 6, "api_request", 5).await;
    setup.run(&live, minutes(61)).await;
    assert_eq!(listed(app, SETUP).await[0].0, "ok");
    assert_eq!(
        listed(app, &custom).await,
        [(json!("firing"), json!([]), json!(4.0))]
    );

    // The setup monitor runs every 5 minutes. A healthy session cannot hide an outage in another.
    insert(3, 60, "api_request", 2).await;
    setup.run(&live, minutes(66)).await;
    assert_eq!(
        listed(app, SETUP).await,
        [(json!("firing"), json!([]), json!(2.0))]
    );
    insert(3, 61, "api_request_body", 1).await;
    setup.run(&live, minutes(71)).await;
    assert_eq!(listed(app, SETUP).await[0].0, "resolved");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_disabled_monitors_open_alert_resolves_on_the_next_pass() {
    let setup = Setup::new().await;
    let monitor = calls_monitor("Calls", &setup.model);
    let monitor_id = create(&setup.app, monitor.clone()).await;
    setup.calls(CODEX, 3, start()).await;
    let (live, mut events) = broadcast::channel(16);
    setup.run(&live, minutes(1)).await;
    assert_eq!(drained(&mut events).len(), 1);

    let mut off = monitor;
    off["is_enabled"] = json!(false);
    let uri = format!("/api/v0/monitors/{monitor_id}");
    assert_eq!(
        send(&setup.app, Method::PUT, &uri, Some(off)).await.0,
        StatusCode::OK
    );
    setup.run(&live, minutes(2)).await;
    assert_eq!(
        drained(&mut events),
        [(json!("resolved"), stream(CODEX), json!(3.0))]
    );
    let listed = listed(&setup.app, &monitor_id).await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0, "disabled");
}

// The run goes on its own task, so the test can hold the lock as a replay's swap does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the services"]
async fn a_monitor_run_reads_once_a_replays_swap_is_done() {
    let setup = Arc::new(Setup::new().await);
    create(&setup.app, calls_monitor("Calls", &setup.model)).await;
    setup.calls(CODEX, 3, start()).await;
    let (live, mut events) = broadcast::channel(16);

    // A swap holds the lock: the run's request blocks, and nothing fires. The swap adds 2
    // calls, so a run that read before the lock would fire at 3, not 5.
    let swap = setup
        .app
        .stores
        .postgres
        .exclude_monitor_runs()
        .await
        .expect("locks");
    let run = {
        let (setup, live) = (Arc::clone(&setup), live.clone());
        tokio::spawn(async move { setup.run(&live, minutes(1)).await })
    };
    wait_for_blocked_advisory_lock(&setup.app.stores.postgres).await;
    setup.calls(CODEX, 2, start()).await;
    assert_eq!(drained(&mut events), []);
    swap.release().await.expect("releases");
    run.await.expect("the run goes ahead once the swap is done");
    assert_eq!(
        drained(&mut events),
        [(json!("firing"), stream(CODEX), json!(5.0))]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn two_runners_at_once_write_and_send_each_change_once() {
    let setup = Setup::new().await;
    let monitor_id = create(&setup.app, calls_monitor("Calls", &setup.model)).await;
    setup.calls(CODEX, 4, start()).await;

    let other = app_on((*setup.database).clone(), setup.tenant).await;
    let (live, mut events) = broadcast::channel(16);
    for at in [minutes(1), minutes(20)] {
        let (first, second) = tokio::join!(
            run_tenant(&setup.app, &live, setup.tenant, at),
            run_tenant(&other, &live, setup.tenant, at),
        );
        first.expect("runs");
        second.expect("runs");
    }
    assert_eq!(drained_kinds(&mut events), ["firing", "resolved"]);
    assert_eq!(listed(&setup.app, &monitor_id).await.len(), 1);
    // The run log keeps one run per due time, so each run is recorded once.
    let uri = format!("/api/v0/monitors/{monitor_id}/runs");
    let (_, _, runs) = send(&setup.app, Method::GET, &uri, None).await;
    assert_eq!(runs["runs"].as_array().expect("a list").len(), 2);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_monitor_counts_only_its_own_tenants_rows() {
    let setup = Setup::new().await;
    let monitor_id = create(&setup.app, calls_monitor("Calls", &setup.model)).await;

    // Another tenant's five calls would cross the threshold; the site's two don't.
    let other = TenantId::from_uuid(Uuid::from_u128(random()));
    insert_calls(&setup.database, other, &setup.model, CODEX, 5, start()).await;
    setup.calls(CODEX, 2, start()).await;
    let (live, mut events) = broadcast::channel(16);
    setup.run(&live, minutes(1)).await;
    assert_eq!(drained(&mut events), []);
    let listed = listed(&setup.app, &monitor_id).await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0, "ok");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_metric_monitor_judges_each_group_at_its_group_by_grain() {
    let setup = Setup::new().await;
    // Two models' calls from one stream: two groups of the metric, one of the monitor's.
    setup.calls(CODEX, 2, start()).await;
    insert_calls(&setup.database, setup.tenant, &model(), CODEX, 2, start()).await;
    let mut monitor = calls_monitor("Calls", &setup.model);
    monitor["query"]["filters"] = json!([]);
    create(&setup.app, monitor).await;
    let (live, mut events) = broadcast::channel(16);
    setup.run(&live, minutes(1)).await;
    assert_eq!(
        drained(&mut events),
        [(json!("firing"), stream(CODEX), json!(4.0))]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_monitor_or_preview_that_drops_a_required_dimension_is_refused_at_its_group_by() {
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let mut calls = calls_metric();
    for dimension in &mut calls.dimensions {
        dimension.is_required = dimension.name.as_str() == "model";
    }
    let app = app_with_registry(
        server_test_database(),
        tenant,
        Registry::new([calls]).expect("unique ids"),
    )
    .await;
    let refusal = json!([{
        "field": "/group_by",
        "message": "metric test.calls must keep its dimension `model`",
    }]);

    // Grouped by stream alone, the monitor drops the model.
    let monitor = calls_monitor("Calls", &model());
    let (status, _, problem) = send(
        &app,
        Method::POST,
        "/api/v0/monitors",
        Some(monitor.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    assert_eq!(problem["errors"], refusal);

    // Kept, it saves; an edit that drops it again is refused.
    let mut kept = monitor.clone();
    kept["group_by"] = json!(["model", "stream"]);
    let monitor_id = create(&app, kept.clone()).await;
    let uri = format!("/api/v0/monitors/{monitor_id}");
    let (status, _, problem) = send(&app, Method::PUT, &uri, Some(monitor)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    assert_eq!(problem["errors"], refusal);

    // The preview refuses the same way.
    let preview = json!({
        "query": kept["query"],
        "group_by": ["stream"],
        "range_start": rfc3339(minutes(-1)),
        "range_end": rfc3339(minutes(1)),
    });
    let (status, _, problem) = send(&app, Method::POST, "/api/v0/query", Some(preview)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    assert_eq!(problem["errors"], refusal);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_monitor_api_creates_replaces_and_deletes_and_refuses_what_breaks_a_monitor() {
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_on(server_test_database(), tenant).await;
    let model = model();
    let monitor = calls_monitor("Calls", &model);

    // Refused, naming the field: an unknown metric, a range past its column, a body that
    // doesn't parse.
    let mut unknown = monitor.clone();
    unknown["query"]["metric_id"] = json!("tools.failure_rate");
    let mut long = monitor.clone();
    long["range_seconds"] = json!(3_000_000_000_u64);
    for (body, field) in [(unknown, "/query/metric_id"), (long, "/range_seconds")] {
        let (status, _, problem) = send(&app, Method::POST, "/api/v0/monitors", Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(problem["errors"][0]["field"], field);
    }
    let (status, _, problem) = send(
        &app,
        Method::POST,
        "/api/v0/monitors",
        Some(json!({ "name": "x" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(problem["errors"][0]["field"], "");
    let message = problem["errors"][0]["message"].as_str().expect("a message");
    assert!(message.contains("missing field"), "{message}");
    // A condition holds its own kind's settings, and only those.
    let thresholds = monitor["condition"]["thresholds"].clone();
    let mut threshold_with_severity = monitor["condition"].clone();
    threshold_with_severity["severity"] = json!("critical");
    let mut threshold_without_thresholds = monitor["condition"].clone();
    threshold_without_thresholds
        .as_object_mut()
        .expect("an object")
        .remove("thresholds");
    for (condition, refusal) in [
        (
            json!({ "kind": "match", "severity": "warning", "thresholds": thresholds }),
            "unknown field `thresholds`",
        ),
        (threshold_with_severity, "unknown field `severity`"),
        (threshold_without_thresholds, "missing field `thresholds`"),
    ] {
        let mut mixed = monitor.clone();
        mixed["condition"] = condition;
        let (status, _, problem) = send(&app, Method::POST, "/api/v0/monitors", Some(mixed)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        let message = problem["errors"][0]["message"].as_str().expect("a message");
        assert!(message.contains(refusal), "{message}");
    }

    // A duplicate name is a conflict, on create and on rename.
    let monitor_id = create(&app, monitor.clone()).await;
    let (status, _, _) = send(
        &app,
        Method::POST,
        "/api/v0/monitors",
        Some(monitor.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let other_id = create(&app, calls_monitor("Stuck", &model)).await;
    let other_uri = format!("/api/v0/monitors/{other_id}");
    let (status, _, _) = send(&app, Method::PUT, &other_uri, Some(monitor.clone())).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Replaced by a match monitor on SQL, listed, then deleted.
    let uri = format!("/api/v0/monitors/{monitor_id}");
    let mut replaced = monitor;
    replaced["condition"] = json!({ "kind": "match", "severity": "warning" });
    replaced["query"] = json!({
        "source": "sql",
        "sql": calls_sql(&model, "stream"),
        "parameters": [],
    });
    let (status, _, updated) = send(&app, Method::PUT, &uri, Some(replaced)).await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["condition"]["kind"], "match");
    let (_, _, list) = send(&app, Method::GET, "/api/v0/monitors", None).await;
    assert_eq!(list["monitors"][0], updated);
    assert_eq!(list["monitors"][1]["name"], "Stuck");
    assert_eq!(
        send(&app, Method::DELETE, &uri, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        send(&app, Method::DELETE, &uri, None).await.0,
        StatusCode::NOT_FOUND
    );
    let (status, _, _) = send(
        &app,
        Method::PUT,
        "/api/v0/monitors/not-a-monitor",
        Some(calls_monitor("Calls", &model)),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn each_tenant_starts_with_the_built_in_monitors() {
    let database = DedicatedDatabase::new("monitors-seeds");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_on((*database).clone(), tenant).await;
    app.stores
        .postgres
        .install_tenant(tenant)
        .await
        .expect("inserts the tenant");

    let (_, _, list) = send(&app, Method::GET, "/api/v0/monitors", None).await;
    let monitors = list["monitors"].as_array().expect("a list");
    assert!(
        monitors
            .iter()
            .all(|monitor| monitor["origin"]["kind"] == "builtin")
    );

    // A built-in monitor can be switched off, even while it waits, but not deleted.
    let queue = monitors
        .iter()
        .find(|monitor| monitor["query"]["metric_id"] == "pipeline.collector_queue_size")
        .expect("the queue monitor");
    let uri = format!("/api/v0/monitors/{}", queue["id"].as_str().expect("an id"));
    let mut off = queue.clone();
    let body = off.as_object_mut().expect("an object");
    for field in ["id", "origin"] {
        body.remove(field);
    }
    // Its definition is scry's: a changed query is refused.
    let mut other_query = off.clone();
    other_query["query"]["metric_id"] = json!("pipeline.collector_queue_bytes");
    let (status, _, problem) = send(&app, Method::PUT, &uri, Some(other_query)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(problem["errors"][0]["field"], "/query");
    off["is_enabled"] = json!(false);
    off["every_seconds"] = json!(300);
    off["disabled_until"] = json!("2999-01-01T00:00:00Z");
    let (status, _, edited) = send(&app, Method::PUT, &uri, Some(off)).await;
    assert_eq!(status, StatusCode::OK, "{edited}");
    assert_eq!(edited["origin"]["is_edited"], true);
    assert_eq!(
        send(&app, Method::DELETE, &uri, None).await.0,
        StatusCode::CONFLICT
    );

    // One state per monitor: the four templates and the queue monitor just switched off are
    // disabled, and every other monitor runs.
    let (_, _, alerts) = send(&app, Method::GET, "/api/v0/alerts", None).await;
    assert_states(&alerts);

    // A reset drops the person's changes, and the change log holds each.
    let (status, _, reset) = send(&app, Method::POST, &format!("{uri}/reset"), None).await;
    assert_eq!(status, StatusCode::OK, "{reset}");
    assert_eq!(reset, *queue);
    let (_, _, log) = send(&app, Method::GET, &format!("{uri}/changes"), None).await;
    let actions: Vec<Value> = log["changes"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|change| change["action"].clone())
        .collect();
    assert_eq!(
        actions[0],
        json!({ "kind": "reset" }),
        "newest first: {actions:?}"
    );
    let edit = json!({ "kind": "edited", "field": "every_seconds", "before": 60, "after": 300 });
    for action in [
        json!({ "kind": "turned_off" }),
        edit,
        json!({ "kind": "snoozed", "until": "2999-01-01T00:00:00Z" }),
    ] {
        assert!(actions.contains(&action), "{action} in {actions:?}");
    }
    assert_eq!(log["changes"][0]["actor"], "local");
    // One page at a time, in the same order, across the edit's rows of one time, to a last page
    // that names no next.
    let mut paged = Vec::new();
    let mut next = format!("{uri}/changes?limit=1");
    loop {
        let (status, _, page) = send(&app, Method::GET, &next, None).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        paged.extend(page["changes"].as_array().expect("a list").iter().cloned());
        let Some(token) = page["next_page_token"].as_str() else {
            break;
        };
        next = format!("{uri}/changes?limit=1&page_token={token}");
    }
    assert_eq!(Value::Array(paged), log["changes"]);
}

/// Asserts the built-in monitors' states: the four templates and the switched-off queue monitor
/// are disabled, and every other one runs, none waiting for its metric.
fn assert_states(alerts: &Value) {
    let mut disabled: Vec<&str> = Vec::new();
    let mut running: Vec<&str> = Vec::new();
    for alert in alerts["alerts"].as_array().expect("a list") {
        match alert["state"]["kind"].as_str() {
            Some("disabled") => disabled.push(alert["name"].as_str().expect("a name")),
            Some("ok") => running.push(alert["name"].as_str().expect("a name")),
            other => panic!("monitor {} is {other:?}", alert["name"]),
        }
    }
    disabled.sort_unstable();
    assert_eq!(
        disabled,
        [
            "Cache missed after idle",
            "Collector queue filling",
            "Daily spend",
            "Session spend",
            "Slow model calls"
        ]
    );
    running.sort_unstable();
    assert_eq!(
        running,
        [
            "Agent dropping records",
            "Agent looping",
            "Agent state disk low",
            "Agent stuck",
            "Claude Code prompts not logged",
            "Claude Code request bodies not logged",
            "Claude Code tool details redacted",
            "ClickHouse memory near its cap",
            "ClickHouse patch parts near their cap",
            "Codex prompts not logged",
            "Data disk low",
            "Hook failing",
            "MCP server failing",
            "Malformed records",
            "Pipeline loop failing",
            "Quota runs out before it resets",
            "Quota window nearly used",
            "Rate-limit burst",
            "Records refused for disk space",
            "Tool failing",
            "Unmapped records"
        ]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn every_built_in_monitor_fits_a_registered_metric() {
    // Each built-in monitor compiles for a run: its metric is registered, its value and every
    // dimension it names are its metric's, and it keeps each one the metric requires. A monitor
    // whose metric isn't registered waits forever and never runs, so it fails here.
    let database = DedicatedDatabase::new("monitors-fit");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_on((*database).clone(), tenant).await;
    app.stores
        .postgres
        .install_tenant(tenant)
        .await
        .expect("inserts the tenant");
    let monitors: Vec<StoredMonitor> = app
        .stores
        .postgres
        .fetch(tenant, &monitors_query())
        .await
        .expect("reads the monitors");
    for StoredMonitor { monitor, .. } in monitors {
        // A built-in SQL monitor's query is run by its own test in `behaviour`.
        let super::MonitorQuery::Metric { metric_id, .. } = &monitor.query else {
            continue;
        };
        assert!(
            app.registry.get(metric_id).is_some(),
            "monitor {} names {metric_id}, which no feature registers",
            monitor.name
        );
        let Ok(Source::Metric(source)) = source(&monitor.query, &monitor.group_by, &app.registry)
        else {
            panic!(
                "monitor {} names a value or dimension its metric {metric_id} lacks",
                monitor.name
            );
        };
        let range = run_range(monitor.range_seconds, monitor.delay_seconds, start())
            .expect("a seeded range is at least a second");
        let refusal = compile_error(&source, range, |_| "/range_seconds");
        assert!(refusal.is_none(), "monitor {}: {refusal:?}", monitor.name);
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_group_fires_after_n_of_its_last_m_runs_and_is_dropped_once_none_of_them_crossed() {
    let setup = Setup::new().await;
    let mut monitor = calls_monitor("Calls", &setup.model);
    monitor["trigger_after_runs"] = json!(3);
    monitor["trigger_from_runs"] = json!(3);
    let monitor_id = create(&setup.app, monitor).await;
    setup.calls(CODEX, 3, start()).await;
    let (live, mut events) = broadcast::channel(16);

    // Pending from the first crossing run, firing on the third of three.
    setup.run(&live, minutes(1)).await;
    assert_eq!(drained(&mut events), []);
    assert_eq!(
        listed(&setup.app, &monitor_id).await,
        [(json!("pending"), stream(CODEX), json!(3.0))]
    );
    setup.run(&live, minutes(2)).await;
    assert_eq!(drained(&mut events), []);
    setup.run(&live, minutes(3)).await;
    assert_eq!(
        drained(&mut events),
        [(json!("firing"), stream(CODEX), json!(3.0))]
    );

    // A pending alert stays while a counted run crossed, and is dropped, with no event, once
    // none did.
    let held_model = model();
    let mut held = calls_monitor("Held", &held_model);
    held["trigger_after_runs"] = json!(2);
    held["trigger_from_runs"] = json!(2);
    let held_id = create(&setup.app, held).await;
    insert_calls(
        &setup.database,
        setup.tenant,
        &held_model,
        CODEX,
        3,
        minutes(30),
    )
    .await;
    setup.run(&live, minutes(31)).await;
    setup.run(&live, minutes(50)).await;
    assert_eq!(
        listed(&setup.app, &held_id).await,
        [(json!("pending"), stream(CODEX), json!(3.0))]
    );
    setup.run(&live, minutes(51)).await;
    // The first monitor's alert resolves once its calls leave the range; the dropped alert
    // sends nothing.
    assert_eq!(drained_kinds(&mut events), ["resolved"]);
    assert_eq!(
        listed(&setup.app, &held_id).await,
        [(json!("ok"), json!(null), json!(null))]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_monitor_that_keeps_on_no_data_holds_an_alert_until_its_value_comes_back_low() {
    let setup = Setup::new().await;
    let mut monitor = calls_monitor("Calls", &setup.model);
    monitor["on_no_data"] = json!("keep");
    let monitor_id = create(&setup.app, monitor).await;
    setup.calls(CODEX, 3, start()).await;
    let (live, mut events) = broadcast::channel(16);

    setup.run(&live, minutes(1)).await;
    // The calls leave the range, so the group has no row, and keeps firing.
    setup.run(&live, minutes(20)).await;
    assert_eq!(
        drained(&mut events),
        [(json!("firing"), stream(CODEX), json!(3.0))]
    );
    assert_eq!(listed(&setup.app, &monitor_id).await[0].0, "firing");
    // One call comes back under the threshold, and the alert resolves.
    setup.calls(CODEX, 1, minutes(25)).await;
    setup.run(&live, minutes(26)).await;
    assert_eq!(
        drained(&mut events),
        [(json!("resolved"), stream(CODEX), json!(3.0))]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_monitor_that_alerts_on_no_data_fires_while_its_query_returns_no_row() {
    let setup = Setup::new().await;
    let mut monitor = calls_monitor("Calls", &setup.model);
    monitor["on_no_data"] = json!("alert");
    monitor["trigger_after_runs"] = json!(2);
    monitor["trigger_from_runs"] = json!(2);
    let monitor_id = create(&setup.app, monitor).await;
    let (live, mut events) = broadcast::channel(16);

    // Two empty runs of two fire the no-data alert; a row back resolves it.
    setup.run(&live, minutes(1)).await;
    let no_data = |kind: &str| (json!(kind), json!(null), json!(null));
    assert_eq!(listed(&setup.app, &monitor_id).await, [no_data("pending")]);
    setup.run(&live, minutes(2)).await;
    setup.calls(CODEX, 1, minutes(2)).await;
    setup.run(&live, minutes(3)).await;
    assert_eq!(
        drained(&mut events),
        [no_data("firing"), no_data("resolved")]
    );
    let (_, _, alerts) = send(&setup.app, Method::GET, "/api/v0/alerts", None).await;
    let state = alerts["alerts"]
        .as_array()
        .expect("a list")
        .iter()
        .find(|alert| alert["monitor_id"] == monitor_id.as_str())
        .map(|alert| alert["state"].clone())
        .expect("the monitor's state");
    assert_eq!(state["target"], json!({ "kind": "no_data" }));
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_monitor_that_isnt_per_group_fires_once_at_its_furthest_group() {
    let setup = Setup::new().await;
    let mut monitor = calls_monitor("Calls", &setup.model);
    monitor["is_per_group"] = json!(false);
    let monitor_id = create(&setup.app, monitor).await;
    setup.calls(CODEX, 3, start()).await;
    setup.calls(CLAUDE, 4, start()).await;
    let (live, mut events) = broadcast::channel(16);

    setup.run(&live, minutes(1)).await;
    let firing = (json!("firing"), json!([]), json!(4.0));
    assert_eq!(drained(&mut events), std::slice::from_ref(&firing));
    assert_eq!(listed(&setup.app, &monitor_id).await, [firing]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_snoozed_monitor_resolves_its_alerts_and_runs_again_once_the_snooze_ends() {
    let setup = Setup::new().await;
    let mut monitor = calls_monitor("Calls", &setup.model);
    monitor["range_seconds"] = json!(3600);
    let monitor_id = create(&setup.app, monitor.clone()).await;
    setup.calls(CODEX, 3, start()).await;
    let (live, mut events) = broadcast::channel(16);
    setup.run(&live, minutes(1)).await;

    monitor["disabled_until"] = json!(rfc3339(minutes(10)));
    let uri = format!("/api/v0/monitors/{monitor_id}");
    assert_eq!(
        send(&setup.app, Method::PUT, &uri, Some(monitor)).await.0,
        StatusCode::OK
    );
    // Snoozed at minute 2, so its alert resolves; at minute 11 the snooze is over and it fires
    // again.
    for at in [2, 11] {
        setup.run(&live, minutes(at)).await;
    }
    assert_eq!(drained_kinds(&mut events), ["firing", "resolved", "firing"]);
}

async fn enable_daily_spend(setup: &Setup) -> String {
    setup
        .app
        .stores
        .postgres
        .install_tenant(setup.tenant)
        .await
        .expect("tenant");
    crate::api::usage_cost::seed_prices(&setup.app.stores, setup.tenant)
        .await
        .expect("prices");
    let (_, _, list) = send(&setup.app, Method::GET, "/api/v0/monitors", None).await;
    let daily = list["monitors"]
        .as_array()
        .expect("monitors")
        .iter()
        .find(|monitor| monitor["name"] == "Daily spend")
        .expect("built-in monitor")["id"]
        .as_str()
        .expect("id");
    let (status, _, body) = send(
        &setup.app,
        Method::PATCH,
        &format!("/api/v0/monitors/{daily}"),
        Some(json!({ "is_enabled": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    daily.to_owned()
}

#[tokio::test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse binds the call fields"
)]
async fn a_token_monitor_and_its_chart_read_the_same_count() {
    let setup = Setup::new().await;
    let mut monitor = calls_monitor("Tokens", &setup.model);
    monitor["query"]["metric_id"] = json!("scry.tokens");
    monitor["group_by"] = json!(["harness"]);
    let id = create(&setup.app, monitor).await;
    let daily = enable_daily_spend(&setup).await;
    let daily = daily.as_str();
    let (live, _events) = broadcast::channel(16);
    setup.run(&live, minutes(1)).await;
    for monitor in [id.as_str(), daily] {
        assert_eq!(runs(&setup.app, monitor).await, [] as [Value; 0]);
        assert_eq!(listed(&setup.app, monitor).await[0].0, "ok");
    }
    let client = client_on(&setup.database);
    client
        .query(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, served_model, output) \
        SELECT {tenant:UUID}, MD5(toString(number)), fromUnixTimestamp64Nano({at:Int64}, 'UTC'), \
        'codex.rollout', {model:String}, 5 FROM numbers(2)",
        )
        .param("tenant", setup.tenant.to_string())
        .param("at", start().timestamp_nanos_opt().expect("time"))
        .param("model", setup.model.as_str())
        .execute()
        .await
        .expect("calls");
    // A priced call before the spend monitor's one-minute delay, above its $50 threshold.
    client
        .query(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, served_model, output) \
             SELECT {tenant:UUID}, MD5('spend'), fromUnixTimestamp64Nano({at:Int64}, 'UTC'), \
                    'claude-code.transcript', 'claude-opus-5-5', 3000000",
        )
        .param("tenant", setup.tenant.to_string())
        .param("at", minutes(-1).timestamp_nanos_opt().expect("time"))
        .execute()
        .await
        .expect("priced call");
    crate::stored_tests::count_calls(&setup.app, &client, setup.tenant).await;
    setup.run(&live, minutes(1)).await;
    let spend = listed(&setup.app, daily).await;
    assert_eq!(spend[0].0, "firing", "{spend:?}");
    let alerts = listed(&setup.app, &id).await;
    let uri = format!(
        "/api/v0/metrics/scry.tokens?from={}&to={}&group_by=harness&filter=model:{}",
        rfc3339(minutes(-9)),
        rfc3339(minutes(1)),
        setup.model
    );
    let (status, _, answer) = send(&setup.app, Method::GET, &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(alerts[0].0, "firing");
    assert_eq!(alerts[0].2, json!(10.0));
    assert_eq!(alerts[0].2, answer["series"][0]["points"][0]["values"][0]);
    let pinned = format!("{uri}&table={}", answer["table"].as_str().expect("count"));
    setup
        .app
        .counters
        .get(setup.tenant)
        .expect("counter")
        .invalidate()
        .await;
    let (status, _, _) = send(&setup.app, Method::GET, &pinned, None).await;
    assert_eq!(status, StatusCode::GONE);
    setup.run(&live, minutes(6)).await;
    assert_eq!(listed(&setup.app, &id).await, alerts);
    assert_eq!(listed(&setup.app, daily).await, spend);
    for monitor in [id.as_str(), daily] {
        assert_eq!(runs(&setup.app, monitor).await.len(), 1);
    }
    crate::stored_tests::count_usage(&setup.app, setup.tenant).await;
    setup.run(&live, minutes(6)).await;
    for monitor in [id.as_str(), daily] {
        assert_eq!(runs(&setup.app, monitor).await.len(), 2);
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_monitor_reads_the_range_that_ends_its_delay_before_the_run() {
    let setup = Setup::new().await;
    let mut monitor = calls_monitor("Calls", &setup.model);
    monitor["range_seconds"] = json!(60);
    monitor["delay_seconds"] = json!(120);
    let monitor_id = create(&setup.app, monitor).await;
    setup.calls(CODEX, 3, start()).await;
    let (live, _events) = broadcast::channel(16);

    // At minute 2 the range ends at the calls, which its end excludes; at minute 3 it holds
    // them.
    setup.run(&live, minutes(2)).await;
    assert_eq!(listed(&setup.app, &monitor_id).await[0].0, "ok");
    setup.run(&live, minutes(3)).await;
    assert_eq!(listed(&setup.app, &monitor_id).await[0].0, "firing");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn every_monitors_activity_holds_its_latest_runs_and_its_firings_per_day() {
    let setup = Setup::new().await;
    let monitor_id = create(&setup.app, calls_monitor("Calls", &setup.model)).await;
    setup.calls(CODEX, 3, start()).await;
    let (live, _events) = broadcast::channel(16);
    for at in [1, 2, 20] {
        setup.run(&live, minutes(at)).await;
    }
    // Ten later runs that found no row make 13, one more than the strip holds.
    for at in 30..40 {
        let run = MonitorRunRow {
            tenant_id: setup.tenant,
            run_id: Uuid::from_u128(random()),
            monitor_id: monitor_id.parse().expect("a UUID"),
            scheduled_at: minutes(at),
            ran_at: minutes(at),
            range_start: minutes(at - 10),
            range_end: minutes(at),
            status: "ok".to_owned(),
            groups_returned: 0,
            crossing: "[]".to_owned(),
            alert_ids: Vec::new(),
            read: Some(ReadStats {
                rows_read: 0,
                bytes_read: 0,
                elapsed: Duration::from_millis(1),
            }),
            error: String::new(),
        };
        let clickhouse = &setup.app.stores.clickhouse;
        assert!(clickhouse.insert_monitor_run(&run).await.expect("inserts"));
    }
    // An alert of another group that fired 3.5 days before now, as `start` is about a day back.
    let fired_at = start() - TimeDelta::hours(60);
    execute_as_owner(
        &setup.app.stores.postgres,
        &format!(
            "INSERT INTO alerts (tenant_id, alert_id, monitor_id, group_values, severity, \
             pending_since, fired_at, resolved_at) VALUES ('{}', '{}', '{monitor_id}', '{}', \
             'critical', '{fired}', '{fired}', '{}')",
            setup.tenant,
            Uuid::from_u128(random()),
            stream(CLAUDE),
            rfc3339(fired_at + TimeDelta::hours(1)),
            fired = rfc3339(fired_at),
        ),
    )
    .await;

    let (status, _, body) = send(&setup.app, Method::GET, "/api/v0/monitors/activity", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let monitors = body["monitors"].as_array().expect("a list");
    let activity = monitors
        .iter()
        .find(|monitor| monitor["monitor_id"] == monitor_id.as_str())
        .expect("the monitor's activity");
    // The 12 newest, newest first: the ten inserted, then minute 20's, which found the calls had
    // left the range, and minute 2's, which crossed; minute 1's is the 13th.
    let runs = activity["recent_runs"].as_array().expect("a list");
    let outcomes: Vec<&Value> = runs.iter().map(|run| &run["outcome"]).collect();
    let no_data = json!({ "kind": "no_data" });
    let crossing = json!({ "kind": "crossing", "severity": "critical" });
    assert_eq!(outcomes, [[&no_data; 11].as_slice(), &[&crossing]].concat());
    let scheduled: Vec<DateTime<Utc>> = runs
        .iter()
        .map(|run| {
            let scheduled_at = run["scheduled_at"].as_str().expect("an instant");
            DateTime::parse_from_rfc3339(scheduled_at)
                .expect("RFC 3339")
                .to_utc()
        })
        .collect();
    assert!(
        scheduled.is_sorted_by(|newer, older| newer > older),
        "{scheduled:?}"
    );
    // Oldest day first: the inserted alert 3 days back, and the run's alert about a day back.
    let days: Vec<u64> = activity["daily_firing_counts"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|count| count.as_u64().expect("a count"))
        .collect();
    assert_eq!(days.len(), 7);
    assert_eq!(days[7 - 1 - 3], 1, "{days:?}");
    assert_eq!(days.iter().sum::<u64>(), 2, "{days:?}");
    // Every monitor of the tenant has its activity, the built-in ones too.
    let (_, _, list) = send(&setup.app, Method::GET, "/api/v0/monitors", None).await;
    assert_eq!(
        monitors.len(),
        list["monitors"].as_array().expect("a list").len()
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_monitors_runs_list_newest_first_with_their_alerts_and_the_next_due() {
    let setup = Setup::new().await;
    let monitor_id = create(&setup.app, calls_monitor("Calls", &setup.model)).await;
    setup.calls(CODEX, 3, start()).await;
    let (live, _events) = broadcast::channel(16);
    for at in [1, 2, 20] {
        setup.run(&live, minutes(at)).await;
    }

    let uri = format!("/api/v0/monitors/{monitor_id}/runs?limit=2");
    let (status, _, body) = send(&setup.app, Method::GET, &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, _, alerts) = send(&setup.app, Method::GET, "/api/v0/alerts", None).await;
    let alert_id = alerts["alerts"]
        .as_array()
        .expect("a list")
        .iter()
        .find(|alert| alert["monitor_id"] == monitor_id.as_str())
        .map(|alert| alert["state"]["alert_id"].clone())
        .expect("the monitor's resolved alert");
    let runs = body["runs"].as_array().expect("a list");
    assert_eq!(runs.len(), 2);
    // Newest first: at minute 20 the calls left the range; at minute 2 the group fired.
    assert_eq!(runs[0]["ran_at"], rfc3339(minutes(20)));
    // Late, the run at minute 20 was due at minute 3, when the run at minute 2 said.
    assert_eq!(runs[0]["scheduled_at"], rfc3339(minutes(3)));
    assert_eq!(runs[0]["groups_returned"], 0);
    assert_eq!(runs[0]["crossing"], json!([]));
    assert_eq!(runs[0]["alert_ids"], json!([]));
    assert_eq!(runs[1]["status"], json!({ "kind": "ok" }));
    assert_eq!(runs[1]["range_start"], rfc3339(minutes(-8)));
    assert_eq!(runs[1]["groups_returned"], 1);
    assert_eq!(
        runs[1]["crossing"],
        json!([{ "group": stream(CODEX), "severity": "critical", "value": 3.0 }])
    );
    assert_eq!(runs[1]["alert_ids"], json!([alert_id]));
    assert_eq!(body["next_run_at"], rfc3339(minutes(21)));

    // The next page holds the first run, and is the last.
    let token = body["next_page_token"].as_str().expect("a next page");
    let next = format!("/api/v0/monitors/{monitor_id}/runs?limit=2&page_token={token}");
    let (_, _, rest) = send(&setup.app, Method::GET, &next, None).await;
    assert_eq!(rest["runs"].as_array().expect("a list").len(), 1);
    assert_eq!(rest["runs"][0]["ran_at"], rfc3339(minutes(1)));
    assert_eq!(rest["next_page_token"], json!(null));

    for refused in ["limit=0", "limit=1001", "page_token=nope"] {
        let uri = format!("/api/v0/monitors/{monitor_id}/runs?{refused}");
        assert_eq!(
            send(&setup.app, Method::GET, &uri, None).await.0,
            StatusCode::BAD_REQUEST,
            "{refused}"
        );
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn sql_monitors_fire_on_the_records_they_read_with_their_parameters_and_log_each_run() {
    let setup = Setup::new().await;
    let mut threshold = calls_monitor("Threshold", &setup.model);
    threshold["query"] = json!({
        "source": "sql",
        "sql": calls_sql(&setup.model, "stream, count() AS value"),
        "parameters": [],
    });
    let threshold_id = create(&setup.app, threshold).await;
    let mut matching = calls_monitor("Match", &setup.model);
    matching["condition"] = json!({ "kind": "match", "severity": "critical" });
    matching["query"] = json!({
        "source": "sql",
        "sql": format!("{} HAVING count() >= {{least:UInt64}}", calls_sql(&setup.model, "stream")),
        "parameters": [{ "name": "least", "type": "UInt64", "value": "2", "default": "1" }],
    });
    let match_id = create(&setup.app, matching.clone()).await;
    let mut refused = calls_monitor("Refused", &setup.model);
    refused["query"] = json!({
        "source": "sql",
        "sql": "SELECT 'x' AS stream, count() AS value FROM raw_otel_logs",
        "parameters": [],
    });
    let refused_id = create(&setup.app, refused).await;
    // A placeholder with no parameter is refused on save.
    matching["name"] = json!("No parameter");
    matching["query"]["parameters"] = json!([]);
    let (status, _, problem) =
        send(&setup.app, Method::POST, "/api/v0/monitors", Some(matching)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(problem["errors"][0]["field"], "/query/sql");
    setup.calls(CODEX, 3, start()).await;
    setup.calls(CLAUDE, 1, start()).await;
    let (live, _events) = broadcast::channel(16);

    setup.run(&live, minutes(1)).await;
    // A SQL query's unit isn't known, so its alerts show plain numbers.
    assert_eq!(
        listed(&setup.app, &threshold_id).await,
        [(json!("firing"), stream(CODEX), json!(3.0))]
    );
    // Every row a match monitor's query returns fires, with no value; `least` = 2 leaves out
    // the stream with one call.
    assert_eq!(
        listed(&setup.app, &match_id).await,
        [(json!("firing"), stream(CODEX), json!(null))]
    );

    // Each run records what ClickHouse read, and a failed query ClickHouse's message.
    let runs = |monitor_id: &str| {
        let uri = format!("/api/v0/monitors/{monitor_id}/runs");
        let app = Arc::clone(&setup.app);
        async move { send(&app, Method::GET, &uri, None).await.2["runs"][0].clone() }
    };
    let ran = runs(&threshold_id).await;
    assert_eq!(ran["status"], json!({ "kind": "ok" }));
    assert!(ran["read"]["rows_read"].as_u64() >= Some(4), "{ran}");
    assert!(ran["read"]["bytes_read"].as_u64() > Some(0), "{ran}");
    let failed = runs(&refused_id).await;
    assert_eq!(failed["status"]["kind"], "query_failed");
    let error = failed["status"]["error"]
        .as_str()
        .expect("ClickHouse's message");
    assert!(error.contains("ACCESS_DENIED"), "{error}");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_preview_answers_the_rows_a_query_returns_over_a_range_and_clickhouses_refusal() {
    let setup = Setup::new().await;
    setup.calls(CODEX, 3, start()).await;
    let preview = |query: Value| {
        json!({
            "query": query,
            "range_start": rfc3339(minutes(-1)),
            "range_end": rfc3339(minutes(1)),
        })
    };
    let grouped = |query: Value, group_by: Value| {
        let mut body = preview(query);
        body["group_by"] = group_by;
        body
    };
    let uri = "/api/v0/query";

    let sql = json!({
        "source": "sql",
        "sql": calls_sql(&setup.model, "stream, count() AS n"),
        "parameters": [],
    });
    let (status, _, body) = send(&setup.app, Method::POST, uri, Some(preview(sql))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["columns"], json!(["stream", "n"]));
    assert_eq!(body["rows"], json!([[CODEX, 3]]));
    assert_eq!(body["is_truncated"], false);
    // ClickHouse's own counts of what it read.
    assert!(body["read"]["rows_read"].as_u64() >= Some(3), "{body}");
    assert!(body["read"]["bytes_read"].as_u64() > Some(0), "{body}");
    assert!(body["read"]["elapsed_ms"].is_u64(), "{body}");

    let metric = json!({
        "source": "metric",
        "metric_id": "test.calls",
        "value_name": null,
        "filters": [{ "dimension": "model", "value": setup.model }],
    });
    // A metric's rows come one per group of the dimensions the preview keeps, in the metric's
    // order, and one row over every group when it keeps none.
    let by_model_and_stream = grouped(metric.clone(), json!(["stream", "model"]));
    let (status, _, body) = send(&setup.app, Method::POST, uri, Some(by_model_and_stream)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["columns"],
        json!(["model", "stream", "samples", "value"])
    );
    assert_eq!(body["rows"], json!([[setup.model, CODEX, 3, 3.0]]));
    let (status, _, body) = send(&setup.app, Method::POST, uri, Some(preview(metric))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["columns"], json!(["samples", "value"]));
    assert_eq!(body["rows"], json!([[3, 3.0]]));

    // ClickHouse's refusal is about the caller's SQL, so it comes back as theirs; a setting the
    // reader refuses has a problem of its own.
    let setting = json!({
        "source": "sql",
        "sql": "SELECT 1 SETTINGS max_threads = 1",
        "parameters": [],
    });
    let (status, _, problem) = send(&setup.app, Method::POST, uri, Some(preview(setting))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    assert_eq!(problem["type"], "/problems/setting-refused");
    let raw = json!({ "source": "sql", "sql": "SELECT * FROM raw_otel_logs", "parameters": [] });
    let (status, _, problem) = send(&setup.app, Method::POST, uri, Some(preview(raw))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    assert_eq!(problem["errors"][0]["field"], "/query/sql");
    let message = problem["errors"][0]["message"]
        .as_str()
        .expect("ClickHouse's message");
    assert!(message.contains("ACCESS_DENIED"), "{message}");
}

/// `rows` with each number as a float, since a metric read spells a count `3.0` and SQL spells
/// it `3`.
fn as_floats(rows: &Value) -> Value {
    match rows {
        Value::Number(number) => json!(number.as_f64()),
        Value::Array(cells) => Value::Array(cells.iter().map(as_floats).collect()),
        other => other.clone(),
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_compiled_metric_query_reads_the_rows_the_metric_reads_over_the_same_range() {
    let setup = Setup::new().await;
    setup.calls(CODEX, 3, start()).await;
    setup.calls(CLAUDE, 1, start()).await;
    let filters = json!([{ "dimension": "model", "value": setup.model }]);
    for group_by in [json!(["stream"]), json!(["model", "stream"]), json!([])] {
        let (status, _, compiled) = send(
            &setup.app,
            Method::POST,
            "/api/v0/metrics/compile",
            Some(json!({
                "query": {
                    "source": "metric",
                    "metric_id": "test.calls",
                    "value_name": null,
                    "filters": filters,
                },
                "group_by": group_by,
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{compiled}");
        assert!(compiled["sql"].is_string(), "{compiled}");
        assert!(compiled.get("source").is_none(), "{compiled}");
        let range = json!({
            "range_start": rfc3339(minutes(-1)),
            "range_end": rfc3339(minutes(1)),
        });
        let read = |query: Value| {
            let mut body = range.clone();
            body["query"] = query;
            body["group_by"] = group_by.clone();
            send(&setup.app, Method::POST, "/api/v0/query", Some(body))
        };
        let (status, _, metric) = read(json!({
            "source": "metric",
            "metric_id": "test.calls",
            "value_name": null,
            "filters": filters,
        }))
        .await;
        assert_eq!(status, StatusCode::OK, "{metric}");
        let (status, _, sql) = read(sql_query(compiled)).await;
        assert_eq!(status, StatusCode::OK, "{sql}");
        assert!(
            !metric["rows"].as_array().expect("rows").is_empty(),
            "{metric}"
        );
        assert_eq!(sql["columns"], metric["columns"], "{group_by}");
        assert_eq!(
            as_floats(&sql["rows"]),
            as_floats(&metric["rows"]),
            "{group_by}"
        );
        assert_eq!(sql["is_truncated"], metric["is_truncated"], "{group_by}");
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn every_registered_metric_answers_a_monitor_and_only_sql_metrics_compile() {
    let setup = Setup::new().await;
    crate::stored_tests::count_usage(&setup.app, setup.tenant).await;
    let (status, _, list) = send(&setup.app, Method::GET, "/api/v0/metrics", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let range = json!({
        "range_start": rfc3339(minutes(-1)),
        "range_end": rfc3339(minutes(1)),
    });
    let metrics = list["metrics"].as_array().expect("metrics");
    assert!(metrics.len() > 10, "the first-party registry is empty");
    for metric in metrics {
        let id = metric["id"].as_str().expect("an id");
        // The way the editor reads a metric: its first value, grouped by the dimensions it needs.
        let value_name = match metric["values"].as_array().expect("values").as_slice() {
            [_] => Value::Null,
            [first, ..] => first["name"].clone(),
            [] => panic!("{id} has no value"),
        };
        let group_by: Vec<Value> = metric["dimensions"]
            .as_array()
            .expect("dimensions")
            .iter()
            .filter(|dimension| dimension["is_required"] == true)
            .map(|dimension| dimension["name"].clone())
            .collect();
        let (status, _, compiled) = send(
            &setup.app,
            Method::POST,
            "/api/v0/metrics/compile",
            Some(json!({
                "query": {
                    "source": "metric",
                    "metric_id": id,
                    "value_name": value_name,
                    "filters": [],
                },
                "group_by": group_by,
            })),
        )
        .await;
        let definition = setup
            .app
            .registry
            .get(&id.parse().expect("metric id"))
            .expect("registered");
        let counted = matches!(definition.source, scry_query::MetricSource::Counted(_));
        if counted {
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{id}: {compiled}");
            assert!(
                compiled["errors"][0]["message"]
                    .as_str()
                    .expect("message")
                    .contains("has no SQL")
            );
        } else {
            assert_eq!(status, StatusCode::OK, "{id}: {compiled}");
        }
        let read = |query: Value| {
            let mut body = range.clone();
            body["query"] = query;
            body["group_by"] = json!(group_by);
            send(&setup.app, Method::POST, "/api/v0/query", Some(body))
        };
        let (status, _, metric_rows) = read(json!({
            "source": "metric",
            "metric_id": id,
            "value_name": value_name,
            "filters": [],
        }))
        .await;
        assert_eq!(status, StatusCode::OK, "{id}: {metric_rows}");
        if counted {
            let mut columns = group_by.clone();
            columns.extend([json!("samples"), json!("value")]);
            assert_eq!(metric_rows["columns"], json!(columns), "{id}");
            continue;
        }
        let (status, _, sql_rows) = read(sql_query(compiled)).await;
        assert_eq!(status, StatusCode::OK, "{id}: {sql_rows}");
        assert_eq!(sql_rows["columns"], metric_rows["columns"], "{id}");
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn compiling_a_metric_query_refuses_what_the_registry_or_the_metric_refuses() {
    let setup = Setup::new().await;
    let compile = |query: Value, group_by: Value| {
        send(
            &setup.app,
            Method::POST,
            "/api/v0/metrics/compile",
            Some(json!({ "query": query, "group_by": group_by })),
        )
    };
    let metric = |metric_id: &str, value_name: Value, filters: Value| {
        json!({
            "source": "metric",
            "metric_id": metric_id,
            "value_name": value_name,
            "filters": filters,
        })
    };
    let (status, _, problem) =
        compile(metric("test.missing", json!(null), json!([])), json!([])).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{problem}");
    let sql = json!({ "source": "sql", "sql": "SELECT 1", "parameters": [] });
    let cases = [
        (sql, json!([]), "/query/source"),
        (
            metric("test.calls", json!("p95"), json!([])),
            json!([]),
            "/query/value_name",
        ),
        (
            metric(
                "test.calls",
                json!(null),
                json!([{ "dimension": "nowhere", "value": "x" }]),
            ),
            json!([]),
            "/query/filters/0/dimension",
        ),
        (
            metric("test.calls", json!(null), json!([])),
            json!(["nowhere"]),
            "/group_by/0",
        ),
        // A metric whose `billing_kind` the groups must keep.
        (
            metric("tools.attributed_cost", json!("cost_estimated"), json!([])),
            json!([]),
            "/group_by",
        ),
    ];
    for (query, group_by, field) in cases {
        let (status, _, problem) = compile(query, group_by).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
        assert_eq!(problem["errors"][0]["field"], field, "{problem}");
    }
}

/// `count` calls of `model` for `tenant` at `at`, in `database`, each from a stream of its own.
async fn insert_calls_of_streams(
    database: &DatabaseName,
    tenant: TenantId,
    model: &str,
    count: u32,
    at: DateTime<Utc>,
) {
    let ts = at.format("%Y-%m-%d %H:%M:%S%.9f");
    let rows: Vec<String> = (0..count)
        .map(|n| {
            format!(
                "('{tenant}', unhex('{:032x}'), '{ts}', 'stream.{n}', '{model}')",
                random()
            )
        })
        .collect();
    client_on(database)
        .query(&format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, served_model) VALUES {}",
            rows.join(", ")
        ))
        .execute()
        .await
        .expect("inserts the calls");
}

/// The SQL query a monitor saves for the SQL the compile route answered.
fn sql_query(mut compiled: Value) -> Value {
    compiled["source"] = json!("sql");
    compiled
}

/// `monitor` reading the SQL its metric query compiles to, under a name of its own.
async fn compiled_to_sql(app: &Arc<App>, mut monitor: Value) -> Value {
    let (status, _, compiled) = send(
        app,
        Method::POST,
        "/api/v0/metrics/compile",
        Some(json!({ "query": monitor["query"], "group_by": monitor["group_by"] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{compiled}");
    monitor["query"] = sql_query(compiled);
    monitor["name"] = json!(format!(
        "{} as SQL",
        monitor["name"].as_str().expect("a name")
    ));
    monitor
}

/// `monitor_id`'s newest run.
async fn latest_run(app: &Arc<App>, monitor_id: &str) -> Value {
    runs(app, monitor_id).await.remove(0)
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_monitor_saved_from_compiled_sql_judges_every_group_where_its_metric_monitor_judges() {
    let setup = Setup::new().await;
    let app = &setup.app;
    // Two more groups than a metric monitor's page holds (one more would be read through a page
    // of its size and one, so two tells a page from none), and a few that fire.
    let large = model();
    insert_calls_of_streams(
        &setup.database,
        setup.tenant,
        &large,
        PAGE_SIZE_MAX + 2,
        start(),
    )
    .await;
    setup.calls(CODEX, 3, start()).await;
    setup.calls(CLAUDE, 1, start()).await;
    let small_metric = calls_monitor("Small metric", &setup.model);
    let small_sql = compiled_to_sql(app, small_metric.clone()).await;
    let large_metric = calls_monitor("Large metric", &large);
    let large_sql = compiled_to_sql(app, large_metric.clone()).await;
    let small_metric = create(app, small_metric).await;
    let small_sql = create(app, small_sql).await;
    let large_metric = create(app, large_metric).await;
    let large_sql = create(app, large_sql).await;
    let (live, _events) = broadcast::channel(16);
    setup.run(&live, minutes(1)).await;

    // Both read the same groups, so both open the same alert for the stream that crosses.
    let metric = latest_run(app, &small_metric).await;
    let sql = latest_run(app, &small_sql).await;
    assert_eq!(metric["status"], json!({ "kind": "ok" }), "{metric}");
    assert_eq!(sql["status"], metric["status"], "{sql}");
    assert_eq!(sql["groups_returned"], 2);
    assert_eq!(sql["groups_returned"], metric["groups_returned"]);
    assert_eq!(sql["crossing"], metric["crossing"]);

    // A metric monitor refuses more groups than a page holds; the compiled SQL has no page, so
    // its run answers to the run's own row limit and judges every group.
    let metric = latest_run(app, &large_metric).await;
    assert_eq!(metric["status"]["kind"], "rows_unfit", "{metric}");
    let sql = latest_run(app, &large_sql).await;
    assert_eq!(sql["status"], json!({ "kind": "ok" }), "{sql}");
    assert_eq!(sql["groups_returned"], PAGE_SIZE_MAX + 2);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn an_install_monitor_is_the_first_tenants_alone_and_fires_once_for_two_tenants() {
    let setup = Setup::new().await;
    let operator = &setup.app;
    operator
        .stores
        .postgres
        .install_tenant(setup.tenant)
        .await
        .expect("inserts the tenant");
    let other_tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    add_tenant(&operator.stores.postgres, other_tenant).await;
    let other = app_on((*setup.database).clone(), other_tenant).await;

    // The install-scope monitors are the operator's alone.
    let scopes = |app: Arc<App>| async move {
        let (_, _, list) = send(&app, Method::GET, "/api/v0/monitors", None).await;
        let monitors = list["monitors"].as_array().expect("a list").clone();
        let install = monitors
            .iter()
            .filter(|m| m["origin"]["scope"] == "install")
            .count();
        (monitors.len(), install)
    };
    assert_eq!(scopes(Arc::clone(operator)).await, (26, 8));
    assert_eq!(scopes(Arc::clone(&other)).await, (18, 0));

    // The operator's "Data disk low" reads a disk metric made of the test's calls, and fires
    // once across both tenants' passes.
    let disk = MetricDef {
        id: "pipeline.data_disk_free_bytes"
            .parse()
            .expect("a valid metric id"),
        description: "The test's calls, as free bytes.".into(),
        class: DataClass::Meta,
        dimensions: Box::new([]),
        source: calls_of(&setup.model),
        values: Box::new([count_value("toFloat64(count())")]),
    };
    let registry = Registry::new([disk]).expect("unique ids");
    let operator = app_with_registry((*setup.database).clone(), setup.tenant, registry).await;
    let (_, _, list) = send(&operator, Method::GET, "/api/v0/monitors", None).await;
    let disk_id = list["monitors"]
        .as_array()
        .expect("a list")
        .iter()
        .find(|monitor| monitor["name"] == "Data disk low")
        .and_then(|monitor| monitor["id"].as_str())
        .expect("the install's disk monitor")
        .to_owned();
    // Its range ends a minute before the run.
    setup.calls(CODEX, 3, minutes(-2)).await;
    let (live, mut events) = broadcast::channel(16);

    run_pass(&operator, &live, minutes(1)).await.expect("runs");
    // Its live alert is the operator's alone, as the monitor is.
    let alerts: Vec<(Value, TenantId)> = drained_alerts(&mut events)
        .into_iter()
        .map(|(_, state, tenant)| (state["kind"].clone(), tenant))
        .collect();
    assert_eq!(alerts, [(json!("firing"), setup.tenant)]);
    assert_eq!(
        listed(&operator, &disk_id).await,
        [(json!("firing"), json!([]), json!(3.0))]
    );
    assert_eq!(listed(&other, &disk_id).await, []);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_unmapped_records_monitor_opens_an_alert_per_unmapped_kind() {
    let setup = Setup::new().await;
    setup
        .app
        .stores
        .postgres
        .install_tenant(setup.tenant)
        .await
        .expect("inserts the tenant");
    let (_, _, list) = send(&setup.app, Method::GET, "/api/v0/monitors", None).await;
    let unmapped_id = list["monitors"]
        .as_array()
        .expect("a list")
        .iter()
        .find(|monitor| monitor["name"] == "Unmapped records")
        .and_then(|monitor| monitor["id"].as_str())
        .expect("the built-in unmapped monitor")
        .to_owned();
    // Two kinds of one harness and stream, so a monitor grouped by harness alone would open one.
    let ts = minutes(-2).format("%Y-%m-%d %H:%M:%S%.9f");
    client_on(&setup.database)
        .query(&format!(
            "INSERT INTO core_pipeline_range (tenant_id, event_id, ts, stream, record_kind, \
             unmapped_count) VALUES \
             ('{tenant}', unhex('{:032x}'), '{ts}', 'claude-code.otel', 'hook_execution_complete', 2), \
             ('{tenant}', unhex('{:032x}'), '{ts}', 'claude-code.otel', 'tool_decision', 1)",
            random(),
            random(),
            tenant = setup.tenant,
        ))
        .execute()
        .await
        .expect("inserts the counts");
    let (live, _events) = broadcast::channel(16);

    setup.run(&live, minutes(1)).await;
    let group = |kind: &str| {
        json!([
            { "dimension": "harness", "value": "claude-code" },
            { "dimension": "stream", "value": "claude-code.otel" },
            { "dimension": "record_kind", "value": kind },
        ])
    };
    assert_eq!(
        listed(&setup.app, &unmapped_id).await,
        [
            (
                json!("firing"),
                group("hook_execution_complete"),
                json!(2.0)
            ),
            (json!("firing"), group("tool_decision"), json!(1.0)),
        ]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_built_in_queue_monitor_fires_on_a_filling_queue_and_resolves_once_it_drains() {
    async fn insert(database: &DatabaseName, readings: &[String]) {
        client_on(database)
            .query(&format!(
                "INSERT INTO core_scry_metric (tenant_id, event_id, ts, host, stream, metric, \
                 temporality, is_monotonic, series_start, value, metric_attributes) VALUES {}",
                readings.join(", ")
            ))
            .execute()
            .await
            .expect("inserts the readings");
    }

    let setup = Setup::new().await;
    let app = &setup.app;
    app.stores
        .postgres
        .install_tenant(setup.tenant)
        .await
        .expect("inserts the tenant");
    let (_, _, list) = send(app, Method::GET, "/api/v0/monitors", None).await;
    let queue_id = list["monitors"]
        .as_array()
        .expect("a list")
        .iter()
        .find(|monitor| monitor["name"] == "Collector queue filling")
        .and_then(|monitor| monitor["id"].as_str())
        .expect("the built-in queue monitor")
        .to_owned();
    let reading = |at: DateTime<Utc>, data_type: &str, batches: u32| {
        format!(
            "('{tenant}', unhex('{:032x}'), '{}', 'host-a', 'scry.collector', \
             '{COLLECTOR_QUEUE_SIZE}', NULL, false, NULL, {batches}, \
             map('{COLLECTOR_DATA_TYPE}', '{data_type}'))",
            random(),
            at.format("%Y-%m-%d %H:%M:%S%.9f"),
            tenant = setup.tenant,
        )
    };
    // The logs queue fills past 800 of its 1,000 batches; the traces queue doesn't, and the
    // monitor reads the fullest.
    insert(
        &setup.database,
        &[
            reading(minutes(-2), "logs", 900),
            reading(minutes(-2), "traces", 40),
        ],
    )
    .await;
    let (live, mut events) = broadcast::channel(16);

    run_pass(app, &live, minutes(1)).await.expect("runs");
    let firing = (json!("firing"), json!([]), json!(900.0));
    assert_eq!(drained(&mut events), std::slice::from_ref(&firing));
    assert_eq!(listed(app, &queue_id).await, [firing]);

    // The queue drains, and the next range's reading resolves the alert, once.
    insert(&setup.database, &[reading(minutes(3), "logs", 120)]).await;
    run_pass(app, &live, minutes(5)).await.expect("runs");
    run_pass(app, &live, minutes(6)).await.expect("runs");
    let resolved = (json!("resolved"), json!([]), json!(900.0));
    assert_eq!(drained(&mut events), std::slice::from_ref(&resolved));
    assert_eq!(listed(app, &queue_id).await, [resolved]);
}

// The readers read the site's tenant, so each feature-reader route a second tenant calls (its
// metric reads, run log and session reads) is refused rather than answered from the site's rows.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_tenant_the_readers_dont_read_has_its_feature_reader_reads_refused() {
    let setup = Setup::new().await;
    let other_tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    add_tenant(&setup.app.stores.postgres, other_tenant).await;
    let other = app_on((*setup.database).clone(), other_tenant).await;
    let monitor_id = create(&other, calls_monitor("Calls", &setup.model)).await;
    // The site's calls would cross the other tenant's threshold.
    setup.calls(CODEX, 3, start()).await;
    let session = hex_id();
    client_on(&setup.database)
        .query(&format!(
            "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness) \
             VALUES ('{}', unhex('{session}'), '{}', 'claude-code.transcript', 'claude-code')",
            setup.tenant,
            start().format("%Y-%m-%d %H:%M:%S%.9f"),
        ))
        .execute()
        .await
        .expect("inserts the site's session");
    let (live, mut events) = broadcast::channel(16);

    run_tenant(&other, &live, other_tenant, minutes(1))
        .await
        .expect("runs");
    assert_eq!(drained(&mut events), []);
    // The built-in monitors that run for every tenant are refused too; this reads the one made here.
    let statuses: Vec<String> = client_on(&setup.database)
        .query(&format!(
            "SELECT toString(status) FROM core_monitor_run \
             WHERE tenant_id = '{other_tenant}' AND monitor_id = '{monitor_id}'"
        ))
        .fetch_all()
        .await
        .expect("reads the runs");
    assert_eq!(statuses, [RunStatusKind::QueryFailed.as_str()]);

    let range = format!("from={}&to={}", rfc3339(start()), rfc3339(minutes(1)));
    for uri in [
        format!("/api/v0/monitors/{monitor_id}/runs"),
        "/api/v0/monitors/activity".to_owned(),
        format!("/api/v0/metrics/test.calls?{range}"),
        format!("/api/v0/sessions?{range}"),
        format!("/api/v0/sessions/{session}"),
        format!("/api/v0/search?q=calls&{range}"),
        format!("/api/v0/usage/sessions?{range}"),
    ] {
        let (status, _, body) = send(&other, Method::GET, &uri, None).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{uri}: {body}");
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_group_escalates_from_warning_to_critical_as_one_alert() {
    let setup = Setup::new().await;
    let mut monitor = calls_monitor("Calls", &setup.model);
    monitor["range_seconds"] = json!(3600);
    monitor["condition"]["thresholds"] = json!({
        "critical": { "value": 5.0, "resolve_at": null },
        "warning": { "value": 3.0, "resolve_at": null },
    });
    let monitor_id = create(&setup.app, monitor).await;
    setup.calls(CODEX, 3, start()).await;
    let (live, mut events) = broadcast::channel(16);
    let severities = |events: &mut broadcast::Receiver<LiveEvent>| {
        let mut severities = Vec::new();
        while let Ok(LiveEvent::Alert { alert, .. }) = events.try_recv() {
            let state = serde_json::to_value(alert.state).expect("serializes");
            severities.push((state["kind"].clone(), state["severity"].clone()));
        }
        severities
    };

    setup.run(&live, minutes(1)).await;
    setup.calls(CODEX, 2, minutes(1)).await;
    setup.run(&live, minutes(2)).await;
    assert_eq!(
        severities(&mut events),
        [
            (json!("firing"), json!("warning")),
            (json!("firing"), json!("critical"))
        ]
    );
    let (_, _, alerts) = send(&setup.app, Method::GET, "/api/v0/alerts", None).await;
    let open: Vec<&Value> = alerts["alerts"]
        .as_array()
        .expect("a list")
        .iter()
        .filter(|alert| alert["monitor_id"] == monitor_id.as_str())
        .collect();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0]["state"]["severity"], "critical");
}

/// `monitor_id`'s runs, newest first.
async fn runs(app: &Arc<App>, monitor_id: &str) -> Vec<Value> {
    let uri = format!("/api/v0/monitors/{monitor_id}/runs");
    let (status, _, body) = send(app, Method::GET, &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["runs"].as_array().expect("a list").clone()
}

/// The id of `monitor_id`'s one listed alert.
async fn alert_id(app: &Arc<App>, monitor_id: &str) -> Value {
    let (_, _, alerts) = send(app, Method::GET, "/api/v0/alerts", None).await;
    alerts["alerts"]
        .as_array()
        .expect("a list")
        .iter()
        .find(|alert| alert["monitor_id"] == monitor_id)
        .map(|alert| alert["state"]["alert_id"].clone())
        .expect("the monitor's alert")
}

/// `monitor` reading `sql`, with no parameters.
fn with_sql(mut monitor: Value, sql: &str) -> Value {
    monitor["query"] = json!({ "source": "sql", "sql": sql, "parameters": [] });
    monitor
}

#[tokio::test]
#[ignore = "needs the services"]
async fn an_edit_takes_effect_on_a_run_due_at_once() {
    let setup = Setup::new().await;
    let mut monitor = calls_monitor("Calls", &setup.model);
    monitor["every_seconds"] = json!(86_400);
    let monitor_id = create(&setup.app, monitor.clone()).await;
    let (live, _events) = broadcast::channel(16);
    setup.run(&live, minutes(1)).await;

    // A day's period, shortened to a minute, runs again on the next pass.
    monitor["every_seconds"] = json!(60);
    let uri = format!("/api/v0/monitors/{monitor_id}");
    let (status, _, body) = send(&setup.app, Method::PUT, &uri, Some(monitor)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    setup.run(&live, minutes(2)).await;
    assert_eq!(runs(&setup.app, &monitor_id).await.len(), 2);
}

/// `uri`'s change log as its actions, newest first.
async fn change_actions(app: &Arc<App>, uri: &str) -> Vec<Value> {
    let (status, _, log) = send(app, Method::GET, &format!("{uri}/changes"), None).await;
    assert_eq!(status, StatusCode::OK, "{log}");
    log["changes"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|change| change["action"].clone())
        .collect()
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_patch_turns_a_monitor_off_snoozes_and_wakes_it_and_leaves_what_a_put_saved() {
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_on(server_test_database(), tenant).await;
    let mut monitor = calls_monitor("Calls", &model());
    let monitor_id = create(&app, monitor.clone()).await;
    let uri = format!("/api/v0/monitors/{monitor_id}");

    // Off, then on, each logged under its own kind.
    let (status, _, off) = send(
        &app,
        Method::PATCH,
        &uri,
        Some(json!({ "is_enabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{off}");
    assert_eq!(off["is_enabled"], false);
    let (_, _, on) = send(
        &app,
        Method::PATCH,
        &uri,
        Some(json!({ "is_enabled": true })),
    )
    .await;
    assert_eq!(on["is_enabled"], true);

    // A PUT's edit stays through a PATCH of the switch, which reads the monitor fresh.
    monitor["every_seconds"] = json!(300);
    let (status, _, put) = send(&app, Method::PUT, &uri, Some(monitor)).await;
    assert_eq!(status, StatusCode::OK, "{put}");
    let snooze = json!({ "disabled_until": "2999-01-01T00:00:00Z" });
    let (status, _, snoozed) = send(&app, Method::PATCH, &uri, Some(snooze)).await;
    assert_eq!(status, StatusCode::OK, "{snoozed}");
    assert_eq!(snoozed["disabled_until"], "2999-01-01T00:00:00Z");
    assert_eq!(snoozed["every_seconds"], 300);
    assert_eq!(snoozed["is_enabled"], true);

    // Absent leaves the snooze; null ends it.
    let (_, _, same) = send(&app, Method::PATCH, &uri, Some(json!({}))).await;
    assert_eq!(same, snoozed);
    let (_, _, woken) = send(
        &app,
        Method::PATCH,
        &uri,
        Some(json!({ "disabled_until": null })),
    )
    .await;
    assert_eq!(woken["disabled_until"], Value::Null);

    let actions = change_actions(&app, &uri).await;
    assert_eq!(
        actions,
        [
            json!({ "kind": "woken" }),
            json!({ "kind": "snoozed", "until": "2999-01-01T00:00:00Z" }),
            json!({ "kind": "edited", "field": "every_seconds", "before": 60, "after": 300 }),
            json!({ "kind": "turned_on" }),
            json!({ "kind": "turned_off" }),
            json!({ "kind": "created" }),
        ]
    );

    // A body that names another field, or no monitor, is refused.
    let (status, _, _) = send(&app, Method::PATCH, &uri, Some(json!({ "name": "x" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let missing = format!("/api/v0/monitors/{}", Uuid::nil());
    let (status, _, _) = send(&app, Method::PATCH, &missing, Some(json!({}))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_save_of_a_monitor_deleted_since_it_was_read_is_not_found_not_a_name_conflict() {
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_on(server_test_database(), tenant).await;
    let monitor_id = create(&app, calls_monitor("Calls", &model())).await;
    let uri = format!("/api/v0/monitors/{monitor_id}");
    let (_, _, read) = send(&app, Method::GET, "/api/v0/monitors", None).await;
    let before: Monitor = serde_json::from_value(read["monitors"][0].clone()).expect("a monitor");
    assert_eq!(
        send(&app, Method::DELETE, &uri, None).await.0,
        StatusCode::NO_CONTENT
    );

    let saved = save_edit(
        &app,
        tenant,
        "test",
        before.clone(),
        NewMonitor::from(before.clone()),
    )
    .await;
    assert_eq!(saved, Err(monitor_not_found(&monitor_id)));
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_patch_of_a_built_in_monitor_keeps_its_other_fields_as_they_were() {
    let database = DedicatedDatabase::new("monitors-patch");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_on((*database).clone(), tenant).await;
    app.stores
        .postgres
        .install_tenant(tenant)
        .await
        .expect("inserts the tenant");
    let (_, _, list) = send(&app, Method::GET, "/api/v0/monitors", None).await;
    let seeded = list["monitors"][0].clone();
    let uri = format!("/api/v0/monitors/{}", seeded["id"].as_str().expect("an id"));

    let (status, _, off) = send(
        &app,
        Method::PATCH,
        &uri,
        Some(json!({ "is_enabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{off}");

    // Only the switch, and that the monitor now reads as edited, differ from scry's definition.
    let mut expected = seeded;
    expected["is_enabled"] = json!(false);
    expected["origin"]["is_edited"] = json!(true);
    assert_eq!(off, expected);
    assert_eq!(
        change_actions(&app, &uri).await,
        [json!({ "kind": "turned_off" })]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_monitor_and_its_change_log_are_written_together() {
    let setup = Setup::new().await;
    let postgres = &setup.app.stores.postgres;
    execute_as_owner(
        postgres,
        "CREATE FUNCTION refuse_write() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'refused by the test'; END $$",
    )
    .await;
    execute_as_owner(
        postgres,
        "CREATE TRIGGER refuse_change BEFORE INSERT ON monitor_changes \
         FOR EACH ROW EXECUTE FUNCTION refuse_write()",
    )
    .await;

    // The change row can't be written, so neither is the monitor.
    let monitor = calls_monitor("Calls", &setup.model);
    let (status, _, _) = send(&setup.app, Method::POST, "/api/v0/monitors", Some(monitor)).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let (_, _, list) = send(&setup.app, Method::GET, "/api/v0/monitors", None).await;
    assert_eq!(list["monitors"], json!([]));
}

#[tokio::test]
#[ignore = "needs the services"]
async fn an_alert_of_groups_a_person_changed_resolves_though_the_monitor_keeps_on_no_data() {
    let setup = Setup::new().await;
    let mut monitor = calls_monitor("Calls", &setup.model);
    monitor["on_no_data"] = json!("keep");
    let monitor_id = create(&setup.app, monitor.clone()).await;
    setup.calls(CODEX, 3, start()).await;
    let (live, mut events) = broadcast::channel(16);
    setup.run(&live, minutes(1)).await;
    assert_eq!(drained_kinds(&mut events), ["firing"]);

    // Grouped by model now, the stream's alert never returns a row.
    monitor["group_by"] = json!(["model"]);
    let uri = format!("/api/v0/monitors/{monitor_id}");
    let (status, _, body) = send(&setup.app, Method::PUT, &uri, Some(monitor)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    setup.run(&live, minutes(2)).await;
    let model = json!([{ "dimension": "model", "value": setup.model }]);
    assert_eq!(
        drained(&mut events),
        [
            (json!("resolved"), stream(CODEX), json!(3.0)),
            (json!("firing"), model.clone(), json!(3.0)),
        ]
    );
    assert_eq!(
        listed(&setup.app, &monitor_id).await,
        [(json!("firing"), model, json!(3.0))]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_failed_query_keeps_a_firing_alert_firing_and_in_its_run() {
    let setup = Setup::new().await;
    // The query fails once more than three calls arrive.
    let sql = calls_sql(
        &setup.model,
        "stream, throwIf(count() > 3, 'too many calls') + count() AS value",
    );
    let monitor_id = create(
        &setup.app,
        with_sql(calls_monitor("Calls", &setup.model), &sql),
    )
    .await;
    setup.calls(CODEX, 3, start()).await;
    let (live, mut events) = broadcast::channel(16);
    setup.run(&live, minutes(1)).await;
    assert_eq!(drained_kinds(&mut events), ["firing"]);
    let alert_id = alert_id(&setup.app, &monitor_id).await;

    setup.calls(CODEX, 2, minutes(1)).await;
    setup.run(&live, minutes(2)).await;
    assert_eq!(drained(&mut events), []);
    let failed = &runs(&setup.app, &monitor_id).await[0];
    assert_eq!(failed["status"]["kind"], "query_failed");
    assert!(
        failed["status"]["error"]
            .as_str()
            .is_some_and(|error| error.contains("too many calls")),
        "{failed}"
    );
    assert_eq!(failed["alert_ids"], json!([alert_id]));
    assert_eq!(failed["read"], json!(null));
    assert_eq!(listed(&setup.app, &monitor_id).await[0].0, "firing");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_metric_that_comes_to_refuse_a_stored_monitor_fails_its_runs_and_keeps_its_alert_firing()
{
    let setup = Setup::new().await;
    let monitor_id = create(&setup.app, calls_monitor("Calls", &setup.model)).await;
    setup.calls(CODEX, 3, start()).await;
    let (live, mut events) = broadcast::channel(16);
    setup.run(&live, minutes(1)).await;
    assert_eq!(drained_kinds(&mut events), ["firing"]);
    let alert_id = alert_id(&setup.app, &monitor_id).await;

    // A release that makes the model required refuses the monitor, which groups by stream alone.
    let mut calls = calls_metric();
    for dimension in &mut calls.dimensions {
        dimension.is_required = dimension.name.as_str() == "model";
    }
    let first_party = crate::features::registry().expect("unique ids");
    let registry = Registry::new(first_party.iter().cloned().chain([calls])).expect("unique ids");
    let app = app_with_registry((*setup.database).clone(), setup.tenant, registry).await;
    run_tenant(&app, &live, setup.tenant, minutes(2))
        .await
        .expect("runs");
    assert_eq!(drained(&mut events), []);
    let failed = &runs(&app, &monitor_id).await[0];
    assert_eq!(failed["status"]["kind"], "query_failed");
    assert!(
        failed["status"]["error"]
            .as_str()
            .is_some_and(|error| error.contains("must keep its dimension `model`")),
        "{failed}"
    );
    assert_eq!(failed["alert_ids"], json!([alert_id]));
    assert_eq!(
        listed(&app, &monitor_id).await,
        [(json!("firing"), stream(CODEX), json!(3.0))]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn rows_that_share_a_group_record_rows_unfit_and_leave_the_monitors_alert() {
    let setup = Setup::new().await;
    // One row per stream and minute: two once a stream's calls span two minutes.
    let sql = format!(
        "{} , toStartOfMinute(ts)",
        calls_sql(&setup.model, "stream, count() AS value")
    );
    let monitor_id = create(
        &setup.app,
        with_sql(calls_monitor("Calls", &setup.model), &sql),
    )
    .await;
    setup.calls(CODEX, 3, start()).await;
    let (live, mut events) = broadcast::channel(16);
    setup.run(&live, minutes(1)).await;
    assert_eq!(drained_kinds(&mut events), ["firing"]);
    let alert_id = alert_id(&setup.app, &monitor_id).await;

    setup.calls(CODEX, 1, minutes(1)).await;
    setup.run(&live, minutes(2)).await;
    assert_eq!(drained(&mut events), []);
    let unfit = &runs(&setup.app, &monitor_id).await[0];
    assert_eq!(
        unfit["status"],
        json!({
            "kind": "rows_unfit",
            "error": "two of the query's rows fall in one group of the monitor",
        })
    );
    assert_eq!(unfit["alert_ids"], json!([alert_id]));
    assert_eq!(
        listed(&setup.app, &monitor_id).await,
        [(json!("firing"), stream(CODEX), json!(3.0))]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_failed_query_isnt_one_of_the_runs_a_trigger_counts() {
    let setup = Setup::new().await;
    // The query fails while calls are in its range, and returns no row once they leave it.
    let sql = calls_sql(
        &setup.model,
        "stream, throwIf(count() > 0, 'calls in range') + count() AS value",
    );
    let mut monitor = with_sql(calls_monitor("Calls", &setup.model), &sql);
    monitor["on_no_data"] = json!("alert");
    monitor["trigger_after_runs"] = json!(2);
    monitor["trigger_from_runs"] = json!(2);
    let monitor_id = create(&setup.app, monitor).await;
    setup.calls(CODEX, 1, start()).await;
    let (live, _events) = broadcast::channel(16);

    setup.run(&live, minutes(1)).await;
    assert_eq!(
        runs(&setup.app, &monitor_id).await[0]["status"]["kind"],
        "query_failed"
    );
    // One empty run of the two counted: pending, not firing.
    setup.run(&live, minutes(20)).await;
    assert_eq!(
        listed(&setup.app, &monitor_id).await,
        [(json!("pending"), json!(null), json!(null))]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_run_whose_rows_dont_fit_isnt_one_of_the_runs_a_trigger_counts() {
    let setup = Setup::new().await;
    // One row per stream and minute: two once a stream's calls span two minutes.
    let sql = format!(
        "{} , toStartOfMinute(ts)",
        calls_sql(&setup.model, "stream, count() AS value")
    );
    let mut monitor = with_sql(calls_monitor("Calls", &setup.model), &sql);
    monitor["on_no_data"] = json!("alert");
    monitor["trigger_after_runs"] = json!(2);
    monitor["trigger_from_runs"] = json!(2);
    let monitor_id = create(&setup.app, monitor).await;
    let (live, _events) = broadcast::channel(16);

    // An empty run, then one whose rows don't fit, then another empty one.
    setup.run(&live, minutes(1)).await;
    setup.calls(CODEX, 1, minutes(10)).await;
    setup.calls(CODEX, 1, minutes(11)).await;
    setup.run(&live, minutes(12)).await;
    assert_eq!(
        runs(&setup.app, &monitor_id).await[0]["status"]["kind"],
        "rows_unfit"
    );
    // Both empty runs are the two counted: the no-data alert fires.
    setup.run(&live, minutes(31)).await;
    assert_eq!(
        listed(&setup.app, &monitor_id).await,
        [(json!("firing"), json!(null), json!(null))]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_refused_alert_write_sends_nothing_and_leaves_the_alert_firing_in_its_run() {
    let setup = Setup::new().await;
    let mut monitor = calls_monitor("Calls", &setup.model);
    monitor["range_seconds"] = json!(3600);
    monitor["condition"]["thresholds"] = json!({
        "critical": { "value": 5.0, "resolve_at": null },
        "warning": { "value": 3.0, "resolve_at": null },
    });
    let monitor_id = create(&setup.app, monitor).await;
    setup.calls(CODEX, 3, start()).await;
    let (live, mut events) = broadcast::channel(16);
    setup.run(&live, minutes(1)).await;
    assert_eq!(drained_kinds(&mut events), ["firing"]);
    let alert_id = alert_id(&setup.app, &monitor_id).await;

    // Every update of an alert fails from here.
    let postgres = &setup.app.stores.postgres;
    execute_as_owner(
        postgres,
        "CREATE FUNCTION refuse_write() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'refused by the test'; END $$",
    )
    .await;
    execute_as_owner(
        postgres,
        "CREATE TRIGGER refuse_update BEFORE UPDATE ON alerts \
         FOR EACH ROW EXECUTE FUNCTION refuse_write()",
    )
    .await;

    // The group crosses critical, but its new level isn't written, so nothing is sent.
    setup.calls(CODEX, 2, minutes(1)).await;
    setup.run(&live, minutes(2)).await;
    assert_eq!(drained(&mut events), []);
    let escalated = &runs(&setup.app, &monitor_id).await[0];
    assert_eq!(escalated["status"], json!({ "kind": "write_failed" }));
    assert_eq!(escalated["alert_ids"], json!([alert_id]));

    // The calls leave the range, but the resolution isn't written, so the alert still fires.
    setup.run(&live, minutes(70)).await;
    assert_eq!(drained(&mut events), []);
    let unresolved = &runs(&setup.app, &monitor_id).await[0];
    assert_eq!(unresolved["status"], json!({ "kind": "write_failed" }));
    assert_eq!(unresolved["alert_ids"], json!([alert_id]));
}

/// When monitor `monitor_id`'s definition was last written.
async fn updated_at(setup: &Setup, monitor_id: Uuid) -> DateTime<Utc> {
    let monitors: Vec<StoredMonitor> = setup
        .app
        .stores
        .postgres
        .fetch(setup.tenant, &monitors_query())
        .await
        .expect("reads the monitors");
    monitors
        .into_iter()
        .find(|stored| stored.monitor.id == monitor_id)
        .map(|stored| stored.updated_at)
        .expect("the monitor")
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_claim_moves_a_run_on_only_from_the_due_time_it_read() {
    let setup = Setup::new().await;
    let monitor_id: Uuid = create(&setup.app, calls_monitor("Calls", &setup.model))
        .await
        .parse()
        .expect("a UUID");
    let updated_at = updated_at(&setup, monitor_id).await;
    let postgres = &setup.app.stores.postgres;
    let claim = |due_at: i64, next_at: i64| {
        claim_statement(
            setup.tenant,
            monitor_id,
            updated_at,
            minutes(due_at),
            minutes(next_at),
        )
    };
    let claimed = |statement| async move {
        postgres
            .execute(setup.tenant, &statement)
            .await
            .expect("claims")
    };

    // The first claim of the run due at minute 1 moves it on; a second runner's, which read the
    // same due time, finds it moved and claims nothing.
    assert_eq!(claimed(claim(1, 2)).await, 1);
    assert_eq!(claimed(claim(1, 3)).await, 0);
    assert_eq!(claimed(claim(2, 3)).await, 1);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_claim_read_before_an_edit_claims_nothing() {
    let setup = Setup::new().await;
    let mut monitor = calls_monitor("Calls", &setup.model);
    monitor["every_seconds"] = json!(86_400);
    let monitor_id: Uuid = create(&setup.app, monitor.clone())
        .await
        .parse()
        .expect("a UUID");
    let uri = format!("/api/v0/monitors/{monitor_id}");
    let postgres = &setup.app.stores.postgres;
    let claimed = |updated_at, due_at: i64, next_at: i64| async move {
        let claim = claim_statement(
            setup.tenant,
            monitor_id,
            updated_at,
            minutes(due_at),
            minutes(next_at),
        );
        postgres
            .execute(setup.tenant, &claim)
            .await
            .expect("claims")
    };
    let edit = |every_seconds: u32| {
        let mut edited = monitor.clone();
        edited["every_seconds"] = json!(every_seconds);
        async {
            let (status, _, body) = send(&setup.app, Method::PUT, &uri, Some(edited)).await;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
    };

    // A pass reads the monitor before its first run, and an edit lands before the pass claims
    // the run: the claim of the definition it read claims nothing.
    let created_at = updated_at(&setup, monitor_id).await;
    edit(60).await;
    assert_eq!(claimed(created_at, 1, 1441).await, 0);

    // The same once the monitor has a schedule, which the edit drops.
    let edited_at = updated_at(&setup, monitor_id).await;
    assert_eq!(claimed(edited_at, 1, 2).await, 1);
    edit(120).await;
    assert_eq!(claimed(edited_at, 2, 3).await, 0);

    // A pass that reads the edited monitor claims its run.
    let reedited_at = updated_at(&setup, monitor_id).await;
    assert_eq!(claimed(reedited_at, 2, 4).await, 1);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_metric_query_past_its_timeout_is_given_up() {
    let setup = Setup::new().await;
    // A second per row read, past the query's timeout.
    let slow = MetricDef {
        id: "test.slow".parse().expect("a valid metric id"),
        description: "Model calls, slowly.".into(),
        class: DataClass::Meta,
        dimensions: Box::new([]),
        source: calls_of(&setup.model),
        values: Box::new([count_value("toFloat64(sum(sleepEachRow(1)) + count())")]),
    };
    setup.calls(CODEX, 1, start()).await;
    let range = scry_query::TimeRange::new(minutes(-1), minutes(1)).expect("a range");
    let source = Source::Metric(MetricSource {
        usage: std::sync::OnceLock::new(),
        metric: &slow,
        value: &slow.values[0],
        filters: Box::new([]),
        group_by: Box::new([]),
    });
    let limits = scry_store::server::mcp::SqlLimits {
        timeout: std::time::Duration::from_millis(200),
        ..PREVIEW_LIMITS
    };
    let answer = query_answer(&setup.app, &source, setup.tenant, range, limits).await;
    assert!(
        matches!(answer, Err(QueryError::MetricTimedOut(timeout)) if timeout == limits.timeout),
        "{answer:?}"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn an_earlier_run_whose_crossing_groups_dont_parse_isnt_counted() {
    let setup = Setup::new().await;
    let mut monitor = calls_monitor("Calls", &setup.model);
    monitor["trigger_after_runs"] = json!(2);
    monitor["trigger_from_runs"] = json!(2);
    let monitor_id: Uuid = create(&setup.app, monitor).await.parse().expect("a UUID");
    // A run an older runner logged, its crossing groups without a severity.
    let older = MonitorRunRow {
        tenant_id: setup.tenant,
        run_id: Uuid::from_u128(random()),
        monitor_id,
        scheduled_at: minutes(0),
        ran_at: minutes(0),
        range_start: minutes(-10),
        range_end: minutes(0),
        status: "ok".to_owned(),
        groups_returned: 1,
        crossing: json!([{ "group": stream(CODEX), "value": 3.0 }]).to_string(),
        alert_ids: Vec::new(),
        read: Some(ReadStats {
            rows_read: 1,
            bytes_read: 1,
            elapsed: Duration::from_millis(1),
        }),
        error: String::new(),
    };
    assert!(
        setup
            .app
            .stores
            .clickhouse
            .insert_monitor_run(&older)
            .await
            .expect("inserts")
    );
    setup.calls(CODEX, 3, start()).await;
    let (live, _events) = broadcast::channel(16);

    // The run goes on, counting only its own crossing: one of the two the trigger needs.
    setup.run(&live, minutes(1)).await;
    assert_eq!(
        listed(&setup.app, &monitor_id.to_string()).await,
        [(json!("pending"), stream(CODEX), json!(3.0))]
    );
}
