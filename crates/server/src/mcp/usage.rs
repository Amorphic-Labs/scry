//! The usage tools, each answering as the usage-cost route it names does: the Usage page's
//! headline figures and the costliest sessions of a range.

use std::sync::Arc;

use rmcp::model::{JsonObject, Tool};
use scry_query::{Registry, TimeRange, TimeZones};

use super::answer::{ANSWER_BYTES_MAX, Answer, Listed, range_param};
use super::tools::{
    known_arguments, list_range, output_schema, parameters_schema, read_only_hints, tool,
};
use crate::api::usage_cost::{
    self, CostliestSessions, CostliestSessionsParams, UsageFigures, UsageFiguresParams,
};
use crate::caller::Caller;
use crate::features::USAGE_PATH;
use crate::{App, Problem};

/// The name of the tool that reads the Usage page's headline figures.
pub(super) const GET_USAGE_FIGURES: &str = "get_usage_figures";

/// The name of the tool that lists the costliest sessions of a range.
pub(super) const LIST_COSTLIEST_SESSIONS: &str = "list_costliest_sessions";

/// `get_usage_figures`' description and arguments: `GET /api/v0/usage/figures`' parameters.
pub(super) fn get_usage_figures_tool(_registry: &Registry, _time_zones: &TimeZones) -> Tool {
    tool(
        GET_USAGE_FIGURES,
        format!(
            "Reads the Usage page's headline figures over a range, and over a compared \
             range when `compared_from` and `compared_to` are given, in one read: estimated cost \
             by billing kind (each kind apart; their sum is the total at API prices, not money \
             spent), tokens, model calls, sessions, the cache-read share and the tokens of each \
             model without a price, which the cost leaves out, each as its totals, its series by `bucket` and its headline totals. Every series holds a \
             point of about 60 bytes per bucket of the range, so keep the range to few \
             buckets: a week at `1h` is 168 points a series, and eight series of it fill the \
             {ANSWER_BYTES_MAX}-byte answer. An answer past it keeps the figures that fit, in \
             order, and `cut` says how many it dropped."
        ),
        parameters_schema::<usage_cost::__path_usage_figures>(),
        output_schema::<UsageFigures>(),
        read_only_hints(),
    )
}

/// Reads the headline figures, as `GET /api/v0/usage/figures` does.
pub(super) async fn get_usage_figures(
    app: &Arc<App>,
    caller: Caller,
    arguments_object: JsonObject,
) -> Result<Answer, Problem> {
    let schema = parameters_schema::<usage_cost::__path_usage_figures>();
    let params: UsageFiguresParams = known_arguments(&arguments_object, &schema)?;
    let range = list_range(&arguments_object, &schema)?;
    let app_path = usage_path(range.0);
    let (figures, read) = usage_cost::read_figures(app, caller, params, range.0).await?;
    let mut answer =
        crate::normalize::run_off_workers(move || Answer::new(&figures, figures_list())).await;
    answer.usage = Some(read);
    Ok(answer.with_app_path(app_path))
}

/// The list a cut of `get_usage_figures`' answer shortens, dropping the last figures first: their
/// series by `bucket` pass the answer's budget long before the route's bucket limit does.
fn figures_list() -> Listed {
    Listed::Whole {
        key: "figures",
        rest: "a coarser `bucket` or a narrower range answers whole".to_owned(),
    }
}

/// `list_costliest_sessions`' description and arguments: `GET /api/v0/usage/sessions`'
/// parameters.
pub(super) fn list_costliest_sessions_tool(_registry: &Registry, _time_zones: &TimeZones) -> Tool {
    tool(
        LIST_COSTLIEST_SESSIONS,
        "Lists the sessions with the highest estimated cost over a range, by the total at API \
         prices (`rank_by` `total`, the default, every billing kind added), by money spent \
         (`spent`) or by plan value (`plan_value`), each with its cost by billing kind; with \
         `tree` true, the root sessions whose whole trees cost the most in the range."
            .to_owned(),
        parameters_schema::<usage_cost::__path_costliest_sessions>(),
        output_schema::<CostliestSessions>(),
        read_only_hints(),
    )
}

