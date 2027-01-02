//! The MCP service and its tool list: each tool answers through the function its REST route
//! calls, so the two can't drift.

use std::future::ready;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::time::Instant;

use axum::Router;
use axum::extract::{Request, State};
use axum::response::{IntoResponse as _, Response};
use axum::routing::any;
use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock,
    Implementation, JsonObject, ListToolsResult, PaginatedRequestParams, ServerCapabilities,
    ServerConfig, Tool, ToolAnnotations,
};
use rmcp::service::{MaybeSendFuture, RequestContext};
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use scry_query::{Registry, TimeZones};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use utoipa::{PartialSchema as _, ToSchema};

use super::answer::{Answer, AnswerFields, app_base};
use super::changes::LIST_CHANGE_MARKERS;
use super::error_groups::LIST_ERROR_GROUPS;
use super::metrics::{LIST_METRICS, QUERY_METRIC};
use super::monitors::{CREATE_MONITOR, LIST_ALERTS, LIST_MONITORS};
use super::route_hint::ROUTE_HINT;
use super::sessions::{GET_TRANSCRIPT, GET_TURN_COSTS, LIST_SESSIONS, SEARCH_MESSAGES};
use super::sql::{DESCRIBE_SCHEMA, QUERY_SQL};
use super::usage::{GET_USAGE_FIGURES, LIST_COSTLIEST_SESSIONS};
use super::{changes, error_groups, metrics, monitors, route_hint, sessions, sql, usage};
use crate::api::{ListRange, RangeParams};
use crate::caller::Caller;
use crate::counter::UsageRead;
use crate::metrics::invalid;
use crate::normalize::run_off_workers;
use crate::{App, Problem, ProblemKind};

/// What the server tells a client's model first. Its first 512 characters stand alone, since
/// Codex reads only those.
fn instructions() -> String {
    format!(
        "scry records what your coding agents did: sessions, model calls, tokens, cost, \
         latency, tools, quota and alerts. {LIST_SESSIONS}, {GET_TRANSCRIPT} and \
         {SEARCH_MESSAGES} read sessions; {LIST_METRICS} then {QUERY_METRIC} read a metric over a \
         time range; {DESCRIBE_SCHEMA} then {QUERY_SQL} answer anything else in read-only \
         ClickHouse SQL over your own rows. {LIST_ALERTS} shows what fires; {LIST_MONITORS} and \
         {CREATE_MONITOR} watch a metric or SQL. Answers carry app_url, cost, and cut when \
         shortened.\n\n\
         {ROUTE_HINT} ranks the logins a next task could run on by their quota. \
         {LIST_ERROR_GROUPS} groups a range's failures; {GET_USAGE_FIGURES} and \
         {LIST_COSTLIEST_SESSIONS} read spend over a range, and {GET_TURN_COSTS} a session's by \
         turn. {LIST_CHANGE_MARKERS} lists the harness versions and models hosts switched to. \
         Times are RFC 3339 with an offset, and a range includes `from` and excludes `to`. A \
         metric answer is a page of series: pass its `next_page_token` as `page_token` for the \
         next. An answer stops at about 80 KB: `cut` says what it dropped and how to read the \
         rest, and an answer that can't be cut is an error saying how to narrow it."
    )
}

/// How long a client may cache the tool list: it changes only when the server restarts.
const TOOL_LIST_TTL_MS: u64 = 60 * 60 * 1000;

/// The streamable HTTP endpoint's path, on the API's loopback listener.
const MCP_PATH: &str = "/mcp";

/// The streamable HTTP endpoint at [`MCP_PATH`].
pub(super) fn routes() -> Router<Arc<App>> {
    Router::new().route(MCP_PATH, any(serve))
}

/// Serves one MCP request statelessly, as the request's caller.
async fn serve(State(app): State<Arc<App>>, caller: Caller, request: Request) -> Response {
    // The sign-in is the access control; a Tailscale Service in front of the listener sends the
    // service's own name as `Host`, so rmcp's Host check would refuse every tailnet request.
    // MCP clients send no `Origin`, so refusing any keeps browsers, and DNS rebinding, out.
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .disable_allowed_hosts()
        .enforce_origin_validation();
    let base = app_base(request.headers());
    let (encoding, mut ready) = mpsc::channel(1);
    let state = Arc::clone(&app);
    let service = StreamableHttpService::new(
        move || {
            Ok(CallerTools {
                app: Arc::clone(&state),
                encoding: encoding.clone(),
                caller,
                base: base.clone(),
            })
        },
        Arc::new(NeverSessionManager::default()),
        config,
    );
    // rmcp writes the JSON envelope in handle(). Move just that part off the
    // async worker, without tying up a blocking thread waiting on a client.
    let mut handling = Box::pin(async move { service.handle(request).await.into_response() });
    tokio::select! {
        response = &mut handling => response,
        Some((usage, resume)) = ready.recv() => {
            let response = run_off_workers(move || {
                let _ = resume.send(());
                tokio::runtime::Handle::current().block_on(handling)
            }).await;
            crate::metrics::counted::complete(&app, Some(usage), response).await
                .unwrap_or_else(axum::response::IntoResponse::into_response)
        }
    }
}

