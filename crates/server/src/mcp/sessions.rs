//! The session tools, each answering as the sessions route it names does: the list of root
//! sessions, one session, its tree, its steps, its messages, and the search over messages.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use rmcp::model::{JsonObject, Tool};
use scry_query::{Registry, TimeZones};
use scry_schema::SessionId;
use serde::Serialize;
use serde_json::Value;

use super::answer::{Answer, Listed, query_list_value, query_value, range_param};
use super::tools::{
    known_arguments, list_range, output_schema, parameters_schema, read_only_hints,
    schema_property, tool,
};
use crate::api::sessions::turn_cost::{self, SessionTurnCosts};
use crate::api::sessions::{
    self, MessagePage, SearchPage, SearchParams, SessionDetail, SessionFilterParams,
    SessionListQuery, SessionOrderParams, SessionPage, SessionPath, SessionTree, TimelinePage,
};
use crate::api::{PageParams, Params, PathParams};
use crate::caller::Caller;
use crate::features::SESSIONS_PATH;
use crate::metrics::invalid;
use crate::{App, Problem};

/// The name of the tool that lists the root sessions.
pub(super) const LIST_SESSIONS: &str = "list_sessions";

/// The name of the tool that reads one session.
pub(super) const GET_SESSION: &str = "get_session";

/// The name of the tool that reads a session's tree.
pub(super) const GET_SESSION_TREE: &str = "get_session_tree";

/// The name of the tool that reads a session's steps.
pub(super) const GET_SESSION_TIMELINE: &str = "get_session_timeline";

/// The name of the tool that reads a session's messages.
pub(super) const GET_TRANSCRIPT: &str = "get_transcript";

/// The name of the tool that searches messages.
pub(super) const SEARCH_MESSAGES: &str = "search_messages";

/// The name of the tool that reads a session's cost by the turn that caused it.
pub(super) const GET_TURN_COSTS: &str = "get_turn_costs";

/// The arguments of `list_sessions`: the parameters of `GET /api/v0/sessions` except
/// `first_prompts`, since an MCP answer never holds the message text it asks for.
fn list_arguments_schema() -> JsonObject {
    without_property(
        parameters_schema::<sessions::__path_list_sessions>(),
        "first_prompts",
    )
}

/// `schema`, a tool's input schema, without its property `name`.
fn without_property(mut schema: JsonObject, name: &str) -> JsonObject {
    schema["properties"]
        .as_object_mut()
        .expect("the parameters are an object")
        .remove(name);
    schema
}

/// `list_sessions`' description and arguments: [`list_arguments_schema`].
pub(super) fn list_sessions_tool(_registry: &Registry, _time_zones: &TimeZones) -> Tool {
    tool(
        LIST_SESSIONS,
        format!(
            "Lists the root sessions that started in a range, a page at a time, newest first \
             by default or by the requested authoritative sort: \
             each with its harness, model, folder, status, tokens and cost by billing kind, and \
             its tree of subagents rolled up, plus the count and facets of every filter. It lists \
             the sessions a person started unless `origin` says otherwise: `all` adds background \
             runs, as the web app lists them. Each filter may list several values; one filter's \
             values match any of them, and every filter given must match. A `page_token` \
             continues its first page's range and clock, so with one `from` and `to` must still \
             form a valid range but are ignored, and it is refused with other filters, origin or \
             order. `{GET_SESSION}` and `{GET_SESSION_TREE}` read one session."
        ),
        list_arguments_schema(),
        output_schema::<SessionPage>(),
        read_only_hints(),
    )
}

/// Lists a page of root sessions, as `GET /api/v0/sessions` does but without their first prompts,
/// which are message text, parsing the arguments as the route parses its query string.
pub(super) async fn list_sessions(
    app: &Arc<App>,
    caller: Caller,
    arguments_object: JsonObject,
) -> Result<Answer, Problem> {
    let pairs = query_pairs(arguments_object, &list_arguments_schema())?;
    let mut query = SessionListQuery::parse(pairs)?;
    query.first_prompts = false;
    let app_path = list_path(&query);
    let (page, read) = sessions::session_page(app, caller, query).await?;
    let list = Listed::FacetedPage {
        key: "items",
        rest: "a narrower range, or a filter on another facet, counts fewer values",
    };
    let mut answer = Answer::new(&page, list).with_app_path(app_path);
    answer.usage = read;
    Ok(answer)
}

/// The web app's view of the session list `query` asks for: its range and filters.
fn list_path(query: &SessionListQuery) -> String {
    let SessionFilterParams {
        harness,
        status,
        model,
        cwd,
        project,
        search,
        tool,
        origin,
    } = &query.filters;
    let SessionOrderParams {
        sort,
        direction,
        running_first,
        basis,
    } = query.order;
    let filters: String = [
        filter_param("harness", harness),
        filter_param("status", status),
        filter_param("model", model),
        filter_param("cwd", cwd),
        filter_param("project", project),
    ]
    .concat();
    let tool = tool.as_ref().map_or_else(String::new, |tool| {
        format!("&tool={}", query_value(&tool.to_string()))
    });
    let search = search
        .as_ref()
        .map_or_else(String::new, |text| format!("&search={}", query_value(text)));
    let basis = basis.app_param();
    let order = format!(
        "&origin={}&sort={}&direction={}&running_first={running_first}{basis}",
        origin.as_str(),
        sort.as_str(),
        direction.as_str()
    );
    format!(
        "{SESSIONS_PATH}?{}{filters}{tool}{search}{order}",
        range_param(query.range)
    )
}

/// The query parameter `&{key}=..` of a filter on `values`; empty where it has none.
fn filter_param(key: &str, values: &[impl Serialize]) -> String {
    match values {
        [] => String::new(),
        values => format!("&{key}={}", query_list_value(values)),
    }
}

