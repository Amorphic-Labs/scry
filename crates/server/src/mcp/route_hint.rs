//! The `route_hint` tool, answering as `GET /api/v0/quota/route-hint` does: where to run the next
//! task, per task and never pooling subscriptions.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use rmcp::model::{JsonObject, Tool};
use scry_query::{Registry, TimeZones};

use super::answer::{Answer, Listed};
use super::tools::{known_arguments, output_schema, parameters_schema, read_only_hints, tool};
use crate::api::Params;
use crate::api::quota::{self, RouteHint, RouteHintParams};
use crate::caller::Caller;
use crate::features::QUOTA_PATH;
use crate::{App, Problem};

/// The name of the tool that ranks where to run the next task.
pub(super) const ROUTE_HINT: &str = "route_hint";

/// `route_hint`'s description and arguments: `GET /api/v0/quota/route-hint`'s parameters.
pub(super) fn route_hint_tool(_registry: &Registry, _time_zones: &TimeZones) -> Tool {
    tool(
        ROUTE_HINT,
        "Ranks the logins (harness and account) the next task could run on, best first, each by \
         its tightest quota window now, with why it ranks there; every window of the login \
         comes with its used share, its runway at the recent rate and its reset. Each option is \
         one login: run a whole task on one, never split or pool subscriptions. `harness` \
         narrows the options to one harness."
            .to_owned(),
        parameters_schema::<quota::__path_route_hint>(),
        output_schema::<RouteHint>(),
        read_only_hints(),
    )
}

/// Ranks the logins, as `GET /api/v0/quota/route-hint` does.
pub(super) async fn route_hint(
    app: &Arc<App>,
    caller: Caller,
    arguments_object: JsonObject,
) -> Result<Answer, Problem> {
    let schema = parameters_schema::<quota::__path_route_hint>();
    let params: RouteHintParams = known_arguments(&arguments_object, &schema)?;
    let Json(hint) = quota::route_hint(State(Arc::clone(app)), caller, Params(params)).await?;
    let list = Listed::Whole {
        key: "options",
        rest: "`app_url` shows every login's windows".to_owned(),
    };
    Ok(Answer::new(&hint, list).with_app_path(QUOTA_PATH.to_owned()))
}

#[cfg(test)]
mod tests {
    use chrono::{TimeDelta, Utc};
    use scry_store::test_util::{random, site_tenant};
    use serde_json::{Value, json};

    use super::*;
    use crate::mcp::tools::tests::{call, connect, linked_route_body, route_get};
    use crate::stored_tests::{app, raw_client};

    /// Writes one reading of a Claude Code login and one of a Codex login of the site's tenant,
    /// fetched an hour ago, with no runway and a reset 3 days on, so the answer doesn't change
    /// between two reads.
    async fn write_readings(claude_account: &str, codex_account: &str) {
        #[expect(
            clippy::disallowed_methods,
            reason = "the route hint reads the readings of the days before now"
        )]
        let now = Utc::now();
        let format = "%Y-%m-%d %H:%M:%S";
        let fetched_at = (now - TimeDelta::hours(1)).format(format);
        let resets_at = (now + TimeDelta::days(3)).format(format);
        let tenant = site_tenant();
        let sql = format!(
            "INSERT INTO core_quota_sample (tenant_id, event_id, ts, stream, harness, account, \
             window, used_basis_points, resets_at, fetched_at, source) VALUES \
             ('{tenant}', unhex('{:032x}'), '{fetched_at}', 'claude-code.quota', 'claude-code', \
              '{claude_account}', 'five_hour', 4000, '{resets_at}', '{fetched_at}', 'usage_request'), \
             ('{tenant}', unhex('{:032x}'), '{fetched_at}', 'codex.quota', 'codex', \
              '{codex_account}', 'seven_day', 2000, '{resets_at}', '{fetched_at}', 'app_server')",
            random(),
            random()
        );
        raw_client()
            .query(&sql)
            .execute()
            .await
            .expect("inserts the samples");
    }

    /// The options of a route hint answer whose account is `account`.
    fn options_of<'a>(hint: &'a Value, account: &str) -> Vec<&'a Value> {
        hint["options"]
            .as_array()
            .expect("a list")
            .iter()
            .filter(|option| option["account"] == account)
            .collect()
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn route_hint_answers_as_the_route_and_narrows_to_one_harness() {
        // The feature reader reads only the site's tenant; random accounts keep other runs'
        // readings apart.
        let app = app(site_tenant()).await;
        let (claude, codex) = (
            format!("acct-{:08x}", random() >> 96),
            format!("acct-{:08x}", random() >> 96),
        );
        write_readings(&claude, &codex).await;
        let client = connect(Arc::clone(&app)).await;

        let answer = call(&client, ROUTE_HINT, json!({ "harness": "codex" })).await;
        let hint = linked_route_body(&answer, QUOTA_PATH);
        assert_eq!(
            hint,
            route_get(&app, "/api/v0/quota/route-hint?harness=codex").await
        );
        let options = hint["options"].as_array().expect("a list");
        assert!(
            options.iter().all(|option| option["harness"] == "codex"),
            "{hint}"
        );
        let [option] = options_of(&hint, &codex)[..] else {
            panic!("one option of {codex}: {hint}");
        };
        assert_eq!(option["tightest"]["window"], "seven_day");
        assert_eq!(option["tightest"]["used_percent"], 20.0);
        assert_eq!(option["windows"], json!([option["tightest"]]));

        // Without a harness, every login is an option.
        let every = route_get(&app, "/api/v0/quota/route-hint").await;
        assert_eq!(options_of(&every, &claude).len(), 1, "{every}");
        assert_eq!(options_of(&every, &codex).len(), 1, "{every}");
        client.cancel().await.expect("the client stops");
    }
}
