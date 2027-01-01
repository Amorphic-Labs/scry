//! The monitor and alert tools, each answering as the monitors route it names does: the alerts
//! and monitors with their runs and changes, and a monitor's creation, replacement and deletion.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use scry_query::{Registry, TimeZones};
use serde::Deserialize;
use serde_json::json;
use utoipa::openapi::schema::{KnownFormat, Object, ObjectBuilder, SchemaFormat, Type};
use utoipa::{PartialSchema as _, ToSchema};
use uuid::Uuid;

use super::answer::{Answer, Listed};
use super::metrics::QUERY_METRIC;
use super::sql::QUERY_SQL;
use super::tools::{
    NoArguments, arguments, empty_output_schema, no_arguments, output_schema, parameters_schema,
    read_only_hints, self_contained_schema, tool,
};
use crate::api::{DEFAULT_PAGE_LIMIT, PageLimit, PageParams, Params};
use crate::caller::Caller;
use crate::features::MONITORS_PATH;
use crate::monitors::{
    self, AlertList, Monitor, MonitorChangeList, MonitorList, MonitorPath, MonitorRunList,
    NewMonitor,
};
use crate::{App, Problem};

/// The name of the tool that lists every monitor's state.
pub(super) const LIST_ALERTS: &str = "list_alerts";

/// The name of the tool that lists the monitors.
pub(super) const LIST_MONITORS: &str = "list_monitors";

/// The name of the tool that lists a monitor's runs.
pub(super) const LIST_MONITOR_RUNS: &str = "list_monitor_runs";

/// The name of the tool that lists a monitor's changes.
pub(super) const LIST_MONITOR_CHANGES: &str = "list_monitor_changes";

/// The name of the tool that creates a monitor.
pub(super) const CREATE_MONITOR: &str = "create_monitor";

/// The name of the tool that replaces a monitor.
pub(super) const UPDATE_MONITOR: &str = "update_monitor";

/// The name of the tool that deletes a monitor.
pub(super) const DELETE_MONITOR: &str = "delete_monitor";

/// Where to read the monitors and alerts a cut drops.
const ALL_IN_APP: &str = "`app_url` shows them all";

/// The `monitor_id` argument's schema.
fn monitor_id_schema() -> Object {
    ObjectBuilder::new()
        .schema_type(Type::String)
        .format(Some(SchemaFormat::KnownFormat(KnownFormat::Uuid)))
        .description(Some(format!(
            "The monitor's id, as `{LIST_MONITORS}` lists it."
        )))
        .build()
}

/// The annotations of a tool that adds a monitor: it removes nothing, and calling it twice adds
/// two.
fn additive_hints() -> ToolAnnotations {
    ToolAnnotations::new()
        .read_only(false)
        .destructive(false)
        .idempotent(false)
}

/// The annotations of a tool that replaces or deletes a monitor: it changes what is there, and
/// calling it twice leaves what calling it once does.
fn overwrite_hints() -> ToolAnnotations {
    ToolAnnotations::new()
        .read_only(false)
        .destructive(true)
        .idempotent(true)
}

/// `list_alerts`' description and arguments.
pub(super) fn list_alerts_tool(_registry: &Registry, _time_zones: &TimeZones) -> Tool {
    tool(
        LIST_ALERTS,
        "Lists every monitor's state: one per open alert, firing first, then pending and \
         resolved, and one for each other monitor, ok, waiting, snoozed or disabled. Each names \
         its monitor, its group's dimension values and the value that crossed. Also lists live \
         waits separately. Check wait_coverage before interpreting an empty list."
            .to_owned(),
        no_arguments(),
        output_schema::<AlertList>(),
        read_only_hints(),
    )
}

