//! The `list_error_groups` tool, answering as `GET /api/v0/tools/error-groups` does: a range's
//! failures grouped by fingerprint, tool and shell program.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use rmcp::model::{JsonObject, Tool};
use scry_feature_tools::ERROR_GROUPS_MAX;
use scry_query::{Registry, TimeZones};

use super::answer::{Answer, Listed, range_param};
use super::tools::{
    known_arguments, list_range, output_schema, parameters_schema, read_only_hints, tool,
};
use crate::api::Params;
use crate::api::tools::{self, ErrorGroupList, ErrorGroupsParams};
use crate::caller::Caller;
use crate::features::TOOLS_PATH;
use crate::{App, Problem};

/// The name of the tool that lists a range's error groups.
pub(super) const LIST_ERROR_GROUPS: &str = "list_error_groups";

/// `list_error_groups`' description and arguments: `GET /api/v0/tools/error-groups`' parameters.
pub(super) fn list_error_groups_tool(_registry: &Registry, _time_zones: &TimeZones) -> Tool {
    tool(
        LIST_ERROR_GROUPS,
        format!(
            "Lists the failures of a range grouped by fingerprint, tool and shell program, the \
             most recently seen first, at most {ERROR_GROUPS_MAX}: failed model requests, tool \
             calls and hook runs, each group with its failure and session counts, first and last \
             time, message template and latest failure, and each harness refusal rule as one \
             group. A probe, a program whose exit code 1 means no match or false (such as `rg` \
             or `diff`) run as a line's last stage, is counted apart in `probe_totals`. \
             `actionable` keeps the groups a person would act on. `is_truncated` says whether \
             the range holds more groups than the route lists; an answer cut to fit says so in \
             `cut`. The groups carry message templates, which are content."
        ),
        parameters_schema::<tools::__path_error_groups>(),
        output_schema::<ErrorGroupList>(),
        read_only_hints(),
    )
}

/// Lists a range's error groups, as `GET /api/v0/tools/error-groups` does.
pub(super) async fn list_error_groups(
    app: &Arc<App>,
    caller: Caller,
    arguments_object: JsonObject,
) -> Result<Answer, Problem> {
    // The route's two parameter types each read their own keys of the one query string.
    let schema = parameters_schema::<tools::__path_error_groups>();
    let params: ErrorGroupsParams = known_arguments(&arguments_object, &schema)?;
    let range = list_range(&arguments_object, &schema)?;
    let app_path = format!("{TOOLS_PATH}?{}", range_param(range.0));
    let Json(groups) =
        tools::error_groups(State(Arc::clone(app)), caller, Params(params), range).await?;
    Ok(Answer::new(&groups, error_groups_list()).with_app_path(app_path))
}

/// The list a cut of `list_error_groups`' answer shortens, dropping the least recently seen
/// first. The tools page opens on its own scope, so the note names the tool's own arguments.
fn error_groups_list() -> Listed {
    Listed::Whole {
        key: "error_groups",
        rest: "a narrower range, or `actionable` true, answers with fewer groups".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use scry_schema::TenantId;
    use scry_store::test_util::{DedicatedDatabase, id_literal_for, random};
    use serde_json::{Value, json};
    use uuid::Uuid;

    use super::*;
    use crate::mcp::tools::tests::{call, connect, linked_route_body, route_get};
    use crate::stored_tests::{app_reading, client_on};

    #[test]
    fn error_groups_past_the_budget_say_how_this_tool_reads_the_rest() {
        let groups: Vec<Value> = (0..100)
            .map(|n| json!({ "id": format!("{n:0>2000}") }))
            .collect();
        let body = json!({ "error_groups": groups, "is_truncated": false, "probe_totals": [] });
        let content = Answer::new(&body, error_groups_list())
            .into_result(None, Duration::ZERO)
            .expect("an answer that keeps the groups that fit")
            .structured_content
            .expect("a structured answer");
        let note = content["cut"].as_str().expect("a cut note");
        assert!(note.contains("`actionable`"), "{note}");
        assert!(!note.contains("app_url"), "{note}");
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn list_error_groups_answers_as_the_route() {
        let database = DedicatedDatabase::new("mcp-error-groups");
        let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
        let app = app_reading((*database).clone(), tenant).await;

        // A failed hook run, whose group is actionable, and a tool call that failed once, whose
        // group isn't.
        let [session, hook_run, tool_call] = [1, 2, 3].map(|n| id_literal_for(tenant, n));
        let client = client_on(&database);
        for insert in [
            format!(
                "INSERT INTO core_hook_run (tenant_id, event_id, ts, stream, session_id, \
                 start_time, status, exit_code, error_fingerprint, event) VALUES \
                 ('{tenant}', {hook_run}, '2026-01-01 10:00:00', 'claude-code.hook', {session}, \
                  '2026-01-01 10:00:00', 'error', 2, 11, 'PreToolUse')"
            ),
            format!(
                "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, \
                 end_time, status, exit_code, error_fingerprint) VALUES \
                 ('{tenant}', {tool_call}, '2026-01-01 10:01:00', 'claude-code.transcript', \
                  {session}, '2026-01-01 10:01:00', 'error', 2, 12)"
            ),
        ] {
            client
                .query(&insert)
                .execute()
                .await
                .expect("writes a failure");
        }
        let (from, to) = ("2026-01-01T00:00:00Z", "2026-01-02T00:00:00Z");
        let groups = format!("/api/v0/tools/error-groups?from={from}&to={to}");
        let kinds = |body: &Value| -> Vec<Value> {
            body["error_groups"]
                .as_array()
                .expect("groups")
                .iter()
                .map(|group| group["failure"]["kind"].clone())
                .collect()
        };
        let every = route_get(&app, &groups).await;
        assert_eq!(kinds(&every).len(), 2, "{every}");
        let actionable = route_get(&app, &format!("{groups}&actionable=true")).await;
        assert_eq!(kinds(&actionable), [json!("hook_run")], "{actionable}");

        let mcp = connect(Arc::clone(&app)).await;
        let answer = call(
            &mcp,
            LIST_ERROR_GROUPS,
            json!({ "from": from, "to": to, "actionable": true }),
        )
        .await;
        assert_eq!(
            linked_route_body(&answer, &format!("/tools?range={from}/{to}")),
            actionable
        );
        mcp.cancel().await.expect("the client stops");
    }
}