/// `arguments`, checked against `schema`, the tool's input schema, as the key and value pairs of
/// a query string: a list gives a pair per item, a number or a boolean its JSON text, and a null
/// none, as an absent argument, as does an empty list. A key `schema` doesn't name and a list for
/// a property that takes one value are refused.
pub(super) fn query_pairs(
    arguments: JsonObject,
    schema: &JsonObject,
) -> Result<Vec<(String, String)>, Problem> {
    let mut pairs = Vec::new();
    for (key, value) in arguments {
        let property = schema_property(schema, &key)?;
        let values = match value {
            Value::Null => continue,
            Value::Array(_) if property["type"] != "array" => {
                return Err(invalid(format!("`{key}` takes one value, not a list")));
            }
            // A query string can't hold an empty list: like an absent filter, it keeps every
            // value.
            Value::Array(items) => items,
            value => vec![value],
        };
        for value in values {
            let text = match value {
                Value::String(text) => text,
                value @ (Value::Number(_) | Value::Bool(_)) => value.to_string(),
                Value::Null | Value::Array(_) | Value::Object(_) => {
                    return Err(invalid(format!(
                        "`{key}` takes text, a number, a boolean or a list of them"
                    )));
                }
            };
            pairs.push((key.clone(), text));
        }
    }
    Ok(pairs)
}

/// The arguments of `get_session` and `get_session_tree`: the parameters of
/// `GET /api/v0/sessions/{session_id}` except `include_tree`, since a
/// tree can outgrow a single answer and `get_session_tree` answers it as a list a cut can shorten.
fn session_arguments_schema() -> JsonObject {
    without_property(
        parameters_schema::<sessions::__path_get_session>(),
        "include_tree",
    )
}

/// `get_session`'s description and arguments: [`session_arguments_schema`].
pub(super) fn get_session_tool(_registry: &Registry, _time_zones: &TimeZones) -> Tool {
    tool(
        GET_SESSION,
        format!(
            "Reads one session by id, a root's or a subagent's: its summary (harness, model, \
             folder, status, duration, tokens, cost by billing kind, context peak, tools), its \
             subtree rolled up, the normalizer versions that wrote it, and its billing facet. \
             `{LIST_SESSIONS}` and `{SEARCH_MESSAGES}` give session ids; \
             `{GET_SESSION_TIMELINE}` and `{GET_TRANSCRIPT}` read what happened in it."
        ),
        session_arguments_schema(),
        output_schema::<SessionDetail>(),
        read_only_hints(),
    )
}

/// Reads one session, as `GET /api/v0/sessions/{session_id}` does but without its first prompt,
/// which is message text.
pub(super) async fn get_session(
    app: &Arc<App>,
    caller: Caller,
    arguments_object: JsonObject,
) -> Result<Answer, Problem> {
    let schema = session_arguments_schema();
    let session_id = named_session(app, caller, &arguments_object, &schema).await?;
    let detail = sessions::session_detail(app, caller, session_id, false).await?;
    Ok(Answer::new(&detail, Listed::Single).with_app_path(session_path(session_id)))
}

/// `get_session_tree`'s description and arguments: [`session_arguments_schema`].
pub(super) fn get_session_tree_tool(_registry: &Registry, _time_zones: &TimeZones) -> Tool {
    tool(
        GET_SESSION_TREE,
        "Reads the tree a session belongs to, from its root: every session in it, each with its \
         summary, its subtree rolled up and the session it hangs from."
            .to_owned(),
        session_arguments_schema(),
        output_schema::<SessionTree>(),
        read_only_hints(),
    )
}

/// Reads the tree a session belongs to, the `root_tree` of `GET /api/v0/sessions/{session_id}`.
pub(super) async fn get_session_tree(
    app: &Arc<App>,
    caller: Caller,
    arguments_object: JsonObject,
) -> Result<Answer, Problem> {
    let schema = session_arguments_schema();
    let session_id = named_session(app, caller, &arguments_object, &schema).await?;
    let tree = sessions::get_session_tree(app, caller, session_id).await?;
    let list = Listed::Whole {
        key: "nodes",
        rest: "`app_url` shows the whole tree".to_owned(),
    };
    Ok(Answer::new(&tree, list).with_app_path(session_path(session_id)))
}

/// `get_session_timeline`'s description and arguments: `GET
/// /api/v0/sessions/{session_id}/timeline`'s parameters.
pub(super) fn get_session_timeline_tool(_registry: &Registry, _time_zones: &TimeZones) -> Tool {
    tool(
        GET_SESSION_TIMELINE,
        format!(
            "Reads a session's steps, by start, a page at a time: its turns, model calls (model, \
             tokens, cost), tool calls (tool, status, duration), waits, hook runs and \
             compactions, each with its turn, the step it sits under, and when it started and \
             ended. Steps of its subagents' sessions aren't listed; `{GET_SESSION_TREE}` names \
             them. A tool call's `id` is the `tool_call_id` of its blocks in `{GET_TRANSCRIPT}`. \
             Steps are stored when the session ends or a minute after its last row, and at least \
             every 5 minutes while it runs, so a running session's newest steps can be missing, \
             and a new session has none yet."
        ),
        parameters_schema::<sessions::__path_timeline>(),
        output_schema::<TimelinePage>(),
        read_only_hints(),
    )
}

/// Reads a page of a session's steps, as `GET /api/v0/sessions/{session_id}/timeline` does.
pub(super) async fn get_session_timeline(
    app: &Arc<App>,
    caller: Caller,
    arguments_object: JsonObject,
) -> Result<Answer, Problem> {
    let schema = parameters_schema::<sessions::__path_timeline>();
    let session_id = named_session(app, caller, &arguments_object, &schema).await?;
    let page = known_arguments(&arguments_object, &schema)?;
    let Json(timeline) = sessions::timeline(
        State(Arc::clone(app)),
        caller,
        PathParams(path_of(session_id)),
        Params(page),
    )
    .await?;
    Ok(Answer::new(&timeline, Listed::Page("items")).with_app_path(session_path(session_id)))
}