/// Lists every monitor's state, as `GET /api/v0/alerts` does.
pub(super) async fn list_alerts(
    app: &Arc<App>,
    caller: Caller,
    arguments_object: JsonObject,
) -> Result<Answer, Problem> {
    let NoArguments {} = arguments(arguments_object)?;
    let Json(alerts) = monitors::list_alerts(State(Arc::clone(app)), caller).await?;
    Ok(Answer::new(
        &alerts,
        Listed::Whole {
            key: "alerts",
            rest: ALL_IN_APP.to_owned(),
        },
    )
    .with_app_path(MONITORS_PATH.to_owned()))
}

/// `list_monitors`' description and arguments.
pub(super) fn list_monitors_tool(_registry: &Registry, _time_zones: &TimeZones) -> Tool {
    tool(
        LIST_MONITORS,
        "Lists every monitor: a query scry runs on a schedule, over a registry metric or SQL \
         of its own, which fires an alert per group that crosses a threshold or per row it \
         matches. Built-in monitors can be edited and turned off but not deleted."
            .to_owned(),
        no_arguments(),
        output_schema::<MonitorList>(),
        read_only_hints(),
    )
}

/// Lists the monitors, as `GET /api/v0/monitors` does.
pub(super) async fn list_monitors(
    app: &Arc<App>,
    caller: Caller,
    arguments_object: JsonObject,
) -> Result<Answer, Problem> {
    let NoArguments {} = arguments(arguments_object)?;
    let Json(list) = monitors::list_monitors(State(Arc::clone(app)), caller).await?;
    Ok(Answer::new(
        &list,
        Listed::Whole {
            key: "monitors",
            rest: ALL_IN_APP.to_owned(),
        },
    )
    .with_app_path(MONITORS_PATH.to_owned()))
}

/// The arguments of a tool that reads a page of one monitor's runs or changes.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MonitorPageArguments {
    monitor_id: Uuid,
    limit: Option<PageLimit>,
    page_token: Option<String>,
}

impl MonitorPageArguments {
    /// The route's path and query parameters.
    fn into_params(self) -> (MonitorPath, Params<PageParams>) {
        let Self {
            monitor_id,
            limit,
            page_token,
        } = self;
        (
            MonitorPath(monitor_id),
            Params(PageParams { page_token, limit }),
        )
    }
}

/// `list_monitor_runs`' description and arguments.
pub(super) fn list_monitor_runs_tool(_registry: &Registry, _time_zones: &TimeZones) -> Tool {
    tool(
        LIST_MONITOR_RUNS,
        format!(
            "Lists a monitor's runs, newest first, a page at a time ({DEFAULT_PAGE_LIMIT} when \
             `limit` is absent), and when the next is due: each run's range, how it went, the \
             groups that crossed with their values, and what ClickHouse read."
        ),
        parameters_schema::<monitors::__path_list_runs>(),
        output_schema::<MonitorRunList>(),
        read_only_hints(),
    )
}

/// Lists a page of a monitor's runs, as `GET /api/v0/monitors/{monitor_id}/runs` does.
pub(super) async fn list_monitor_runs(
    app: &Arc<App>,
    caller: Caller,
    arguments_object: JsonObject,
) -> Result<Answer, Problem> {
    let (path, page) = arguments::<MonitorPageArguments>(arguments_object)?.into_params();
    let Json(runs) = monitors::list_runs(State(Arc::clone(app)), caller, path, page).await?;
    Ok(Answer::new(&runs, Listed::Page("runs")).with_app_path(MONITORS_PATH.to_owned()))
}

/// `list_monitor_changes`' description and arguments.
pub(super) fn list_monitor_changes_tool(_registry: &Registry, _time_zones: &TimeZones) -> Tool {
    tool(
        LIST_MONITOR_CHANGES,
        format!(
            "Lists a monitor's changes, newest first, a page at a time ({DEFAULT_PAGE_LIMIT} when \
             `limit` is absent): who created, edited, snoozed, turned off or reset it, and when, \
             with each edited field's value before and after."
        ),
        parameters_schema::<monitors::__path_list_changes>(),
        output_schema::<MonitorChangeList>(),
        read_only_hints(),
    )
}

