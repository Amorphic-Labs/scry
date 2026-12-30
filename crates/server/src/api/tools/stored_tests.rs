//! The error groups endpoint's tests against the dev stores, run with `just test-int
//! scry-server`. Each test reads as the site's tenant in a database of its own.

use std::sync::Arc;

use axum::http::StatusCode;
use scry_store::test_util::{DedicatedDatabase, TestStores, site_tenant};
use serde_json::json;

use crate::features::migration_sets;
use crate::stored_tests::{app_with, send};
use crate::{App, Stores};

/// An app on a migrated database of its own, which the returned guard drops.
async fn migrated_app(label: &str) -> (DedicatedDatabase, Arc<App>) {
    let database = DedicatedDatabase::new(label);
    let TestStores {
        clickhouse,
        postgres,
    } = TestStores::migrated((*database).clone(), &migration_sets()).await;
    let registry = crate::features::registry().expect("unique ids");
    let app = app_with(
        Arc::new(Stores {
            clickhouse,
            postgres,
        }),
        site_tenant(),
        registry,
    );
    (database, app)
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_error_groups_route_lists_nothing_for_an_empty_range_and_refuses_a_bad_actionable_flag()
{
    let (_database, app) = migrated_app("tools-error-groups").await;
    let range = "from=2026-01-01T00:00:00Z&to=2026-01-02T00:00:00Z";

    for actionable in ["", "&actionable=true", "&actionable=false"] {
        let uri = format!("/api/v0/tools/error-groups?{range}{actionable}");
        let (status, _, body) = send(&app, "GET", &uri, None).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
        assert_eq!(
            body,
            json!({ "error_groups": [], "is_truncated": false, "probe_totals": [] })
        );
    }
    let (status, _, _) = send(
        &app,
        "GET",
        &format!("/api/v0/tools/error-groups?{range}&actionable=often"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