/// Lists the costliest sessions, as `GET /api/v0/usage/sessions` does but without their first
/// prompts, which are message text.
pub(super) async fn list_costliest_sessions(
    app: &Arc<App>,
    caller: Caller,
    arguments_object: JsonObject,
) -> Result<Answer, Problem> {
    let schema = parameters_schema::<usage_cost::__path_costliest_sessions>();
    let params: CostliestSessionsParams = known_arguments(&arguments_object, &schema)?;
    let range = list_range(&arguments_object, &schema)?;
    // The app shows its money on the basis the sessions rank by.
    let app_path = format!("{}{}", usage_path(range.0), params.rank_by.app_param());
    let sessions = usage_cost::ranked_sessions(app, caller, params, range).await?;
    Ok(Answer::new(&sessions, costliest_sessions_list()).with_app_path(app_path))
}

/// The list a cut of `list_costliest_sessions`' answer shortens, dropping the lowest ranked first.
/// The Usage page shows fewer sessions, ranked by its own basis, so the note names the tool's own
/// arguments.
fn costliest_sessions_list() -> Listed {
    Listed::Whole {
        key: "items",
        rest: "a smaller `limit` or a narrower range answers whole".to_owned(),
    }
}

/// The web app's Usage page over `range`.
fn usage_path(range: TimeRange) -> String {
    format!("{USAGE_PATH}?{}", range_param(range))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use scry_schema::TenantId;
    use scry_store::test_util::{DedicatedDatabase, hex_id_for, random};
    use serde_json::{Value, json};
    use uuid::Uuid;

    use super::*;
    use crate::mcp::tools::tests::{call, connect, linked_route_body, route_get};
    use crate::stored_tests::{app_reading, client_on, write_ranked_sessions};

    #[test]
    fn figures_past_the_budget_keep_the_figures_that_fit_and_say_how_to_read_the_rest() {
        // A week at `15m` with one call: each figure's one series holds 672 empty points.
        let point = json!({ "start": "2026-12-01T00:00:00Z", "samples": 0, "values": [0.0] });
        let response = json!({ "series": [{ "dimensions": [], "points": vec![point; 672] }] });
        let figure = |metric: &str| {
            json!({
                "metric": metric,
                "current": { "total": {}, "buckets": response, "headline": {} },
                "compared": null,
            })
        };
        let figures = json!({
            "figures": [figure("usage.calls"), figure("usage.sessions"), figure("usage.cache_read_share")],
            "first_line_at": null,
        });
        let content = Answer::new(&figures, figures_list())
            .into_result(None, Duration::ZERO)
            .expect("an answer that keeps the figures that fit")
            .structured_content
            .expect("a structured answer");
        let kept: Vec<&Value> = content["figures"]
            .as_array()
            .expect("figures")
            .iter()
            .map(|figure| &figure["metric"])
            .collect();
        assert_eq!(kept, [&json!("usage.calls")]);
        assert_eq!(
            content["cut"],
            json!(
                "kept 1 of 3 figures to fit the 80000-byte answer budget; a coarser `bucket` or \
                 a narrower range answers whole"
            )
        );
    }

    #[test]
    fn a_first_figure_past_the_budget_is_refused_with_how_to_narrow_it() {
        // Two weeks at `15m`: the first figure's one series alone holds 1,344 points.
        let point = json!({ "start": "2026-12-01T00:00:00Z", "samples": 0, "values": [0.0] });
        let response = json!({ "series": [{ "dimensions": [], "points": vec![point; 1344] }] });
        let figures = json!({
            "figures": [{
                "metric": "usage.cost_estimated",
                "current": { "total": {}, "buckets": response, "headline": {} },
                "compared": null,
            }],
            "first_line_at": null,
        });
        let refused = Answer::new(&figures, figures_list())
            .into_result(None, Duration::ZERO)
            .expect_err("a refusal");
        let detail = json!(refused)["detail"].clone();
        let detail = detail.as_str().expect("a detail");
        assert!(
            detail.contains("past the 80000-byte answer budget"),
            "{detail}"
        );
        assert!(
            detail.ends_with("a coarser `bucket` or a narrower range answers whole"),
            "{detail}"
        );
    }

    #[test]
    fn costliest_sessions_past_the_budget_say_how_this_tool_reads_the_rest() {
        let items: Vec<Value> = (0..100)
            .map(|n| json!({ "session_id": format!("{n:0>2000}") }))
            .collect();
        let content = Answer::new(&json!({ "items": items }), costliest_sessions_list())
            .into_result(None, Duration::ZERO)
            .expect("an answer that keeps the sessions that fit")
            .structured_content
            .expect("a structured answer");
        let note = content["cut"].as_str().expect("a cut note");
        assert!(note.contains("a smaller `limit`"), "{note}");
        assert!(!note.contains("app_url"), "{note}");
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn the_usage_tools_answer_as_the_usage_routes() {
        let database = DedicatedDatabase::new("mcp-usage");
        let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
        let app = app_reading((*database).clone(), tenant).await;
        write_ranked_sessions(&app, &client_on(&database), tenant).await;
        crate::stored_tests::count_calls(&app, &client_on(&database), tenant).await;
        let client = connect(Arc::clone(&app)).await;
        let (from, to) = ("2026-11-01T00:00:00Z", "2026-11-02T00:00:00Z");
        let usage = format!("/usage?range={from}/{to}");

        // The tokens figure holds the seeded calls' series.
        let figures = route_get(
            &app,
            &format!("/api/v0/usage/figures?from={from}&to={to}&bucket=1h&time_zone=UTC"),
        )
        .await;
        assert!(
            figures["figures"][1]["current"]["buckets"]["series"]
                .as_array()
                .is_some_and(|series| !series.is_empty()),
            "{figures}"
        );
        let answer = call(
            &client,
            GET_USAGE_FIGURES,
            json!({ "from": from, "to": to, "bucket": "1h", "time_zone": "UTC" }),
        )
        .await;
        assert_eq!(linked_route_body(&answer, &usage), figures);

        // Each answer names its first session, which `tree` and `rank_by` pick, and `limit` keeps
        // it alone; a link ranks the page's sessions by the same basis.
        let [root, plan, unknown] = [21, 23, 24].map(|n| hex_id_for(tenant, n));
        let by_spent = format!("{usage}&basis=spent");
        let by_plan_value = format!("{usage}&basis=plan_value");
        for (arguments, query, first, link) in [
            (
                json!({ "from": from, "to": to, "limit": 1, "tree": true }),
                "limit=1&tree=true",
                &unknown,
                &usage,
            ),
            (
                json!({ "from": from, "to": to, "limit": 1, "tree": true, "rank_by": "spent" }),
                "limit=1&tree=true&rank_by=spent",
                &root,
                &by_spent,
            ),
            (
                json!({ "from": from, "to": to, "limit": 1, "rank_by": "plan_value" }),
                "limit=1&rank_by=plan_value",
                &plan,
                &by_plan_value,
            ),
        ] {
            let sessions = route_get(
                &app,
                &format!("/api/v0/usage/sessions?from={from}&to={to}&{query}"),
            )
            .await;
            let ids: Vec<&Value> = sessions["items"]
                .as_array()
                .expect("sessions")
                .iter()
                .map(|item| &item["session_id"])
                .collect();
            assert_eq!(ids, [&json!(first)], "{query}");
            let answer = call(&client, LIST_COSTLIEST_SESSIONS, arguments).await;
            assert_eq!(linked_route_body(&answer, link), sessions, "{query}");
        }
        client.cancel().await.expect("the client stops");
    }
}
