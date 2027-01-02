//! The MCP service and its six tools: one for each question an agent asks of what agents did.

use std::future::ready;
use std::pin::Pin;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::response::{IntoResponse as _, Response};
use axum::routing::any;
use chrono::{DateTime, TimeDelta, Utc};
use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock,
    Implementation, JsonObject, ListToolsResult, PaginatedRequestParams, ServerCapabilities,
    ServerConfig, Tool, ToolAnnotations,
};
use rmcp::service::{MaybeSendFuture, RequestContext};
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use scry_query::TimeRange;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use utoipa::ToSchema;

use super::answer::{Answer, UNTRUSTED_NOTE, app_base};
use super::get_costs::{self, GET_COSTS};
use super::get_status::{self, GET_STATUS};
use super::list_failures::{self, LIST_FAILURES};
use super::list_sessions::{self, LIST_SESSIONS};
use super::read_session::{self, READ_SESSION};
use super::search_messages::{self, SEARCH_MESSAGES};
use crate::api::period::Period;
use crate::caller::Caller;
use crate::counter::UsageRead;
use crate::metrics::invalid;
use crate::normalize::run_off_workers;
use crate::{App, Problem};

/// What the server tells a client's model first. Its first 512 characters stand alone, since
/// Codex reads only those.
fn instructions() -> String {
    format!(
        "scry records what the coding agents on this machine did. {LIST_SESSIONS}: what ran. \
         {READ_SESSION}: what was said and done in one session. {SEARCH_MESSAGES}: where something \
         was said. {GET_COSTS}: what it cost. {LIST_FAILURES}: why it failed. {GET_STATUS}: what \
         runs, what waits for a person and what each login may still spend. They only read, and \
         work without arguments but for a session to read or words to find.\n\n\
         {UNTRUSTED_NOTE} An answer that leaves something out says in `more` how to read it, and \
         one that finds nothing says why in `nothing_found`. A session's id may be shortened to \
         its start. Times are in UTC."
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

/// A tool: its name, what it answers, the schema of its arguments, and its call at a moment.
struct NamedTool {
    name: &'static str,
    description: &'static str,
    arguments: fn() -> JsonObject,
    call: for<'a> fn(&'a Arc<App>, Caller, DateTime<Utc>, JsonObject) -> ToolCall<'a>,
}

/// A tool's answer, or the problem that says what to correct, while it runs.
type ToolCall<'a> = Pin<Box<dyn Future<Output = Result<Answer, Problem>> + Send + 'a>>;

/// Every tool, in the order `tools/list` lists them: the order stays fixed so a client's prompt
/// cache holds.
const TOOLS: [NamedTool; 6] = [
    NamedTool {
        name: LIST_SESSIONS,
        description: list_sessions::DESCRIPTION,
        arguments: schema::<list_sessions::Arguments>,
        call: |app, caller, now, given| Box::pin(list_sessions::answer(app, caller, now, given)),
    },
    NamedTool {
        name: READ_SESSION,
        description: read_session::DESCRIPTION,
        arguments: schema::<read_session::Arguments>,
        call: |app, caller, _, given| Box::pin(read_session::answer(app, caller, given)),
    },
    NamedTool {
        name: SEARCH_MESSAGES,
        description: search_messages::DESCRIPTION,
        arguments: schema::<search_messages::Arguments>,
        call: |app, caller, now, given| Box::pin(search_messages::answer(app, caller, now, given)),
    },
    NamedTool {
        name: GET_COSTS,
        description: get_costs::DESCRIPTION,
        arguments: schema::<get_costs::Arguments>,
        call: |app, caller, now, given| Box::pin(get_costs::answer(app, caller, now, given)),
    },
    NamedTool {
        name: LIST_FAILURES,
        description: list_failures::DESCRIPTION,
        arguments: schema::<list_failures::Arguments>,
        call: |app, caller, now, given| Box::pin(list_failures::answer(app, caller, now, given)),
    },
    NamedTool {
        name: GET_STATUS,
        description: get_status::DESCRIPTION,
        arguments: schema::<get_status::Arguments>,
        call: |app, caller, now, given| Box::pin(get_status::answer(app, caller, now, given)),
    },
];

impl NamedTool {
    /// The tool as `tools/list` lists it. It only reads, and only what scry holds.
    fn definition(&self) -> Tool {
        let hints = ToolAnnotations::new().read_only(true).open_world(false);
        Tool::new(self.name, self.description, (self.arguments)()).with_annotations(hints)
    }
}

/// The input schema of a tool that takes `T`. An optional argument is left out rather than sent as
/// null, so no schema offers null, and each argument's own words describe it.
fn schema<T: ToSchema>() -> JsonObject {
    let mut schema = object(json!(T::schema()));
    let properties = schema.get_mut("properties").and_then(Value::as_object_mut);
    for (_, property) in properties.into_iter().flatten() {
        if let Some(Value::Array(types)) = property.get_mut("type") {
            types.retain(|name| name != "null");
            if let [only] = types.as_slice() {
                property["type"] = only.clone();
            }
        }
        // An optional value of a list is `oneOf` its list and null.
        let cases = property.get_mut("oneOf").map(Value::take);
        if let Some(Value::Array(cases)) = cases
            && let Some(mut list) = cases.into_iter().find(|case| case["type"] != "null")
        {
            list["description"] = property["description"].take();
            *property = list;
        }
    }
    schema
}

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
        let tools = TOOLS.iter().map(NamedTool::definition).collect();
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
            reason = "a tool reads up to the moment it is called"
        )]
        let now = Utc::now();
        let answer = (named.call)(&self.app, self.caller, now, arguments.unwrap_or_default()).await;
        let result = match answer {
            Ok(answer) if answer.usage.is_some() => {
                let usage = answer.usage.expect("counted answer");
                let base = self.base.clone();
                let result = run_off_workers(move || answer.into_result(base.as_deref())).await;
                let (resume, wait) = oneshot::channel();
                if self.encoding.send((usage, resume)).await.is_ok() {
                    let _ = wait.await;
                }
                result
            }
            Ok(answer) => answer.into_result(self.base.as_deref()),
            Err(problem) => Err(problem),
        };
        Ok(result
            .unwrap_or_else(|problem| problem_result(&problem))
            .into())
    }
}