/// Lists a page of a monitor's changes, as `GET /api/v0/monitors/{monitor_id}/changes` does.
pub(super) async fn list_monitor_changes(
    app: &Arc<App>,
    caller: Caller,
    arguments_object: JsonObject,
) -> Result<Answer, Problem> {
    let (path, page) = arguments::<MonitorPageArguments>(arguments_object)?.into_params();
    let Json(changes) = monitors::list_changes(State(Arc::clone(app)), caller, path, page).await?;
    Ok(Answer::new(&changes, Listed::Page("changes")).with_app_path(MONITORS_PATH.to_owned()))
}

/// `create_monitor`'s description and arguments.
pub(super) fn create_monitor_tool(_registry: &Registry, _time_zones: &TimeZones) -> Tool {
    tool(
        CREATE_MONITOR,
        format!(
            "Creates a monitor: a query over a registry metric or SQL that scry runs on a \
             schedule, firing an alert per group past a threshold or per row it matches. \
             `{QUERY_SQL}` and `{QUERY_METRIC}` preview what its query returns."
        ),
        self_contained_schema(json!(CreateArguments::schema())),
        output_schema::<Monitor>(),
        additive_hints(),
    )
}

/// The arguments of the tool that creates a monitor.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct CreateArguments {
    monitor: NewMonitor,
}

/// Creates a monitor, as `POST /api/v0/monitors` does.
pub(super) async fn create_monitor(
    app: &Arc<App>,
    caller: Caller,
    arguments_object: JsonObject,
) -> Result<Answer, Problem> {
    let CreateArguments { monitor } = arguments(arguments_object)?;
    let (_, _, Json(created)) =
        monitors::create_monitor(State(Arc::clone(app)), caller, Ok(Json(monitor))).await?;
    Ok(Answer::new(&created, Listed::Written).with_app_path(MONITORS_PATH.to_owned()))
}

/// `update_monitor`'s description and arguments.
pub(super) fn update_monitor_tool(_registry: &Registry, _time_zones: &TimeZones) -> Tool {
    tool(
        UPDATE_MONITOR,
        format!(
            "Replaces a monitor with `monitor`, every field of it: to change one field, pass the \
             monitor as `{LIST_MONITORS}` lists it, without `id`, `origin` and `requires_state` \
             (the id goes in `monitor_id`), with that field changed. A built-in monitor keeps \
             its query and may change only its thresholds, schedule and whether it runs."
        ),
        self_contained_schema(json!(UpdateArguments::schema())),
        output_schema::<Monitor>(),
        overwrite_hints(),
    )
}

/// The arguments of the tool that replaces a monitor.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct UpdateArguments {
    #[schema(schema_with = monitor_id_schema)]
    monitor_id: Uuid,
    monitor: NewMonitor,
}

/// Replaces a monitor, as `PUT /api/v0/monitors/{monitor_id}` does.
pub(super) async fn update_monitor(
    app: &Arc<App>,
    caller: Caller,
    arguments_object: JsonObject,
) -> Result<Answer, Problem> {
    let UpdateArguments {
        monitor_id,
        monitor,
    } = arguments(arguments_object)?;
    let Json(updated) = monitors::update_monitor(
        State(Arc::clone(app)),
        caller,
        MonitorPath(monitor_id),
        Ok(Json(monitor)),
    )
    .await?;
    Ok(Answer::new(&updated, Listed::Written).with_app_path(MONITORS_PATH.to_owned()))
}

/// `delete_monitor`'s description and arguments.
pub(super) fn delete_monitor_tool(_registry: &Registry, _time_zones: &TimeZones) -> Tool {
    tool(
        DELETE_MONITOR,
        format!(
            "Deletes a monitor and its alerts. A built-in monitor can't be deleted: turn it off \
             with `{UPDATE_MONITOR}` instead."
        ),
        self_contained_schema(json!(DeleteArguments::schema())),
        empty_output_schema(),
        overwrite_hints(),
    )
}