/// `get_transcript`'s description and arguments: `GET /api/v0/sessions/{session_id}/messages`'
/// parameters.
pub(super) fn get_transcript_tool(_registry: &Registry, _time_zones: &TimeZones) -> Tool {
    tool(
        GET_TRANSCRIPT,
        format!(
            "Reads a session's messages with their content, in thread order, a page at a time: \
             who wrote each, when, whether it sits on a side chain or the harness injected it, \
             and its blocks (text, thinking, tool use, tool result, image), or the setting that \
             would capture content its harness withheld. `{GET_SESSION_TIMELINE}` gives the \
             steps the tool blocks belong to."
        ),
        parameters_schema::<sessions::__path_messages>(),
        output_schema::<MessagePage>(),
        read_only_hints(),
    )
}

/// Reads a page of a session's messages, as `GET /api/v0/sessions/{session_id}/messages` does.
pub(super) async fn get_transcript(
    app: &Arc<App>,
    caller: Caller,
    arguments_object: JsonObject,
) -> Result<Answer, Problem> {
    let schema = parameters_schema::<sessions::__path_messages>();
    let session_id = named_session(app, caller, &arguments_object, &schema).await?;
    let page = known_arguments(&arguments_object, &schema)?;
    let Json(messages) = sessions::messages(
        State(Arc::clone(app)),
        caller,
        PathParams(path_of(session_id)),
        Params(page),
    )
    .await?;
    Ok(Answer::new(&messages, Listed::Page("items")).with_app_path(session_path(session_id)))
}

/// `get_turn_costs`' description and arguments: `GET /api/v0/sessions/{session_id}/turn-costs`'
/// parameters.
pub(super) fn get_turn_costs_tool(_registry: &Registry, _time_zones: &TimeZones) -> Tool {
    tool(
        GET_TURN_COSTS,
        "Reads a session's whole-lifetime model usage and estimated cost grouped by the turn \
         that caused it: its own turns' and, for each turn that launched subagents, their \
         descendants' lifetime usage. Delegated sessions count too; their usage, like any no \
         proved launch turn explains, is kept apart with its reason. One `coverage` row per \
         session read says how far its stored facts reach. The total can exceed the session's \
         tree cost, which leaves delegated sessions out. It reads stored facts and settles \
         nothing."
            .to_owned(),
        parameters_schema::<turn_cost::__path_turn_costs>(),
        output_schema::<SessionTurnCosts>(),
        read_only_hints(),
    )
}

/// Reads a session's turn costs, as `GET /api/v0/sessions/{session_id}/turn-costs` does.
pub(super) async fn get_turn_costs(
    app: &Arc<App>,
    caller: Caller,
    arguments_object: JsonObject,
) -> Result<Answer, Problem> {
    let schema = parameters_schema::<turn_cost::__path_turn_costs>();
    let session_id = named_session(app, caller, &arguments_object, &schema).await?;
    let path = PathParams(path_of(session_id));
    let Json(costs) = turn_cost::turn_costs(State(Arc::clone(app)), caller, path).await?;
    let list = Listed::Whole {
        key: "items",
        rest: "`app_url` shows every turn's cost".to_owned(),
    };
    Ok(Answer::new(&costs, list).with_app_path(session_path(session_id)))
}

/// The session a tool's `session_id` argument names, as the routes' path parameter does.
async fn named_session(
    app: &App,
    caller: Caller,
    arguments_object: &JsonObject,
    schema: &JsonObject,
) -> Result<SessionId, Problem> {
    let SessionPath { session_id } = known_arguments(arguments_object, schema)?;
    session_id.find(app, app.reader_tenant(caller).await?).await
}

/// The route's path parameter for `session_id`.
fn path_of(session_id: SessionId) -> SessionPath {
    SessionPath {
        session_id: session_id.into(),
    }
}

/// The web app's view of one session.
fn session_path(session_id: SessionId) -> String {
    format!("{SESSIONS_PATH}/{session_id}")
}

/// `search_messages`' description and arguments: `GET /api/v0/search`'s parameters.
pub(super) fn search_messages_tool(_registry: &Registry, _time_zones: &TimeZones) -> Tool {
    tool(
        SEARCH_MESSAGES,
        format!(
            "Finds the messages written in a range that hold every word of `q`, newest first, a \
             page at a time: each hit names its session and message, when it was written, who \
             wrote it, and a snippet of its text. `{GET_SESSION}` reads a hit's session and \
             `{GET_TRANSCRIPT}` its messages."
        ),
        parameters_schema::<sessions::__path_search>(),
        output_schema::<SearchPage>(),
        read_only_hints(),
    )
}