/// A tool error carrying `problem`, the body the API would answer with, as JSON text.
fn problem_result(problem: &Problem) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(json!(problem).to_string())])
}

/// A tool's arguments, parsed as `T`; arguments that don't parse are a problem the caller can
/// correct, so the client's model sees it.
pub(super) fn arguments<T: DeserializeOwned>(given: JsonObject) -> Result<T, Problem> {
    serde_json::from_value(given.into())
        .map_err(|err| invalid(format!("the arguments don't parse: {err}")))
}

/// The range the arguments `from` and `to` name as of `now`, from `default_age` ago when `from` is
/// absent.
pub(super) async fn range_of(
    app: &App,
    now: DateTime<Utc>,
    from: Option<String>,
    to: Option<String>,
    default_age: TimeDelta,
) -> Result<TimeRange, Problem> {
    let (time_zone, default) = (app.time_zones.first(), (now - default_age, now));
    Period { from, to }
        .range(app, time_zone, now, default)
        .await
}

/// The JSON object `value` holds.
fn object(value: Value) -> JsonObject {
    serde_json::from_value(value).expect("the value is an object")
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
    use crate::router;
    use crate::stored_tests::app;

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

    /// The request that calls tool `name` with `arguments`, a JSON object literal.
    pub(in crate::mcp) fn tool_call(name: &'static str, arguments: Value) -> CallToolRequestParams {
        CallToolRequestParams::new(name).with_arguments(object(arguments))
    }

    #[test]
    fn a_tool_error_carries_its_problem_as_text() {
        let result = problem_result(&invalid("no".to_owned()));
        assert_eq!(result.is_error, Some(true));
        let text = &result.content[0].as_text().expect("a text block").text;
        let problem: Value = serde_json::from_str(text).expect("a problem body");
        assert_eq!(problem["detail"], "no");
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

    #[test]
    fn the_definitions_of_all_six_tools_stay_small() {
        let tools: Vec<Tool> = TOOLS.iter().map(NamedTool::definition).collect();
        let bytes = json!(tools).to_string().len() + instructions().len();
        assert!(bytes <= 20_000, "{bytes}");
        // Codex reads only the start of the instructions, which names every tool.
        let instructions = instructions();
        let (first, _) = instructions.split_once("\n\n").expect("two paragraphs");
        assert!(first.len() <= 512, "{}", first.len());
        for tool in &TOOLS {
            assert!(first.contains(tool.name), "{}", tool.name);
        }
    }

    #[test]
    fn every_tool_only_reads_and_needs_nothing_but_what_to_read_or_find() {
        let mut needed = Vec::new();
        for named in &TOOLS {
            let tool = named.definition();
            let annotations = tool.annotations.expect("annotations");
            assert_eq!(annotations.read_only_hint, Some(true), "{}", named.name);
            assert_eq!(annotations.open_world_hint, Some(false), "{}", named.name);
            let schema = Value::Object((*tool.input_schema).clone());
            assert_eq!(schema["type"], "object", "{}", named.name);
            assert_eq!(schema["additionalProperties"], false, "{}", named.name);
            assert!(!schema.to_string().contains("null"), "{}", named.name);
            for (name, property) in schema["properties"].as_object().into_iter().flatten() {
                for field in ["description", "type"] {
                    assert!(
                        property[field].is_string(),
                        "{}: {name} {property}",
                        named.name
                    );
                }
            }
            for argument in schema["required"].as_array().into_iter().flatten() {
                needed.push((named.name, argument.as_str().expect("a name").to_owned()));
            }
        }
        let expected = [(READ_SESSION, "session"), (SEARCH_MESSAGES, "words")];
        assert_eq!(needed, expected.map(|(tool, name)| (tool, name.to_owned())));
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
        for name in ["query_sql", "not a tool"] {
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

    /// The Inspector, a client that checks what a server lists.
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
}