/// The arguments of the tool that deletes a monitor.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct DeleteArguments {
    #[schema(schema_with = monitor_id_schema)]
    monitor_id: Uuid,
}

/// Deletes a monitor, as `DELETE /api/v0/monitors/{monitor_id}` does.
pub(super) async fn delete_monitor(
    app: &Arc<App>,
    caller: Caller,
    arguments_object: JsonObject,
) -> Result<Answer, Problem> {
    let DeleteArguments { monitor_id } = arguments(arguments_object)?;
    monitors::delete_monitor(State(Arc::clone(app)), caller, MonitorPath(monitor_id)).await?;
    Ok(Answer::new(&json!({}), Listed::Written).with_app_path(MONITORS_PATH.to_owned()))
}

#[cfg(test)]
pub(super) mod tests {
    use rmcp::RoleClient;
    use rmcp::model::CallToolResult;
    use rmcp::service::RunningService;
    use scry_schema::TenantId;
    use scry_store::test_util::{DedicatedDatabase, random};
    use serde_json::Value;

    use super::*;
    use crate::mcp::tools::tests::{
        answer_fields, call, connect, linked_route_body, problem, route_get,
    };
    use crate::stored_tests::{app, app_reading};

    /// A SQL monitor named `name` that matches no row.
    pub(in crate::mcp) fn quiet_monitor(name: &str) -> Value {
        json!({
            "name": name,
            "condition": { "kind": "match", "severity": "warning" },
            "query": {
                "source": "sql",
                "sql": "SELECT 1 AS x WHERE 0",
                "parameters": [],
            },
            "group_by": [],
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

    /// The route's body in `answer`, checking that it links to the Monitors page.
    fn monitors_body(answer: &CallToolResult) -> Value {
        linked_route_body(answer, MONITORS_PATH)
    }

    #[test]
    fn update_monitor_says_to_drop_each_listed_field_a_new_monitor_refuses() {
        let registry = crate::features::registry().expect("unique ids");
        let zones = scry_query::test_util::time_zones(&["UTC"]);
        let tool = update_monitor_tool(&registry, &zones);
        let description = tool.description.expect("a description");
        let new_monitor = &tool.input_schema["$defs"]["NewMonitor"]["properties"];
        let answer = answer_fields();
        let listed = output_schema::<Monitor>();
        let refused: Vec<&String> = listed["properties"]
            .as_object()
            .expect("properties")
            .keys()
            .filter(|field| new_monitor.get(field.as_str()).is_none() && !answer.contains(field))
            .collect();
        assert_eq!(refused, ["id", "origin", "requires_state"]);
        for field in refused {
            assert!(
                description.contains(&format!("`{field}`")),
                "{field}: {description}"
            );
        }
    }

    #[test]
    fn a_page_of_runs_or_changes_takes_the_routes_parameters() {
        let registry = crate::features::registry().expect("unique ids");
        let zones = scry_query::test_util::time_zones(&["UTC"]);
        for page in [
            list_monitor_runs_tool(&registry, &zones),
            list_monitor_changes_tool(&registry, &zones),
        ] {
            let schema = &page.input_schema;
            assert_eq!(schema["required"], json!(["monitor_id"]), "{}", page.name);
            assert_eq!(
                schema["properties"]["limit"]["maximum"],
                json!(PageLimit::MAX),
                "{}",
                page.name
            );
            let description = page.description.as_deref().unwrap_or_default();
            assert!(
                description.contains(&format!("({DEFAULT_PAGE_LIMIT} when `limit` is absent)")),
                "{description}"
            );
        }
    }

    async fn client_and_app() -> (RunningService<RoleClient, ()>, Arc<App>) {
        let app = app(TenantId::from_uuid(uuid::Uuid::from_u128(random()))).await;
        (connect(Arc::clone(&app)).await, app)
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_monitor_made_listed_changed_and_deleted_through_mcp_reads_as_the_routes_say() {
        // A database of its own whose reader reads the test's tenant, which the runs route
        // checks.
        let database = DedicatedDatabase::new("mcp-monitors");
        let tenant = TenantId::from_uuid(uuid::Uuid::from_u128(random()));
        let app = app_reading((*database).clone(), tenant).await;
        let client = connect(Arc::clone(&app)).await;
        let name = format!("mcp {:08x}", random() >> 96);

        let created = monitors_body(
            &call(
                &client,
                CREATE_MONITOR,
                json!({ "monitor": quiet_monitor(&name) }),
            )
            .await,
        );
        assert_eq!(created["name"], json!(name));
        let id = created["id"].as_str().expect("an id").to_owned();

        let listed = monitors_body(&call(&client, LIST_MONITORS, json!({})).await);
        assert_eq!(listed, route_get(&app, "/api/v0/monitors").await);
        assert!(
            listed["monitors"]
                .as_array()
                .expect("a list")
                .iter()
                .any(|monitor| monitor["id"] == json!(id))
        );
        let alerts = monitors_body(&call(&client, LIST_ALERTS, json!({})).await);
        assert_eq!(alerts, route_get(&app, "/api/v0/alerts").await);

        // The monitor as listed, without `id` and `origin`, as the tool's description says.
        let mut listed_monitor = listed["monitors"]
            .as_array()
            .expect("a list")
            .iter()
            .find(|monitor| monitor["id"] == json!(id))
            .expect("the monitor")
            .clone();
        let fields = listed_monitor.as_object_mut().expect("an object");
        fields.remove("id");
        fields.remove("origin");
        fields.insert("every_seconds".to_owned(), json!(300));
        let updated = monitors_body(
            &call(
                &client,
                UPDATE_MONITOR,
                json!({ "monitor_id": id, "monitor": listed_monitor }),
            )
            .await,
        );
        assert_eq!(updated["every_seconds"], json!(300));
        assert_eq!(updated["name"], json!(name));

        let changes = monitors_body(
            &call(
                &client,
                LIST_MONITOR_CHANGES,
                json!({ "monitor_id": id, "limit": 1 }),
            )
            .await,
        );
        assert_eq!(
            changes,
            route_get(&app, &format!("/api/v0/monitors/{id}/changes?limit=1")).await
        );
        assert!(changes["next_page_token"].is_string(), "{changes}");
        let runs =
            monitors_body(&call(&client, LIST_MONITOR_RUNS, json!({ "monitor_id": id })).await);
        let mut routed_runs = route_get(&app, &format!("/api/v0/monitors/{id}/runs")).await;
        // When the next run is due moves with the clock between the two reads.
        routed_runs["next_run_at"] = runs["next_run_at"].clone();
        assert_eq!(runs, routed_runs);

        let deleted =
            monitors_body(&call(&client, DELETE_MONITOR, json!({ "monitor_id": id })).await);
        assert_eq!(deleted, json!({}));
        let gone = call(&client, DELETE_MONITOR, json!({ "monitor_id": id })).await;
        assert_eq!(problem(&gone)["type"], "/problems/not-found");
        client.cancel().await.expect("the client stops");
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_monitor_the_route_refuses_is_a_tool_error_with_the_routes_problem() {
        let (client, _app) = client_and_app().await;
        let mut refused = quiet_monitor("x");
        refused["every_seconds"] = json!(1);
        let answer = call(&client, CREATE_MONITOR, json!({ "monitor": refused })).await;
        let refusal = problem(&answer);
        assert_eq!(refusal["type"], "/problems/validation");
        assert_eq!(refusal["errors"][0]["field"], "/every_seconds");

        let unparsed = call(
            &client,
            CREATE_MONITOR,
            json!({ "monitor": { "name": "x" } }),
        )
        .await;
        assert_eq!(problem(&unparsed)["type"], "/problems/invalid-request");
        client.cancel().await.expect("the client stops");
    }
}