/// A tool: its name, its definition, which may name the registry's metrics and the install's
/// time zones, and its call.
struct NamedTool {
    name: &'static str,
    tool: fn(&Registry, &TimeZones) -> Tool,
    call: for<'a> fn(&'a Arc<App>, Caller, JsonObject) -> ToolCall<'a>,
}

/// A tool's answer, or the problem its REST route would answer with, while it runs.
type ToolCall<'a> = Pin<Box<dyn Future<Output = Result<Answer, Problem>> + Send + 'a>>;

/// Every tool, in the order `tools/list` lists them: the order stays fixed so a client's prompt
/// cache holds.
const TOOLS: [NamedTool; 23] = [
    NamedTool {
        name: sql::DESCRIBE_SCHEMA,
        tool: sql::describe_schema_tool,
        call: |app, _, arguments| Box::pin(sql::describe_schema(app, arguments)),
    },
    NamedTool {
        name: sql::QUERY_SQL,
        tool: sql::query_sql_tool,
        call: |app, caller, arguments| Box::pin(sql::query_sql(app, caller, arguments)),
    },
    NamedTool {
        name: metrics::LIST_METRICS,
        tool: metrics::list_metrics_tool,
        call: |app, _, arguments| Box::pin(metrics::list_metrics(app, arguments)),
    },
    NamedTool {
        name: metrics::QUERY_METRIC,
        tool: metrics::query_metric_tool,
        call: |app, caller, arguments| Box::pin(metrics::query_metric(app, caller, arguments)),
    },
    NamedTool {
        name: sessions::LIST_SESSIONS,
        tool: sessions::list_sessions_tool,
        call: |app, caller, arguments| Box::pin(sessions::list_sessions(app, caller, arguments)),
    },
    NamedTool {
        name: sessions::GET_SESSION,
        tool: sessions::get_session_tool,
        call: |app, caller, arguments| Box::pin(sessions::get_session(app, caller, arguments)),
    },
    NamedTool {
        name: sessions::GET_SESSION_TREE,
        tool: sessions::get_session_tree_tool,
        call: |app, caller, arguments| Box::pin(sessions::get_session_tree(app, caller, arguments)),
    },
    NamedTool {
        name: sessions::GET_SESSION_TIMELINE,
        tool: sessions::get_session_timeline_tool,
        call: |app, caller, arguments| {
            Box::pin(sessions::get_session_timeline(app, caller, arguments))
        },
    },
    NamedTool {
        name: sessions::GET_TRANSCRIPT,
        tool: sessions::get_transcript_tool,
        call: |app, caller, arguments| Box::pin(sessions::get_transcript(app, caller, arguments)),
    },
    NamedTool {
        name: sessions::SEARCH_MESSAGES,
        tool: sessions::search_messages_tool,
        call: |app, caller, arguments| Box::pin(sessions::search_messages(app, caller, arguments)),
    },
    NamedTool {
        name: monitors::LIST_ALERTS,
        tool: monitors::list_alerts_tool,
        call: |app, caller, arguments| Box::pin(monitors::list_alerts(app, caller, arguments)),
    },
    NamedTool {
        name: monitors::LIST_MONITORS,
        tool: monitors::list_monitors_tool,
        call: |app, caller, arguments| Box::pin(monitors::list_monitors(app, caller, arguments)),
    },
    NamedTool {
        name: monitors::LIST_MONITOR_RUNS,
        tool: monitors::list_monitor_runs_tool,
        call: |app, caller, arguments| {
            Box::pin(monitors::list_monitor_runs(app, caller, arguments))
        },
    },
    NamedTool {
        name: monitors::LIST_MONITOR_CHANGES,
        tool: monitors::list_monitor_changes_tool,
        call: |app, caller, arguments| {
            Box::pin(monitors::list_monitor_changes(app, caller, arguments))
        },
    },
    NamedTool {
        name: monitors::CREATE_MONITOR,
        tool: monitors::create_monitor_tool,
        call: |app, caller, arguments| Box::pin(monitors::create_monitor(app, caller, arguments)),
    },
    NamedTool {
        name: monitors::UPDATE_MONITOR,
        tool: monitors::update_monitor_tool,
        call: |app, caller, arguments| Box::pin(monitors::update_monitor(app, caller, arguments)),
    },
    NamedTool {
        name: monitors::DELETE_MONITOR,
        tool: monitors::delete_monitor_tool,
        call: |app, caller, arguments| Box::pin(monitors::delete_monitor(app, caller, arguments)),
    },
    NamedTool {
        name: route_hint::ROUTE_HINT,
        tool: route_hint::route_hint_tool,
        call: |app, caller, arguments| Box::pin(route_hint::route_hint(app, caller, arguments)),
    },
    NamedTool {
        name: error_groups::LIST_ERROR_GROUPS,
        tool: error_groups::list_error_groups_tool,
        call: |app, caller, arguments| {
            Box::pin(error_groups::list_error_groups(app, caller, arguments))
        },
    },
    NamedTool {
        name: sessions::GET_TURN_COSTS,
        tool: sessions::get_turn_costs_tool,
        call: |app, caller, arguments| Box::pin(sessions::get_turn_costs(app, caller, arguments)),
    },
    NamedTool {
        name: usage::GET_USAGE_FIGURES,
        tool: usage::get_usage_figures_tool,
        call: |app, caller, arguments| Box::pin(usage::get_usage_figures(app, caller, arguments)),
    },
    NamedTool {
        name: usage::LIST_COSTLIEST_SESSIONS,
        tool: usage::list_costliest_sessions_tool,
        call: |app, caller, arguments| {
            Box::pin(usage::list_costliest_sessions(app, caller, arguments))
        },
    },
    NamedTool {
        name: changes::LIST_CHANGE_MARKERS,
        tool: changes::list_change_markers_tool,
        call: |app, caller, arguments| {
            Box::pin(changes::list_change_markers(app, caller, arguments))
        },
    },
];