/// Searches messages, as `GET /api/v0/search` does.
pub(super) async fn search_messages(
    app: &Arc<App>,
    caller: Caller,
    arguments_object: JsonObject,
) -> Result<Answer, Problem> {
    // The route's three parameter types each read their own keys of the one query string.
    let schema = parameters_schema::<sessions::__path_search>();
    let SearchParams { q } = known_arguments(&arguments_object, &schema)?;
    let range = list_range(&arguments_object, &schema)?;
    let page: PageParams = known_arguments(&arguments_object, &schema)?;
    let app_path = format!(
        "{SESSIONS_PATH}?{}&q={}",
        range_param(range.0),
        query_value(&q)
    );
    let Json(page) = sessions::search(
        State(Arc::clone(app)),
        caller,
        Params(SearchParams { q }),
        range,
        Params(page),
    )
    .await?;
    Ok(Answer::new(&page, Listed::Page("items")).with_app_path(app_path))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use scry_schema::TenantId;
    use serde_json::json;

    use chrono::{SecondsFormat, TimeDelta};
    use scry_store::test_util::{
        DedicatedDatabase, OwnQueries, hex_id_for, id_literal_for, query_log, random, site_tenant,
        store_call_lines_on, store_session_batch_on, store_slow_thresholds_on,
    };

    use super::*;
    use crate::api::sessions::tests::stored::{Fixture, new_id, seed};
    use crate::mcp::sql::QUERY_SQL;
    use crate::mcp::tools::object;
    use crate::mcp::tools::tests::{call, connect, linked_route_body, problem, route_get};
    use crate::mcp::usage::LIST_COSTLIEST_SESSIONS;
    use crate::stored_tests::{
        app, app_reading, client_on, raw_client, send, store_session_facts_on,
        write_ranked_sessions,
    };

    /// `arguments` as `list_sessions`' query string pairs.
    fn list_pairs(arguments: Value) -> Result<Vec<(String, String)>, Problem> {
        query_pairs(object(arguments), &list_arguments_schema())
    }

    /// Independent list requests capture independent clocks. Verify each cursor retains its
    /// response clock, then compare every other response and cursor field but the request
    /// digest, which hashes that clock.
    fn without_list_clock(mut page: Value) -> Value {
        let as_of = page["as_of"].as_str().expect("the list has a clock");
        let _: chrono::DateTime<chrono::Utc> = as_of.parse().expect("an RFC 3339 clock");
        if let Some(token) = page["next_page_token"].as_str() {
            let mut cursor: Value = serde_json::from_str(token).expect("a JSON list token");
            assert_eq!(cursor["as_of"], page["as_of"]);
            let fields = cursor.as_object_mut().expect("an object");
            fields.remove("as_of");
            fields.remove("request_digest");
            page["next_page_token"] = cursor;
        }
        page.as_object_mut().expect("an object").remove("as_of");
        page
    }

    #[test]
    fn arguments_become_the_query_strings_pairs_a_list_one_per_item() {
        let pair = |key: &str, value: &str| (key.to_owned(), value.to_owned());
        for (arguments, pairs) in [
            (
                json!({
                    "from": "2026-01-01T00:00:00Z",
                    "harness": ["codex", "claude-code"],
                    "origin": "background",
                    "limit": 5,
                }),
                vec![
                    pair("from", "2026-01-01T00:00:00Z"),
                    pair("harness", "codex"),
                    pair("harness", "claude-code"),
                    pair("limit", "5"),
                    pair("origin", "background"),
                ],
            ),
            // A null is an absent argument, as `search_messages` reads it.
            (json!({ "model": null, "page_token": null }), vec![]),
            (
                json!({ "cwd": "/a", "limit": null }),
                vec![pair("cwd", "/a")],
            ),
            // An empty list, which the schema allows, keeps every value as an absent filter does.
            (
                json!({ "harness": [], "cwd": "/a" }),
                vec![pair("cwd", "/a")],
            ),
        ] {
            assert_eq!(
                list_pairs(arguments.clone()).expect("pairs"),
                pairs,
                "{arguments}"
            );
        }
    }

    #[test]
    fn arguments_the_schema_refuses_are_refused() {
        let item = "takes text, a number, a boolean or a list of them";
        for (arguments, detail) in [
            (json!({ "model": [null] }), format!("`model` {item}")),
            (json!({ "cwd": [["a"]] }), format!("`cwd` {item}")),
            (json!({ "status": { "a": 1 } }), format!("`status` {item}")),
            (
                json!({ "limit": [] }),
                "`limit` takes one value, not a list".to_owned(),
            ),
            (
                json!({ "limit": [5] }),
                "`limit` takes one value, not a list".to_owned(),
            ),
            (
                json!({ "page_token": ["a", "b"] }),
                "`page_token` takes one value, not a list".to_owned(),
            ),
            (
                json!({ "color": [] }),
                "unknown parameter `color`".to_owned(),
            ),
            (
                json!({ "color": null }),
                "unknown parameter `color`".to_owned(),
            ),
        ] {
            let problem = json!(list_pairs(arguments.clone()).expect_err("refused"));
            assert_eq!(problem["type"], "/problems/invalid-request", "{arguments}");
            assert_eq!(problem["detail"], json!(detail), "{arguments}");
        }
    }

    #[test]
    fn a_session_lists_link_holds_its_range_and_filters_as_the_web_apps_router_writes_them() {
        let link = |arguments: Value| {
            let range = json!({ "from": "2026-01-01T00:00:00Z", "to": "2026-01-02T00:00:00Z" });
            let mut arguments = object(arguments);
            arguments.extend(object(range));
            list_path(
                &list_pairs(Value::Object(arguments))
                    .and_then(SessionListQuery::parse)
                    .expect("a query"),
            )
        };
        let range = "/sessions?range=2026-01-01T00:00:00Z/2026-01-02T00:00:00Z";
        let order = "&origin=person&sort=started&direction=desc&running_first=false";
        assert_eq!(link(json!({})), format!("{range}{order}"));
        assert_eq!(
            link(
                json!({ "origin": "all", "sort": "cost", "direction": "asc", "running_first": true, "project": ["example.com/Org/Repo"], "search": "  %_ [x].  " })
            ),
            format!(
                "{range}&project=%5B%22example.com/org/repo%22%5D&search=%25_+%5Bx%5D.&origin=all&sort=cost&direction=asc&running_first=true"
            )
        );
        // A cost basis other than the default total rides along, as the app's top bar keeps it.
        assert_eq!(
            link(json!({ "sort": "cost", "basis": "plan_value" })),
            format!(
                "{range}&origin=person&sort=cost&direction=desc&running_first=false&basis=plan_value"
            )
        );
        assert_eq!(
            link(json!({ "sort": "cost", "basis": "total" })),
            format!("{range}&origin=person&sort=cost&direction=desc&running_first=false")
        );
        assert_eq!(
            link(json!({ "tool": "mcp:example" })),
            format!("{range}&tool=mcp:example{order}")
        );
        // An MCP background query links to that same origin in the app.
        assert_eq!(
            link(json!({ "origin": "background", "limit": 5 })),
            format!("{range}&origin=background&sort=started&direction=desc&running_first=false")
        );
        // Each list is what the router's `defaultStringifySearch` writes for it.
        assert_eq!(
            link(json!({
                "harness": ["codex", "claude-code"],
                "status": ["ok", "error"],
                "model": ["gpt-5", "404"],
                "cwd": ["a b"],
            })),
            format!(
                "{range}&harness=%5B%22codex%22%2C%22claude-code%22%5D\
                 &status=%5B%22ok%22%2C%22error%22%5D&model=%5B%22gpt-5%22%2C%22404%22%5D\
                 &cwd=%5B%22a+b%22%5D{order}"
            )
        );
    }

    #[test]
    fn list_sessions_refuses_what_the_route_refuses() {
        let parsed = |arguments: Value| list_pairs(arguments).and_then(SessionListQuery::parse);
        let range = json!({ "from": "2026-01-01T00:00:00Z", "to": "2026-01-02T00:00:00Z" });
        assert!(parsed(range.clone()).is_ok());
        for (key, value, detail) in [
            ("harness", json!(["vim"]), "`harness` doesn't take `vim`"),
            ("color", json!("red"), "unknown parameter `color`"),
            ("from", Value::Null, "missing parameter `from`"),
            ("limit", json!(0), "`limit` must be from 1 to 1000, not 0"),
        ] {
            let mut arguments = range.clone();
            arguments[key] = value;
            let problem = json!(parsed(arguments).expect_err("refused"));
            assert_eq!(problem["detail"], detail, "{key}");
        }
    }

    #[test]
    fn the_session_tools_take_the_routes_parameters() {
        let registry = crate::features::registry().expect("unique ids");
        let zones = scry_query::test_util::time_zones(&["UTC"]);
        let list = list_sessions_tool(&registry, &zones);
        let schema = Value::Object((*list.input_schema).clone());
        assert_eq!(schema["required"], json!(["from", "to"]));
        assert_eq!(
            schema["properties"]["harness"]["items"]["enum"],
            json!(["claude-code", "codex", "antigravity", "grok-build"])
        );
        assert_eq!(schema["additionalProperties"], json!(false));
        // The answer never holds message text, so there is none to ask for.
        assert_eq!(schema["properties"].get("first_prompts"), None);
        let one = get_session_tool(&registry, &zones);
        assert_eq!(one.input_schema["required"], json!(["session_id"]));
        let search = search_messages_tool(&registry, &zones);
        assert_eq!(search.input_schema["required"], json!(["q", "from", "to"]));
    }

    #[test]
    fn descriptions_say_why_an_answer_differs_from_the_web_list_and_the_tree_cost() {
        let registry = crate::features::registry().expect("unique ids");
        let zones = scry_query::test_util::time_zones(&["UTC"]);
        for (tool, says) in [
            (
                list_sessions_tool(&registry, &zones),
                "a person started unless `origin` says otherwise",
            ),
            (
                get_turn_costs_tool(&registry, &zones),
                "tree cost, which leaves delegated sessions out",
            ),
        ] {
            let description = tool.description.expect("a description");
            assert!(description.contains(says), "{description}");
        }
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn the_session_tools_answer_as_the_sessions_routes() {
        let app = app(site_tenant()).await;
        let fixture = seed(&app).await;
        let range = fixture.range();
        let (from, to) = (
            fixture.day.to_rfc3339_opts(SecondsFormat::Secs, true),
            (fixture.day + TimeDelta::days(1)).to_rfc3339_opts(SecondsFormat::Secs, true),
        );
        let client = connect(Arc::clone(&app)).await;

        // Repeated filters keep any of their values, as the route's query string does.
        let listed = call(
            &client,
            LIST_SESSIONS,
            json!({ "from": from, "to": to, "harness": ["codex", "claude-code"], "limit": 1 }),
        )
        .await;
        let harnesses = "harness=%5B%22codex%22%2C%22claude-code%22%5D";
        assert_eq!(
            without_list_clock(linked_route_body(
                &listed,
                &format!(
                    "/sessions?range={from}/{to}&{harnesses}&origin=person&sort=started&direction=desc&running_first=false"
                )
            )),
            without_list_clock(
                route_get(
                    &app,
                    &format!("/api/v0/sessions?{range}&harness=codex&harness=claude-code&limit=1")
                )
                .await
            )
        );

        let child = &fixture.child;
        let one = call(&client, GET_SESSION, json!({ "session_id": child })).await;
        assert_eq!(
            linked_route_body(&one, &format!("/sessions/{child}")),
            route_get(&app, &format!("/api/v0/sessions/{child}")).await
        );
        let tree = call(&client, GET_SESSION_TREE, json!({ "session_id": child })).await;
        assert_eq!(
            linked_route_body(&tree, &format!("/sessions/{child}")),
            route_get(&app, &format!("/api/v0/sessions/{child}?include_tree=true")).await["root_tree"]
                .clone()
        );
        let costs = call(&client, GET_TURN_COSTS, json!({ "session_id": child })).await;
        assert_eq!(
            linked_route_body(&costs, &format!("/sessions/{child}")),
            route_get(&app, &format!("/api/v0/sessions/{child}/turn-costs")).await
        );

        // Two messages of the root hold every word searched for, so a page of one holds a hit.
        seed_messages(&fixture).await;
        let found = call(
            &client,
            SEARCH_MESSAGES,
            json!({ "q": "deploy+fix check", "from": from, "to": to, "limit": 1 }),
        )
        .await;
        let page = linked_route_body(
            &found,
            &format!("/sessions?range={from}/{to}&q=deploy%2Bfix+check"),
        );
        assert_eq!(page["items"].as_array().map(Vec::len), Some(1), "{page}");
        assert_eq!(page["items"][0]["session_id"], json!(fixture.root));
        assert_eq!(
            page,
            route_get(
                &app,
                &format!("/api/v0/search?q=deploy%2Bfix%20check&{range}&limit=1")
            )
            .await
        );

        client.cancel().await.expect("the client stops");
    }

    /// Writes two messages of `fixture`'s root, an hour and a minute and an hour and two minutes
    /// into its day, each holding the words `deploy fix check`.
    async fn seed_messages(fixture: &Fixture) {
        for (minutes, message) in [(61, new_id()), (62, new_id())] {
            let at = (fixture.day + TimeDelta::minutes(minutes)).format("%Y-%m-%d %H:%M:%S");
            let (tenant, root) = (site_tenant(), &fixture.root);
            for sql in [
                format!(
                    "INSERT INTO core_message (tenant_id, event_id, ts, stream, session_id, role, \
                     source_offset) VALUES ('{tenant}', unhex('{message}'), '{at}', \
                     'claude-code.transcript', unhex('{root}'), 'user', {minutes})"
                ),
                format!(
                    "INSERT INTO core_content_messages (tenant_id, event_id, ts, stream, \
                     session_id, blocks, text) VALUES ('{tenant}', unhex('{message}'), '{at}', \
                     'claude-code.transcript', unhex('{root}'), \
                     '[{{\"type\":\"text\",\"text\":\"deploy fix check\"}}]', 'deploy fix check')"
                ),
            ] {
                raw_client()
                    .query(&sql)
                    .execute()
                    .await
                    .expect("inserts a message");
            }
        }
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_sessions_steps_and_messages_page_as_their_routes_do() {
        let app = app(site_tenant()).await;
        let fixture = seed(&app).await;
        seed_messages(&fixture).await;
        let client = connect(Arc::clone(&app)).await;
        // The root's steps (its two calls) and its messages, a page of one at a time: the second
        // page, read through the first's token, holds the other item.
        let root = &fixture.root;
        for (name, route) in [
            (GET_SESSION_TIMELINE, "timeline"),
            (GET_TRANSCRIPT, "messages"),
        ] {
            let answer = call(&client, name, json!({ "session_id": root, "limit": 1 })).await;
            let first = linked_route_body(&answer, &format!("/sessions/{root}"));
            assert_eq!(
                first["items"].as_array().map(Vec::len),
                Some(1),
                "{name}: {first}"
            );
            assert_eq!(
                first,
                route_get(&app, &format!("/api/v0/sessions/{root}/{route}?limit=1")).await,
                "{name}"
            );
            let token = first["next_page_token"]
                .as_str()
                .expect("a page with an item after it has a token");
            let arguments = json!({ "session_id": root, "limit": 1, "page_token": token });
            let answer = call(&client, name, arguments).await;
            let second = linked_route_body(&answer, &format!("/sessions/{root}"));
            assert_eq!(
                second["items"].as_array().map(Vec::len),
                Some(1),
                "{name}: {second}"
            );
            assert_ne!(second["items"][0]["id"], first["items"][0]["id"], "{name}");
            let routed = format!("/api/v0/sessions/{root}/{route}?limit=1&page_token={token}");
            assert_eq!(second, route_get(&app, &routed).await, "{name}");
        }
        client.cancel().await.expect("the client stops");
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_timeline_projects_canonical_slow_tags_on_each_rest_and_mcp_page() {
        let app = app(site_tenant()).await;
        let SlowCallFixture {
            session,
            slow_call,
            equal_call,
        } = seed_slow_calls(&app).await;
        let client = connect(Arc::clone(&app)).await;
        let path = format!("/api/v0/sessions/{session}/timeline");
        let first = route_get(&app, &format!("{path}?limit=1")).await;
        assert_eq!(first["items"].as_array().map(Vec::len), Some(1));
        assert_eq!(first["items"][0]["id"], json!(slow_call));
        let tag = |is_slow| {
            json!({
                "day": "2026-11-01", "threshold_ms": 100.0, "samples": 20, "is_slow": is_slow
            })
        };
        assert_eq!(first["items"][0]["slow"], tag(true));
        let answer = call(
            &client,
            GET_SESSION_TIMELINE,
            json!({"session_id": session, "limit": 1}),
        )
        .await;
        assert_eq!(
            linked_route_body(&answer, &format!("/sessions/{session}")),
            first
        );
        let token = first["next_page_token"]
            .as_str()
            .expect("the second call follows");
        let second = route_get(&app, &format!("{path}?limit=1&page_token={token}")).await;
        assert_eq!(second["items"].as_array().map(Vec::len), Some(1));
        assert_eq!(second["items"][0]["id"], json!(equal_call));
        assert_eq!(second["items"][0]["slow"], tag(false));
        assert_eq!(second["next_page_token"], Value::Null);
        let answer = call(
            &client,
            GET_SESSION_TIMELINE,
            json!({
                "session_id": session, "limit": 1, "page_token": token
            }),
        )
        .await;
        assert_eq!(
            linked_route_body(&answer, &format!("/sessions/{session}")),
            second
        );
        client.cancel().await.expect("the client stops");
    }

    #[derive(Debug)]
    struct SlowCallFixture {
        session: Box<str>,
        slow_call: Box<str>,
        equal_call: Box<str>,
    }

    /// A session and its two calls, above and at a unique model's threshold from another session.
    async fn seed_slow_calls(app: &Arc<App>) -> SlowCallFixture {
        let tenant = site_tenant();
        let (baseline, session, slow_call, equal_call) = (new_id(), new_id(), new_id(), new_id());
        let model = format!("slow-{}", new_id());
        let writer = raw_client();
        #[expect(
            clippy::literal_string_with_formatting_args,
            reason = "bound ClickHouse placeholders, not Rust formatting arguments"
        )]
        writer.query(
            "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness) VALUES \
             ({tenant:UUID}, unhex({session:String}), '2026-11-01 00:00:00', 'claude-code.otel', 'claude-code')"
        ).param("tenant", tenant.to_string()).param("session", &session)
            .execute().await.expect("inserts the viewed session");
        // The first OTel-only call's display span crosses midnight; its canonical day does not.
        let timings: Vec<_> = (0..20)
            .map(|_| (new_id(), "2026-10-31 12:00:00", &baseline, 100))
            .chain([
                (slow_call.clone(), "2026-11-01 00:00:00", &session, 101),
                (equal_call.clone(), "2026-11-01 00:00:01", &session, 100),
            ])
            .collect();
        #[expect(
            clippy::literal_string_with_formatting_args,
            reason = "bound ClickHouse placeholders, not Rust formatting arguments"
        )]
        writer
            .query(
                "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
                 requested_model, duration_ms) SELECT {tenant:UUID}, unhex(timing.call), \
                 toDateTime64(timing.ts, 9, 'UTC'), 'claude-code.otel', unhex(timing.session), \
                 {model:String}, timing.duration_ms FROM (SELECT arrayJoin({timings:Array(Tuple(\
                 call String, ts String, session String, duration_ms UInt64))}) AS timing) AS calls"
            )
            .param("tenant", tenant.to_string())
            .param("model", model)
            .param("timings", timings)
            .execute()
            .await
            .expect("inserts model timings");
        let viewed = session.parse().expect("a session id");
        store_call_lines_on(
            &writer,
            tenant,
            &[baseline.parse().expect("a session id"), viewed],
        )
        .await;
        store_session_facts_on(&app.stores, tenant, &[&session]).await;
        store_session_batch_on(
            &writer,
            tenant,
            viewed,
            (
                scry_query::SESSION_STEPS_CONSUMER,
                scry_query::SESSION_STEPS_VERSION,
            ),
            &scry_query::session_steps_insert_sql(scry_query::SESSIONS_PARAM_SQL),
        )
        .await;
        let viewed_day = "2026-11-01".parse().expect("a date");
        store_slow_thresholds_on(&writer, tenant, &[viewed_day]).await;
        SlowCallFixture {
            session: session.into_boxed_str(),
            slow_call: slow_call.into_boxed_str(),
            equal_call: equal_call.into_boxed_str(),
        }
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn the_session_tools_refuse_what_the_routes_refuse() {
        let app = app(site_tenant()).await;
        let client = connect(Arc::clone(&app)).await;
        let range = "from=2026-11-01T00:00:00Z&to=2026-11-02T00:00:00Z";
        let (from, to) = ("2026-11-01T00:00:00Z", "2026-11-02T00:00:00Z");
        let missing = new_id();
        for (name, arguments, uri, kind) in [
            (
                SEARCH_MESSAGES,
                json!({ "q": " ", "from": from, "to": to }),
                format!("/api/v0/search?q=%20&{range}"),
                "/problems/invalid-request",
            ),
            (
                GET_SESSION,
                json!({ "session_id": missing }),
                format!("/api/v0/sessions/{missing}"),
                "/problems/not-found",
            ),
            (
                GET_SESSION_TIMELINE,
                json!({ "session_id": missing }),
                format!("/api/v0/sessions/{missing}/timeline"),
                "/problems/not-found",
            ),
            (
                GET_TRANSCRIPT,
                json!({ "session_id": missing, "page_token": "zz" }),
                format!("/api/v0/sessions/{missing}/messages?page_token=zz"),
                "/problems/invalid-request",
            ),
            (
                LIST_SESSIONS,
                json!({ "from": to, "to": from }),
                format!("/api/v0/sessions?from={to}&to={from}"),
                "/problems/invalid-request",
            ),
        ] {
            let refused = problem(&call(&client, name, arguments).await);
            let (_, _, routed) = send(&app, "GET", &uri, None).await;
            assert_eq!(refused["type"], kind, "{name}");
            assert_eq!(refused, routed, "{name}");
        }
        client.cancel().await.expect("the client stops");
    }

    /// Words of every prompt [`write_prompts`] writes, and of nothing else.
    const PROMPT_WORDS: &str = "before the launch";

    /// Gives [`write_ranked_sessions`]' sessions of `tenant` a prompt each, its secret masked,
    /// after a message their harness wrote: 21, root of its subagent 22, and 24 have no title, and
    /// 23 has one.
    async fn write_prompts(app: &App, client: &clickhouse::Client, tenant: TenantId) {
        let id = |n| id_literal_for(tenant, n);
        let at = "'2026-11-01 10:00:00'";
        let mut statements = vec![
            format!(
                "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness, \
                 parent_session_id, root_session_id, relation) VALUES \
                 ('{tenant}', {root}, {at}, {claude}, NULL, NULL, NULL), \
                 ('{tenant}', {}, {at}, {claude}, {root}, {root}, 'subagent'), \
                 ('{tenant}', {}, {at}, {claude}, NULL, NULL, NULL), \
                 ('{tenant}', {}, {at}, 'codex.rollout', 'codex', NULL, NULL, NULL)",
                id(22),
                id(23),
                id(24),
                root = id(21),
                claude = "'claude-code.transcript', 'claude-code'",
            ),
            format!(
                "INSERT INTO core_session_event (tenant_id, event_id, ts, stream, session_id, \
                 kind, title) VALUES \
                 ('{tenant}', {}, {at}, 'claude-code.transcript', {}, 'ai-title', 'Ship the parser')",
                id(50),
                id(23)
            ),
        ];
        for session in 21..=24 {
            for (offset, is_injected, text) in [
                (0, true, "<environment_context>".to_owned()),
                (
                    1,
                    false,
                    format!("Rotate [secret:test-rule:0] {PROMPT_WORDS} of {session}\\nThen push"),
                ),
            ] {
                let event = id(session * 10 + offset);
                let row = format!(
                    "'{tenant}', {event}, '2026-11-01 10:00:0{offset}', 'claude-code.transcript', {}",
                    id(session)
                );
                statements.push(format!(
                    "INSERT INTO core_message (tenant_id, event_id, ts, stream, session_id, role, \
                     is_injected) VALUES ({row}, 'user', {is_injected})"
                ));
                statements.push(format!(
                    "INSERT INTO core_content_messages (tenant_id, event_id, ts, stream, \
                     session_id, blocks, text, secrets) VALUES \
                     ({row}, '[]', '{text}', ['tok-synthetic'])"
                ));
            }
        }
        for statement in statements {
            client
                .query(&statement)
                .execute()
                .await
                .expect("writes the prompts' rows");
        }
        let sessions = [21, 22, 23, 24].map(|n| hex_id_for(tenant, n));
        store_session_facts_on(
            &app.stores,
            tenant,
            &sessions.each_ref().map(String::as_str),
        )
        .await;
    }

    /// How many statements on `database` read message text so far.
    async fn count_prompt_reads(database: &DedicatedDatabase) -> u64 {
        query_log(
            &client_on(database),
            OwnQueries::InDatabase(database),
            "count()",
            "type = 'QueryFinish' AND query_kind = 'Select' \
             AND query LIKE '%FROM core_content_messages%' AND query NOT LIKE '%query_log%'",
        )
        .await
        .fetch_one()
        .await
        .expect("reads the query log")
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn an_untitled_sessions_first_prompt_is_on_the_web_apps_routes_in_one_read_a_page() {
        let database = DedicatedDatabase::new("first-prompt");
        let tenant = TenantId::from_uuid(uuid::Uuid::from_u128(random()));
        let app = app_reading((*database).clone(), tenant).await;
        let writer = client_on(&database);
        write_ranked_sessions(&app, &writer, tenant).await;
        write_prompts(&app, &writer, tenant).await;
        crate::stored_tests::count_calls(&app, &writer, tenant).await;
        let range = "from=2026-11-01T00:00:00Z&to=2026-11-02T00:00:00Z";
        let [root, child, titled, codex] = [21, 22, 23, 24].map(|n| hex_id_for(tenant, n));
        let line = |n| json!(format!("Rotate [secret:test-rule:0] {PROMPT_WORDS} of {n}"));
        // Each session an answer lists, by its id, with its title and first prompt.
        let names = |sessions: Vec<&Value>, id: &str| -> BTreeMap<String, (Value, Value)> {
            sessions
                .into_iter()
                .map(|session| {
                    let id = session[id].as_str().expect("an id").to_owned();
                    (
                        id,
                        (session["title"].clone(), session["first_prompt"].clone()),
                    )
                })
                .collect()
        };
        let items = |answer: &Value| answer["items"].as_array().expect("items").clone();
        let untitled = |n| (Value::Null, line(n));
        let ship = (json!("Ship the parser"), Value::Null);
        let roots = BTreeMap::from([
            (root.clone(), untitled(21)),
            (titled.clone(), ship.clone()),
            (codex.clone(), untitled(24)),
        ]);

        let page = items(&route_get(&app, &format!("/api/v0/sessions?{range}")).await);
        let listed = page.iter().map(|item| &item["session"]).collect();
        assert_eq!(names(listed, "id"), roots);
        assert_eq!(
            count_prompt_reads(&database).await,
            1,
            "three rows, one read"
        );

        let detail = route_get(&app, &format!("/api/v0/sessions/{root}?include_tree=true")).await;
        assert_eq!(detail["session"]["first_prompt"], line(21));
        let nodes = detail["root_tree"]["nodes"].as_array().expect("nodes");
        // A subagent's prompt is its parent's model's, which no person typed.
        assert_eq!(
            names(nodes.iter().map(|node| &node["session"]).collect(), "id"),
            BTreeMap::from([
                (root.clone(), untitled(21)),
                (child.clone(), (Value::Null, Value::Null)),
            ])
        );

        let costliest =
            items(&route_get(&app, &format!("/api/v0/usage/sessions?{range}&tree=true")).await);
        assert_eq!(names(costliest.iter().collect(), "session_id"), roots);

        // A session with a title has nothing to read, nor has a subagent, nor a list asked for no
        // prompts.
        let before = count_prompt_reads(&database).await;
        let titled = route_get(&app, &format!("/api/v0/sessions/{titled}")).await;
        assert_eq!(titled["session"]["title"], ship.0);
        route_get(&app, &format!("/api/v0/sessions/{child}")).await;
        let unread = format!("/api/v0/sessions?{range}&first_prompts=false");
        let unread = items(&route_get(&app, &unread).await);
        assert_eq!(unread.len(), 3);
        for item in unread {
            assert_eq!(item["session"]["first_prompt"], Value::Null, "{item}");
        }
        assert_eq!(count_prompt_reads(&database).await, before);
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn no_session_tool_nor_table_query_sql_reads_holds_a_first_prompt() {
        let database = DedicatedDatabase::new("first-prompt-mcp");
        let tenant = TenantId::from_uuid(uuid::Uuid::from_u128(random()));
        let app = app_reading((*database).clone(), tenant).await;
        let writer = client_on(&database);
        write_ranked_sessions(&app, &writer, tenant).await;
        write_prompts(&app, &writer, tenant).await;
        crate::stored_tests::count_calls(&app, &writer, tenant).await;
        let client = connect(Arc::clone(&app)).await;
        let (from, to) = ("2026-11-01T00:00:00Z", "2026-11-02T00:00:00Z");
        let root = hex_id_for(tenant, 21);
        for (tool, arguments) in [
            (LIST_SESSIONS, json!({ "from": from, "to": to })),
            (GET_SESSION, json!({ "session_id": root })),
            (GET_SESSION_TREE, json!({ "session_id": root })),
            (
                LIST_COSTLIEST_SESSIONS,
                json!({ "from": from, "to": to, "tree": true }),
            ),
        ] {
            let answer = json!(call(&client, tool, arguments).await).to_string();
            assert!(answer.contains(&root), "{tool}: {answer}");
            assert!(!answer.contains(PROMPT_WORDS), "{tool}: {answer}");
        }

        let query = async |sql: &str| {
            let arguments = json!({ "sql": sql, "from": from, "to": to });
            let answer = call(&client, QUERY_SQL, arguments).await;
            let content = answer
                .structured_content
                .unwrap_or_else(|| panic!("{sql}: {:?}", answer.content));
            content["rows"].clone()
        };
        let holding = async |table: &str, words: &str| {
            query(&format!(
                "SELECT toUInt8(count() > 0) FROM {table} WHERE position(toString(tuple(*)), '{words}') > 0"
            ))
            .await
        };
        // The search finds words a table holds.
        assert_eq!(
            holding("core_session_fact", "Ship the parser").await,
            json!([[1]])
        );
        let tables = query(
            "SELECT name FROM system.tables WHERE database = currentDatabase() \
             AND engine LIKE '%MergeTree'",
        )
        .await;
        let tables = tables.as_array().expect("rows");
        assert!(tables.len() > 20, "{tables:?}");
        for table in tables {
            let table = table[0].as_str().expect("a name");
            assert_eq!(holding(table, PROMPT_WORDS).await, json!([[0]]), "{table}");
        }
        client.cancel().await.expect("the client stops");
    }
}
