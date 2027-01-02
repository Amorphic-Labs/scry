//! The web dev server's copy of the server's catalogs, `web/apps/app/dev-data/catalog/`, held to
//! what this build's server answers: the metric registry, the reader's SQL schema, the built-in
//! monitors, the seed prices and the pipeline's cursors and normalizer inputs. `just dev-catalog`
//! writes them; otherwise each committed file is compared with the answer as JSON values, since
//! Oxfmt formats the committed files.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use scry_connector_scry::Scry;
use scry_connector_t3code::T3Code;
use scry_harness_antigravity::Antigravity;
use scry_harness_claude_code::ClaudeCode;
use scry_harness_codex::Codex;
use scry_harness_grok_build::GrokBuild;
use scry_pipeline::Harness;
use scry_query::test_util::time_zones;
use scry_schema::TenantId;
use scry_store::test_util::{DedicatedDatabase, random};
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tower::ServiceExt as _;
use uuid::Uuid;

use crate::api::pipeline_health::stream_roles;
use crate::metrics::MetricList;
use crate::pipeline::CursorPass;
use crate::stored_tests::{app_with, host, stores_on};
use crate::{App, LoopSet, Roles, router};

/// Where the catalogs are committed.
const CATALOG_DIR: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../web/apps/app/dev-data/catalog"
);

/// Set by `just dev-catalog`, which writes the catalogs instead of comparing them.
const WRITE_VAR: &str = "SCRY_WRITE_DEV_CATALOG";

/// The time zones the dev server's metric list offers: an install's first zone, then zones east
/// and west of it, so the zone picker has a choice.
const DEV_TIME_ZONES: [&str; 4] = ["UTC", "America/Los_Angeles", "Europe/Lisbon", "Asia/Tokyo"];

/// The roles an install's `scry up` runs (`crates/cli/src/up.rs`'s `harnesses` and `connectors`):
/// a role added there is added here, or the dev server's pipeline lacks it. Both quota checks are
/// on, as the dev server's data holds their readings.
fn roles() -> Roles {
    Roles {
        harnesses: vec![
            Arc::new(ClaudeCode {
                can_check_quota: true,
            }),
            Arc::new(Codex {
                can_check_quota: true,
            }),
            Arc::new(Antigravity),
            Arc::new(GrokBuild),
        ],
        connectors: vec![Box::new(Scry), Box::new(T3Code)],
    }
}

/// `path`'s JSON answer from `app`, which must be 200.
async fn answer(app: &Arc<App>, path: &str) -> Value {
    let request = Request::get(path)
        .body(Body::empty())
        .expect("a valid request");
    let response = router(Arc::clone(app))
        .oneshot(request)
        .await
        .expect("the router is infallible");
    assert_eq!(response.status(), StatusCode::OK, "{path}");
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("reads the body");
    serde_json::from_slice(&body).expect("JSON")
}

/// Every seed price, without its database-assigned id, in a total order of its other fields.
async fn fetch_seed_prices(app: &Arc<App>) -> Value {
    let mut prices = Vec::new();
    let mut path = "/api/v0/prices?limit=1000".to_owned();
    loop {
        let page = answer(app, &path).await;
        let items = page["items"].as_array().expect("a page of prices");
        prices.extend(
            items
                .iter()
                .filter(|price| price["origin"] == "seed")
                .map(|price| {
                    let mut price = price.clone();
                    price
                        .as_object_mut()
                        .expect("a price is an object")
                        .remove("id");
                    price
                }),
        );
        let Some(token) = page["next_page_token"].as_str() else {
            break;
        };
        path = format!("/api/v0/prices?limit=1000&page_token={token}");
    }
    prices.sort_by_key(|price| {
        [
            "model",
            "bucket",
            "speed",
            "service_tier",
            "region",
            "prompt_tier",
            "effective_from",
        ]
        .map(|field| price[field].to_string())
    });
    Value::Array(prices)
}