/// The tools one caller reaches through one MCP request, answering for `caller` and linking to
/// the web app under `base`.
struct CallerTools {
    app: Arc<App>,
    caller: Caller,
    base: Option<String>,
    encoding: mpsc::Sender<(UsageRead, oneshot::Sender<()>)>,
}

impl ServerHandler for CallerTools {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("scry", env!("CARGO_PKG_VERSION")))
            .with_instructions(instructions())
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, ErrorData>> + MaybeSendFuture + '_ {
        let tools = TOOLS
            .iter()
            .map(|named| (named.tool)(&self.app.registry, &self.app.time_zones))
            .collect();
        ready(Ok(ListToolsResult::with_all_items(tools)
            .with_ttl_ms(TOOL_LIST_TTL_MS)
            .with_cache_scope(CacheScope::Private)))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let CallToolRequestParams {
            name, arguments, ..
        } = request;
        let Some(named) = TOOLS.iter().find(|named| named.name == name) else {
            return Err(ErrorData::invalid_params(
                format!("no tool is named `{name}`"),
                None,
            ));
        };
        #[expect(
            clippy::disallowed_methods,
            reason = "an answer's cost is the time its tool took"
        )]
        let started = Instant::now();
        let answer = (named.call)(&self.app, self.caller, arguments.unwrap_or_default()).await;
        let result = match answer {
            Ok(answer) if answer.usage.is_some() => {
                let usage = answer.usage.expect("counted answer");
                let base = self.base.clone();
                let elapsed = started.elapsed();
                let result =
                    run_off_workers(move || answer.into_result(base.as_deref(), elapsed)).await;
                let (resume, wait) = oneshot::channel();
                if self.encoding.send((usage, resume)).await.is_ok() {
                    let _ = wait.await;
                }
                result
            }
            Ok(answer) => answer.into_result(self.base.as_deref(), started.elapsed()),
            Err(problem) => Err(problem),
        };
        Ok(result
            .unwrap_or_else(|problem| problem_result(&problem))
            .into())
    }
}

/// A tool error carrying `problem`, the body the API would answer with, as JSON text. It has no
/// structured content, which a client would check against the tool's output schema and refuse.
fn problem_result(problem: &Problem) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(json!(problem).to_string())])
}

/// A tool's arguments, parsed as `T`; arguments that don't parse are a problem the caller can
/// correct, so the client's model sees it.
pub(super) fn arguments<T: DeserializeOwned>(arguments: JsonObject) -> Result<T, Problem> {
    serde_json::from_value(arguments.into()).map_err(|err| {
        Problem::detailed(
            ProblemKind::InvalidRequest,
            format!("the arguments don't parse: {err}"),
        )
    })
}

#[expect(
    clippy::empty_enums,
    reason = "Serde generates an empty field enum outside NoArguments"
)]
mod empty_arguments {
    use serde::Deserialize;
    use utoipa::ToSchema;

    /// The arguments of a tool that takes none.
    #[derive(Debug, Deserialize, ToSchema)]
    #[serde(deny_unknown_fields)]
    pub(in crate::mcp) struct NoArguments {}
}

pub(super) use empty_arguments::NoArguments;

/// The input schema of a tool that takes no arguments.
pub(super) fn no_arguments() -> JsonObject {
    object(json!(NoArguments::schema()))
}

