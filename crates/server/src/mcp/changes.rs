//! The `list_change_markers` tool, answering as `GET /api/v0/changes` does: the harness versions
//! and models hosts switched to in a range.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use rmcp::model::{JsonObject, Tool};
use scry_feature_changes::CHANGES_MAX;
use scry_query::{Registry, TimeZones};

use super::answer::{Answer, Listed, range_param};
use super::tools::{
    known_arguments, list_range, output_schema, parameters_schema, read_only_hints, tool,
};
use crate::api::Params;
use crate::api::changes::{self, ChangeMarkerList, ChangeMarkersParams};
use crate::caller::Caller;
use crate::features::USAGE_PATH;
use crate::{App, Problem};

/// The name of the tool that lists a range's change markers.
pub(super) const LIST_CHANGE_MARKERS: &str = "list_change_markers";

/// `list_change_markers`' description and arguments: `GET /api/v0/changes`' parameters.
pub(super) fn list_change_markers_tool(_registry: &Registry, _time_zones: &TimeZones) -> Tool {
    tool(
        LIST_CHANGE_MARKERS,
        format!(
            "Lists the harness versions and models hosts switched to in a range, the earliest \
             first, at most {CHANGES_MAX}, the latest when the range holds more: a host's first \
             call with a version or model in a later session than its first one, one marker per \
             harness, kind and value at the first host's switch, with every host that switched \
             and its name. A host's first session and a return to a value it used before are no \
             change; `harness` keeps one harness's markers. Read it beside a metric over the \
             same range to see whether cost, latency or failures moved after an upgrade or a new \
             model. `is_truncated` says whether the range holds more."
        ),
        parameters_schema::<changes::__path_change_markers>(),
        output_schema::<ChangeMarkerList>(),
        read_only_hints(),
    )
}

/// Lists a range's change markers, as `GET /api/v0/changes` does.
pub(super) async fn list_change_markers(
    app: &Arc<App>,
    caller: Caller,
    arguments_object: JsonObject,
) -> Result<Answer, Problem> {
    // The route's two parameter types each read their own keys of the one query string.
    let schema = parameters_schema::<changes::__path_change_markers>();
    let params: ChangeMarkersParams = known_arguments(&arguments_object, &schema)?;
    let range = list_range(&arguments_object, &schema)?;
    let app_path = format!("{USAGE_PATH}?{}", range_param(range.0));
    let Json(markers) =
        changes::change_markers(State(Arc::clone(app)), caller, Params(params), range).await?;
    Ok(Answer::new(&markers, change_markers_list()).with_app_path(app_path))
}

/// The list a cut of `list_change_markers`' answer shortens, dropping the latest first.
fn change_markers_list() -> Listed {
    Listed::Whole {
        key: "markers",
        rest: "a narrower range answers with fewer markers".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use scry_schema::TenantId;
    use scry_store::test_util::{DedicatedDatabase, id_literal_for, random};
    use serde_json::{Value, json};
    use uuid::Uuid;

    use super::*;
    use crate::mcp::tools::tests::{call, connect, linked_route_body, route_get};
    use crate::stored_tests::{app_reading, client_on};

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn list_change_markers_answers_as_the_route() {
        let database = DedicatedDatabase::new("mcp-change-markers");
        let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
        let app = app_reading((*database).clone(), tenant).await;

        // One host moves Claude Code from 1.0 to 2.0 and Codex from 0.171.0 to 0.172.0, each in a
        // later session than its first.
        let host = "00000000-0000-4000-8000-000000000001";
        let row = |event, session, ts: &str, stream: &str, version: &str| {
            format!(
                "('{tenant}', {}, '{ts}', '{host}', '{stream}', '{version}', {}, '{ts}')",
                id_literal_for(tenant, event),
                id_literal_for(tenant, session),
            )
        };
        let rows = [
            row(
                1,
                10,
                "2026-01-01 00:00:00",
                "claude-code.transcript",
                "1.0",
            ),
            row(
                2,
                11,
                "2026-01-01 12:00:00",
                "claude-code.transcript",
                "2.0",
            ),
            row(3, 12, "2026-01-01 00:00:00", "codex.rollout", "0.171.0"),
            row(4, 13, "2026-01-01 13:00:00", "codex.rollout", "0.172.0"),
        ];
        client_on(&database)
            .query(&format!(
                "INSERT INTO core_llm_call (tenant_id, event_id, ts, host, stream, \
                 harness_version, session_id, start_time) VALUES {}",
                rows.join(", ")
            ))
            .execute()
            .await
            .expect("writes the calls");

        let (from, to) = ("2026-01-01T06:00:00Z", "2026-01-02T00:00:00Z");
        let markers = format!("/api/v0/changes?from={from}&to={to}");
        let versions = |body: &Value| -> Vec<Value> {
            body["markers"]
                .as_array()
                .expect("markers")
                .iter()
                .map(|marker| marker["change"]["version"].clone())
                .collect()
        };
        let every = route_get(&app, &markers).await;
        assert_eq!(
            versions(&every),
            [json!("2.0"), json!("0.172.0")],
            "{every}"
        );
        assert_eq!(every["is_truncated"], json!(false));
        let codex = route_get(&app, &format!("{markers}&harness=codex")).await;
        assert_eq!(versions(&codex), [json!("0.172.0")], "{codex}");

        let mcp = connect(Arc::clone(&app)).await;
        let answer = call(
            &mcp,
            LIST_CHANGE_MARKERS,
            json!({ "from": from, "to": to, "harness": "codex" }),
        )
        .await;
        assert_eq!(
            linked_route_body(&answer, &format!("/usage?range={from}/{to}")),
            codex
        );
        mcp.cancel().await.expect("the client stops");
    }
}