/// The pipeline's running cursors and normalizer inputs as `GET /pipeline/lag` names them (it lists
/// a cursor only once its row is stored, which a fresh database has none of), and every stream a
/// harness declares or a normalizer reads, with the role its harness declares, null for a
/// connector's.
fn pipeline(app: &App, harnesses: &[Arc<dyn Harness>]) -> Value {
    let mut cursors: Vec<_> = app
        .running
        .iter()
        .map(|key| {
            (
                key.consumer().into_owned(),
                key.version(),
                key.source_table().to_owned(),
                CursorPass::from(key.pass()),
            )
        })
        .collect();
    cursors.sort_unstable();
    let cursors: Vec<Value> = cursors
        .into_iter()
        .map(|(consumer, version, table, pass)| {
            json!({ "consumer": consumer, "version": version, "table": table, "pass": pass })
        })
        .collect();
    let roles = stream_roles(harnesses.iter().map(|harness| &**harness), &host().roots);
    let read: BTreeSet<&str> = app
        .normalizer_inputs
        .iter()
        .flat_map(|input| input.streams.iter().map(|stream| &**stream))
        .collect();
    let mut streams: BTreeMap<&str, Value> = read
        .into_iter()
        .map(|stream| (stream, Value::Null))
        .collect();
    streams.extend(
        roles
            .iter()
            .map(|(stream, role)| (stream.as_str(), json!(role))),
    );
    json!({
        "cursors": cursors,
        "normalizer_inputs": app.normalizer_inputs,
        "streams": streams
            .into_iter()
            .map(|(stream, role)| json!({ "stream": stream, "role": role }))
            .collect::<Vec<_>>(),
    })
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_dev_catalog_is_what_the_server_answers() {
    let database = DedicatedDatabase::new("dev-catalog");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let mut app = app_with(
        Arc::new(stores_on((*database).clone()).await),
        tenant,
        crate::features::registry().expect("valid definitions"),
    );
    app.stores
        .postgres
        .install_tenant(tenant)
        .await
        .expect("inserts the tenant");
    crate::api::usage_cost::seed_prices(&app.stores, tenant)
        .await
        .expect("seeds the prices");

    // The loops `scry up` starts, which name the pipeline's cursors and normalizer inputs.
    let Roles {
        harnesses,
        connectors,
    } = roles();
    let loops = LoopSet::new(
        &harnesses,
        &connectors,
        &broadcast::channel(1).0,
        crate::ServerConfig::default().pass_blocks_max,
        &app.counters,
    );
    let state = Arc::get_mut(&mut app).expect("one owner");
    state.running = crate::running_cursors(&loops.scans, &loops.cursors);
    state.normalizer_inputs = loops.normalizer_inputs();

    let metrics = MetricList::new(&app.registry, &time_zones(&DEV_TIME_ZONES));
    let monitors = answer(&app, "/api/v0/monitors").await["monitors"]
        .as_array()
        .expect("a monitor list")
        .iter()
        .filter(|monitor| monitor["origin"]["kind"] == "builtin")
        .cloned()
        .collect();
    let catalogs = [
        (
            "metrics.json",
            serde_json::to_value(metrics).expect("serializes"),
        ),
        ("schema.json", answer(&app, "/api/v0/schema").await),
        ("monitors.json", Value::Array(monitors)),
        ("prices.json", fetch_seed_prices(&app).await),
        ("pipeline.json", pipeline(&app, &harnesses)),
    ];

    let dir = Path::new(CATALOG_DIR);
    if std::env::var_os(WRITE_VAR).is_some() {
        for (file, catalog) in catalogs {
            let text = serde_json::to_string_pretty(&catalog).expect("serializes");
            fs::write(dir.join(file), text + "\n").expect("writes the catalog");
        }
        return;
    }
    for (file, catalog) in catalogs {
        let committed: Value =
            serde_json::from_slice(&fs::read(dir.join(file)).expect("reads the committed catalog"))
                .expect("valid JSON");
        assert!(
            committed == catalog,
            "web/apps/app/dev-data/catalog/{file} is stale: run `just dev-catalog`"
        );
    }
}