/// `arguments_object` as `T`, after refusing any argument `schema`, the tool's input schema,
/// doesn't name: a route's parameter types take the keys they know and leave the rest, as its
/// query string does.
pub(super) fn known_arguments<T: DeserializeOwned>(
    arguments_object: &JsonObject,
    schema: &JsonObject,
) -> Result<T, Problem> {
    for key in arguments_object.keys() {
        schema_property(schema, key)?;
    }
    arguments(arguments_object.clone())
}

/// The list range of `arguments_object`, read as [`known_arguments`] reads it: a list route
/// reads its range beside its own parameters, from the one query string.
pub(super) fn list_range(
    arguments_object: &JsonObject,
    schema: &JsonObject,
) -> Result<ListRange, Problem> {
    let range: RangeParams = known_arguments(arguments_object, schema)?;
    ListRange::try_from(range)
}

/// The property `key` of `schema`, a tool's input schema; an invalid-request problem when the
/// schema names no such argument.
pub(super) fn schema_property<'s>(schema: &'s JsonObject, key: &str) -> Result<&'s Value, Problem> {
    schema["properties"]
        .get(key)
        .ok_or_else(|| invalid(format!("unknown parameter `{key}`")))
}

/// The JSON object `value` holds.
pub(super) fn object(value: Value) -> JsonObject {
    serde_json::from_value(value).expect("the value is an object")
}

/// A tool named `name`, taking `input` and answering `output`, both JSON Schemas.
pub(super) fn tool(
    name: &'static str,
    description: String,
    input: JsonObject,
    output: JsonObject,
    annotations: ToolAnnotations,
) -> Tool {
    Tool::new(name, description, input)
        .with_raw_output_schema(Arc::new(output))
        .with_annotations(annotations.open_world(false))
}

/// The annotations of a tool that only reads.
pub(super) fn read_only_hints() -> ToolAnnotations {
    ToolAnnotations::new().read_only(true)
}

/// The output schema of a tool that answers the API's `T` body, with the fields every answer
/// adds beside the body's own.
pub(super) fn output_schema<T: ToSchema>() -> JsonObject {
    let body = components()
        .get(&*T::name())
        .cloned()
        .expect("the document defines each body a tool answers");
    answer_schema(body)
}

/// The output schema of a tool that answers no body: the fields every answer adds alone.
pub(super) fn empty_output_schema() -> JsonObject {
    answer_schema(json!({ "type": "object", "properties": {}, "additionalProperties": false }))
}

/// `body`, an object schema, with [`AnswerFields`]' properties merged into its own, so a body
/// that admits no other property still admits them.
fn answer_schema(mut body: Value) -> JsonObject {
    // Flattened page fields produce an allOf schema. The envelope applies
    // alongside every part of that schema, leaving their required fields intact.
    if body.get("allOf").is_some() {
        body["type"] = json!("object");
        body["properties"] = json!({});
    }
    let fields = json!(AnswerFields::schema());
    let properties = body["properties"]
        .as_object_mut()
        .expect("a tool's body is an object schema");
    for (name, property) in fields["properties"].as_object().expect("properties") {
        let shadowed = properties.insert(name.clone(), property.clone());
        assert!(shadowed.is_none(), "a route's body has no `{name}`");
    }
    let required = body
        .as_object_mut()
        .expect("an object schema")
        .entry("required")
        .or_insert_with(|| json!([]));
    let required = required.as_array_mut().expect("a required list");
    required.extend(
        fields["required"]
            .as_array()
            .expect("a required list")
            .iter()
            .cloned(),
    );
    self_contained_schema(body)
}

/// Where the OpenAPI document keeps its schemas.
const COMPONENT_PREFIX: &str = "#/components/schemas/";

/// The API's OpenAPI document, as JSON.
fn document() -> &'static Value {
    static DOCUMENT: LazyLock<Value> = LazyLock::new(|| json!(crate::openapi()));
    &DOCUMENT
}

/// The OpenAPI document's schemas, by name.
fn components() -> &'static JsonObject {
    document()["components"]["schemas"]
        .as_object()
        .expect("the document has schemas")
}

/// The input schema of a tool whose arguments are the path and query parameters of the API
/// operation `P`, a route handler's utoipa path, as it declares them: each parameter a property
/// with its schema and description, the required ones required, and no other argument.
pub(super) fn parameters_schema<P: utoipa::Path>() -> JsonObject {
    let operation = json!(P::operation());
    let parameters = operation["parameters"]
        .as_array()
        .expect("the operation declares its parameters");
    let mut properties = JsonObject::new();
    let mut required = Vec::new();
    for parameter in parameters {
        let name = parameter["name"].as_str().expect("a named parameter");
        let mut schema = parameter["schema"].clone();
        if let Some(description) = parameter.get("description") {
            schema["description"] = description.clone();
        }
        if parameter["required"] == Value::Bool(true) {
            required.push(name);
        }
        properties.insert(name.to_owned(), schema);
    }
    self_contained_schema(json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    }))
}

/// `schema`, a JSON Schema, with each API component it references, and each they reference,
/// under `$defs`, so the tool's schemas share the API's types.
pub(super) fn self_contained_schema(mut schema: Value) -> JsonObject {
    let mut pending = rehome_component_refs(&mut schema);
    let mut defs = JsonObject::new();
    while let Some(name) = pending.pop() {
        if defs.contains_key(&name) {
            continue;
        }
        let mut def = components()
            .get(&name)
            .cloned()
            .expect("the document defines each component it references");
        pending.extend(rehome_component_refs(&mut def));
        defs.insert(name, def);
    }
    let mut schema = object(schema);
    if !defs.is_empty() {
        schema.insert("$defs".to_owned(), Value::Object(defs));
    }
    schema
}

/// Points each API component reference in `schema` at `$defs`, answering the names it
/// referenced.
fn rehome_component_refs(schema: &mut Value) -> Vec<String> {
    let mut names = Vec::new();
    rehome_refs(&mut names, schema);
    names
}

/// [`rehome_component_refs`]' walk, pushing each name to `names`.
fn rehome_refs(names: &mut Vec<String>, schema: &mut Value) {
    match schema {
        Value::Object(fields) => {
            if let Some(Value::String(reference)) = fields.get_mut("$ref")
                && let Some(name) = reference.strip_prefix(COMPONENT_PREFIX).map(str::to_owned)
            {
                *reference = format!("#/$defs/{name}");
                names.push(name);
            }
            for value in fields.values_mut() {
                rehome_refs(names, value);
            }
        }
        Value::Array(items) => {
            for item in items {
                rehome_refs(names, item);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

#[cfg(test)]
pub(super) mod tests {

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use rmcp::model::ErrorCode;
    use rmcp::service::RunningService;
    use rmcp::transport::StreamableHttpClientTransport;
    use rmcp::{RoleClient, ServiceExt as _};
    use scry_schema::TenantId;
    use scry_store::test_util::{random, site_tenant};
    use tokio::net::TcpListener;
    use tower::ServiceExt as _;
    use uuid::Uuid;

    use super::*;
    use crate::mcp::answer::Listed;
    use crate::mcp::monitors::tests::quiet_monitor;
    use crate::monitors::{Monitor, NewMonitor, QueryAnswerBody};
    use crate::router;
    use crate::stored_tests::{app, raw_client};

    /// Serves `app`'s router on a loopback port and connects an MCP client to its `/mcp`. The
    /// server task ends with the test's runtime.
    pub(in crate::mcp) async fn connect(app: Arc<App>) -> RunningService<RoleClient, ()> {
        let address = serve_on_loopback(app).await;
        let transport =
            StreamableHttpClientTransport::from_uri(format!("http://{address}{MCP_PATH}"));
        ().serve(transport).await.expect("the client initializes")
    }

    /// Serves `app`'s router on a loopback port, until the test's runtime ends.
    async fn serve_on_loopback(app: Arc<App>) -> std::net::SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("binds");
        let address = listener.local_addr().expect("a local address");
        tokio::spawn(async move { axum::serve(listener, router(app)).await });
        address
    }

    /// The JSON body `GET {uri}` answers on `app`, which must succeed.
    pub(in crate::mcp) async fn route_get(app: &Arc<App>, uri: &str) -> Value {
        let (status, _, body) = crate::stored_tests::send(app, "GET", uri, None).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{uri}: {body}");
        body
    }

    /// `answer`'s route body, checking that it links to the web app's `path`.
    pub(in crate::mcp) fn linked_route_body(answer: &CallToolResult, path: &str) -> Value {
        assert_eq!(answer.is_error, Some(false), "{answer:?}");
        let content = answer.structured_content.clone().expect("an answer");
        let link = content["app_url"].as_str().expect("a link");
        assert!(link.ends_with(path), "{link} doesn't end with {path}");
        route_body(content)
    }

    /// The request that calls tool `name` with `arguments`, a JSON object literal.
    pub(in crate::mcp) fn tool_call(
        name: &'static str,
        arguments: serde_json::Value,
    ) -> CallToolRequestParams {
        CallToolRequestParams::new(name).with_arguments(object(arguments))
    }

    /// The structured answer of calling tool `name` with `arguments` through `client`.
    pub(in crate::mcp) async fn call(
        client: &RunningService<RoleClient, ()>,
        name: &'static str,
        arguments: serde_json::Value,
    ) -> CallToolResult {
        client
            .call_tool(tool_call(name, arguments))
            .await
            .unwrap_or_else(|err| panic!("calls {name}: {err}"))
    }

    /// The names of the fields every answer adds, as their schema lists them.
    pub(in crate::mcp) fn answer_fields() -> Vec<String> {
        let schema = json!(AnswerFields::schema());
        let properties = schema["properties"].as_object().expect("properties");
        properties.keys().cloned().collect()
    }

    /// `answer` without the fields every MCP answer adds, which the route's body lacks.
    pub(in crate::mcp) fn route_body(mut answer: Value) -> Value {
        let fields = answer.as_object_mut().expect("an object");
        for field in answer_fields() {
            fields.remove(&field);
        }
        answer
    }

    /// The problem tool error `result` carries, read from its text as a client's model reads it.
    pub(in crate::mcp) fn problem(result: &CallToolResult) -> Value {
        assert_eq!(result.is_error, Some(true), "{result:?}");
        assert_eq!(result.structured_content, None);
        let text = &result.content[0].as_text().expect("a text block").text;
        serde_json::from_str(text).expect("a problem body")
    }

    #[test]
    fn a_tool_error_carries_its_problem_as_text_and_nothing_an_output_schema_checks() {
        let refused = Problem::detailed(ProblemKind::InvalidRequest, "no".to_owned());
        assert_eq!(problem(&problem_result(&refused)), json!(refused));
    }

    #[test]
    fn the_agent_plugin_is_listed_at_its_directory_under_its_manifests_name() {
        let parse = |file: &str| -> Value { serde_json::from_str(file).expect("parses") };
        let marketplace = parse(include_str!("../../../../.claude-plugin/marketplace.json"));
        let entry = &marketplace["plugins"][0];
        assert_eq!(entry["source"], "./plugins");
        // Codex refuses to install a plugin whose manifest name differs from its entry's.
        for manifest in [
            include_str!("../../../../plugins/.claude-plugin/plugin.json"),
            include_str!("../../../../plugins/.codex-plugin/plugin.json"),
        ] {
            assert_eq!(parse(manifest)["name"], entry["name"]);
        }
    }

    /// Two `core_llm_call` rows of `tenant` and `model` in the first hours of 2026-01-01.
    pub(in crate::mcp) async fn insert_calls(tenant: Uuid, model: &str, output: u32) {
        let sql = format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, served_model, output) \
             VALUES ('{tenant}', unhex('{:032x}'), '2026-01-01 00:10:00', 'codex.rollout', \
             unhex(repeat('01', 16)), '{model}', {output}), ('{tenant}', unhex('{:032x}'), '2026-01-01 01:10:00', \
             'claude-code.transcript', unhex(repeat('02', 16)), '{model}', {output})",
            random(),
            random()
        );
        raw_client()
            .query(&sql)
            .execute()
            .await
            .expect("inserts the calls");
    }

    #[test]
    fn a_route_parameter_type_takes_its_keys_and_an_argument_no_parameter_names_is_refused() {
        let schema = parameters_schema::<crate::api::sessions::__path_search>();
        let arguments = object(json!({ "q": "a", "from": "x", "to": "y", "limit": 5 }));
        let search: crate::api::sessions::SearchParams =
            known_arguments(&arguments, &schema).expect("known keys");
        assert_eq!(search.q, "a");
        let mut unknown = arguments;
        unknown.insert("color".to_owned(), json!("red"));
        let problem = json!(
            known_arguments::<crate::api::sessions::SearchParams>(&unknown, &schema)
                .expect_err("an unknown key")
        );
        assert_eq!(problem["detail"], "unknown parameter `color`");
    }

    #[test]
    fn the_instructions_open_with_a_paragraph_codex_reads_whole() {
        let instructions = instructions();
        let (first, _) = instructions.split_once("\n\n").expect("two paragraphs");
        assert!(first.len() <= 512, "{}", first.len());
        for tool in [
            LIST_SESSIONS,
            GET_TRANSCRIPT,
            SEARCH_MESSAGES,
            LIST_METRICS,
            QUERY_METRIC,
            DESCRIBE_SCHEMA,
            QUERY_SQL,
            LIST_ALERTS,
        ] {
            assert!(first.contains(tool), "{tool}");
        }
    }

    #[test]
    fn a_schema_carries_the_api_components_it_references_and_theirs() {
        let reference = format!("{COMPONENT_PREFIX}{}", NewMonitor::name());
        let schema = self_contained_schema(json!({
            "type": "object",
            "properties": { "monitor": { "$ref": reference } },
        }));
        assert_eq!(
            schema["properties"]["monitor"]["$ref"],
            "#/$defs/NewMonitor"
        );
        let defs = schema["$defs"].as_object().expect("defs");
        assert!(defs.contains_key("NewMonitor"));
        // NewMonitor's own references come along, and every reference resolves.
        assert!(defs.len() > 1, "{:?}", defs.keys());
        let text = serde_json::to_string(&schema).expect("JSON");
        assert!(!text.contains(COMPONENT_PREFIX));
        let names = rehome_component_refs(&mut Value::Object(schema.clone()));
        assert!(names.is_empty(), "{names:?}");
    }

    #[test]
    fn the_answer_fields_schema_lists_exactly_what_an_answer_adds() {
        let schema = json!(AnswerFields::schema());
        let answer = Answer::new(&json!({}), Listed::Written)
            .into_result(None, std::time::Duration::ZERO)
            .expect("an answer");
        let added: Vec<String> = answer
            .structured_content
            .expect("a structured answer")
            .as_object()
            .expect("an object")
            .keys()
            .cloned()
            .collect();
        let mut listed = answer_fields();
        listed.sort();
        assert_eq!(added, listed);
        let mut required: Vec<String> =
            serde_json::from_value(schema["required"].clone()).expect("a required list");
        required.sort();
        assert_eq!(required, listed);
    }

    #[test]
    fn a_closed_body_admits_the_answer_fields_beside_its_own() {
        let monitor = output_schema::<Monitor>();
        assert_eq!(monitor.get("allOf"), None);
        assert_eq!(monitor["additionalProperties"], json!(false));
        let required = monitor["required"].as_array().expect("a required list");
        for field in answer_fields()
            .into_iter()
            .chain(["id".to_owned(), "origin".to_owned()])
        {
            assert!(monitor["properties"][&field].is_object(), "{field}");
            assert!(required.contains(&json!(field)), "{field}");
        }
        // A body named otherwise in the document is found by its schema's name.
        let query = output_schema::<QueryAnswerBody>();
        assert!(query["properties"]["rows"].is_object(), "{query:?}");
        let deleted = empty_output_schema();
        assert_eq!(deleted["additionalProperties"], json!(false));
        assert!(deleted["properties"]["cut"].is_object());
    }

    #[test]
    fn every_tool_is_listed_under_the_name_it_is_called_by_with_both_schemas() {
        let registry = crate::features::registry().expect("unique ids");
        let zones = scry_query::test_util::time_zones(&["UTC", "America/Los_Angeles"]);
        let names: Vec<&str> = TOOLS.iter().map(|named| named.name).collect();
        assert_eq!(
            names,
            [
                "describe_schema",
                "query_sql",
                "list_metrics",
                "query_metric",
                "list_sessions",
                "get_session",
                "get_session_tree",
                "get_session_timeline",
                "get_transcript",
                "search_messages",
                "list_alerts",
                "list_monitors",
                "list_monitor_runs",
                "list_monitor_changes",
                "create_monitor",
                "update_monitor",
                "delete_monitor",
                "route_hint",
                "list_error_groups",
                "get_turn_costs",
                "get_usage_figures",
                "list_costliest_sessions",
                "list_change_markers",
            ]
        );
        for named in &TOOLS {
            let tool = (named.tool)(&registry, &zones);
            assert_eq!(tool.name, named.name);
            let output = tool.output_schema.expect("an output schema");
            for field in answer_fields() {
                let required = output["required"].as_array().expect("a required list");
                assert!(required.contains(&json!(field)), "{}: {field}", named.name);
            }
            let annotations = tool.annotations.expect("annotations");
            assert_eq!(annotations.open_world_hint, Some(false), "{}", named.name);
            let is_write = matches!(
                named.name,
                "create_monitor" | "update_monitor" | "delete_monitor"
            );
            assert_eq!(
                annotations.read_only_hint,
                Some(!is_write),
                "{}",
                named.name
            );
        }
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn the_tool_list_is_cached_privately_in_its_fixed_order() {
        let app = app(TenantId::from_uuid(Uuid::from_u128(random()))).await;
        let client = connect(app).await;
        let listed = client.list_tools(None).await.expect("lists the tools");
        let names: Vec<&str> = listed.tools.iter().map(|tool| tool.name.as_ref()).collect();
        let expected: Vec<&str> = TOOLS.iter().map(|named| named.name).collect();
        assert_eq!(names, expected);
        assert_eq!(listed.ttl_ms, Some(TOOL_LIST_TTL_MS));
        assert_eq!(listed.cache_scope, Some(CacheScope::Private));
        let info = client.peer_info().expect("the server's info");
        assert_eq!(info.instructions, Some(instructions()));
        client.cancel().await.expect("the client stops");
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn an_unknown_tool_is_a_protocol_error() {
        let client = connect(app(TenantId::from_uuid(Uuid::from_u128(random()))).await).await;
        for name in ["scry.tokens", "not a tool"] {
            let refused = client.call_tool(tool_call(name, json!({}))).await;
            assert!(
                matches!(&refused, Err(rmcp::ServiceError::McpError(error))
                    if error.code == ErrorCode::INVALID_PARAMS && error.message.contains(name)),
                "{name}: {refused:?}"
            );
        }
        client.cancel().await.expect("the client stops");
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_request_through_another_host_name_is_served_and_one_from_a_browser_refused() {
        // A Tailscale Service sends its own name as `Host`; a browser sends an `Origin`.
        let app = app(TenantId::from_uuid(Uuid::from_u128(random()))).await;
        let initialize = |origin: Option<&str>| {
            let mut request = Request::post(MCP_PATH)
                .header("host", "scry.example.com")
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream");
            if let Some(origin) = origin {
                request = request.header("origin", origin);
            }
            request
                .body(Body::from(
                    r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#,
                ))
                .expect("a valid request")
        };
        let status = |request: Request<Body>| {
            let app = Arc::clone(&app);
            async move {
                router(app)
                    .oneshot(request)
                    .await
                    .expect("the router is infallible")
                    .status()
            }
        };
        assert_eq!(status(initialize(None)).await, StatusCode::OK);
        assert_eq!(
            status(initialize(Some("https://evil.example"))).await,
            StatusCode::FORBIDDEN
        );
    }

    /// What `npx` with `arguments` printed, and whether it succeeded. The packages are pinned,
    /// and the Inspector needs Node ^22.23.4, ^24.22.1 or >=26.12.1: CI runs the repo's pinned
    /// Node, `devEngines.runtime` in `web/package.json`.
    async fn npx(arguments: &[&str]) -> std::process::Output {
        tokio::process::Command::new("npx")
            .arg("--yes")
            .args(arguments)
            // A shifted clock would find the npm registry's certificate expired.
            .env_remove("LD_PRELOAD")
            .output()
            .await
            .expect("runs npx, which comes with Node")
    }

    // The suite's other scenarios call tools only its fixture server has; its localhost-origin
    // check is expected to fail, since scry refuses any request with an `Origin`.
    #[tokio::test]
    #[ignore = "needs the services"]
    async fn the_conformance_scenarios_for_any_server_pass() {
        let address = serve_on_loopback(app(site_tenant()).await).await;
        let url = format!("http://{address}{MCP_PATH}");
        for scenario in [
            "server-initialize",
            "ping",
            "tools-list",
            "dns-rebinding-protection",
        ] {
            let output = npx(&[
                "@modelcontextprotocol/conformance@0.1.16",
                "server",
                "--url",
                &url,
                "--scenario",
                scenario,
            ])
            .await;
            let output = String::from_utf8_lossy(&output.stdout);
            let expected = if scenario == "dns-rebinding-protection" {
                "Passed: 1/2, 1 failed"
            } else {
                "Passed: 1/1, 0 failed"
            };
            assert!(output.contains(expected), "{scenario}: {output}");
            if scenario == "dns-rebinding-protection" {
                assert!(
                    output
                        .contains("FAILURE\u{1b}[0m Server accepts requests with valid localhost"),
                    "{output}"
                );
            }
        }
    }

    /// The Inspector, whose client checks a tool's structured answer against its output schema.
    const INSPECTOR: &str = "@modelcontextprotocol/inspector@2.14.0";

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn the_inspector_lists_every_tool() {
        let address = serve_on_loopback(app(site_tenant()).await).await;
        let output = npx(&[
            INSPECTOR,
            "--cli",
            &format!("http://{address}{MCP_PATH}"),
            "--transport",
            "http",
            "--method",
            "tools/list",
        ])
        .await;
        // npm writes its warnings to stderr, and the Inspector its answer to stdout.
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let listed: Value = serde_json::from_slice(&output.stdout).expect("JSON");
        let names: Vec<&str> = listed["tools"]
            .as_array()
            .expect("a tool list")
            .iter()
            .map(|tool| tool["name"].as_str().expect("a name"))
            .collect();
        let expected: Vec<&str> = TOOLS.iter().map(|named| named.name).collect();
        assert_eq!(names, expected);
    }

    /// The Inspector's answer to calling `tool` with `arguments` at `url`, which it checked
    /// against the tool's output schema.
    async fn inspector_call(url: &str, tool: &str, arguments: &Value) -> Value {
        let arguments = arguments.to_string();
        let output = npx(&[
            INSPECTOR,
            "--cli",
            url,
            "--transport",
            "http",
            "--method",
            "tools/call",
            "--tool-name",
            tool,
            "--tool-args-json",
            &arguments,
        ])
        .await;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{tool}: {stdout} {stderr}");
        serde_json::from_slice(&output.stdout).expect("JSON")
    }

    // The monitor's body admits no property beyond its own, so this fails unless the output
    // schema lists the answer's fields beside the body's.
    #[tokio::test]
    #[ignore = "needs the services"]
    async fn the_inspector_takes_a_monitor_write_as_its_output_schema_says() {
        let address = serve_on_loopback(app(site_tenant()).await).await;
        let url = format!("http://{address}{MCP_PATH}");
        let name = format!("inspector {:08x}", random() >> 96);
        let monitor = quiet_monitor(&name);
        let created = inspector_call(&url, "create_monitor", &json!({ "monitor": monitor })).await;
        assert_eq!(
            created["structuredContent"]["name"],
            json!(name),
            "{created}"
        );
        let id = &created["structuredContent"]["id"];
        let deleted = inspector_call(&url, "delete_monitor", &json!({ "monitor_id": id })).await;
        assert_eq!(
            deleted["structuredContent"]["cut"],
            Value::Null,
            "{deleted}"
        );
    }
}
