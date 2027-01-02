//! `list_sessions`: what ran.

use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use rmcp::model::JsonObject;
use scry_query::TimeRange;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::answer::{Answer, List, Slice, Total, query_list_value, query_value, range_param};
use super::session_row::{SessionRow, nothing_found, read_sessions};
use super::tools::{arguments, range_of};
use crate::api::PageLimit;
use crate::api::sessions::HarnessFilter;
use crate::caller::Caller;
use crate::features::SESSIONS_PATH;
use crate::{App, Problem};

pub(super) const LIST_SESSIONS: &str = "list_sessions";

pub(super) const DESCRIPTION: &str = "Lists the sessions that started in a range, the newest first: what ran, where, how it ended, \
     how long it took and what it used. Figures take in its subagents, but for `own_turns`. \
     `cost_usd` values every token at API prices; `spent_usd` is the part no plan covers. \
     `read_session` reads one by its id.";

/// Which sessions to list; every argument may be left out.
#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Arguments {
    /// Text in the session's title, its project or its id, in any case.
    search: Option<String>,
    /// The absolute folder the session started in, such as your own working folder.
    folder: Option<String>,
    /// Only the sessions of this agent.
    #[schema(inline)]
    harness: Option<HarnessFilter>,
    /// How it ended; `unknown` for one still running or without a recorded end.
    #[schema(inline)]
    status: Option<EndStatus>,
    /// What comes first; `started` when absent.
    #[schema(inline)]
    sort: Option<Sort>,
    /// Also list the sessions a program started; false when absent.
    #[serde(default)]
    background: bool,
    /// The start: an age such as `7d` or `12h`, a day such as `2026-12-31`, or an RFC 3339 time
    /// with an offset; 7 days ago when absent.
    from: Option<String>,
    /// The end, in the same forms; now when absent. A day counts in full.
    to: Option<String>,
    /// The most sessions to answer, 1 to 50; 20 when absent.
    limit: Option<u32>,
    /// How many to pass over first.
    skip: Option<u32>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum EndStatus {
    Ok,
    Error,
    Cancelled,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum Sort {
    Started,
    Cost,
    Tokens,
    Duration,
    Errors,
}

/// The name `value`, a plain enum, has in JSON.
fn name_of(value: impl Serialize) -> Option<String> {
    serde_json::to_value(value)
        .ok()?
        .as_str()
        .map(str::to_owned)
}

pub(super) async fn answer(
    app: &Arc<App>,
    caller: Caller,
    now: DateTime<Utc>,
    given: JsonObject,
) -> Result<Answer, Problem> {
    let Arguments {
        search,
        folder,
        harness,
        status,
        sort,
        background,
        from,
        to,
        limit,
        skip,
    } = arguments(given)?;
    let slice = Slice::new(skip, limit, PageLimit::MAX)?;
    let range = range_of(app, now, from, to, TimeDelta::days(7)).await?;
    let filters: Vec<(&str, String)> = [
        ("search", search),
        ("cwd", folder),
        ("harness", harness.and_then(name_of)),
        ("status", status.and_then(name_of)),
        ("sort", sort.and_then(name_of)),
        (
            "origin",
            Some(if background { "all" } else { "person" }.to_owned()),
        ),
    ]
    .into_iter()
    .filter_map(|(key, value)| Some((key, value?)))
    .collect();
    let end = slice.end().to_string();
    let pairs: Vec<(&str, &str)> = filters
        .iter()
        .map(|(key, value)| (*key, value.as_str()))
        .chain([("limit", end.as_str())])
        .collect();
    let (page, usage) = read_sessions(app, caller, range, &pairs).await?;

    let total = usize::try_from(page.session_count).unwrap_or(usize::MAX);
    let rows = slice
        .of(&page.items)
        .map(|item| SessionRow::new(&item.session, &item.tree));
    let answer = Answer::default()
        .with_usage(usage)
        .over(range)
        .with("total", &total)
        .with_app_path(app_path(range, &filters));
    if total == 0 {
        let why = nothing_found(app, caller, "No session matches", range).await?;
        return Ok(answer.with("nothing_found", &why));
    }
    let sessions = List::new("sessions", rows, Total::Exactly(total));
    Ok(answer.with_lists(slice, vec![sessions]))
}

/// The web app's list of `range` under `filters`, the API's own parameters, which the app's page
/// takes alike: a list of values for each but `search`, `sort` and `origin`. The page shows every
/// origin, and the running sessions first, unless its link says otherwise.
fn app_path(range: TimeRange, filters: &[(&str, String)]) -> String {
    let filters: String = filters
        .iter()
        .map(|(key, value)| match *key {
            "search" | "sort" | "origin" => format!("&{key}={}", query_value(value)),
            _ => format!("&{key}={}", query_list_value(&[value])),
        })
        .collect();
    format!(
        "{SESSIONS_PATH}?{}{filters}&running_first=false",
        range_param(range)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_link_opens_the_list_the_filters_keep() {
        let [start, end] =
            ["2026-11-01T00:00:00Z", "2026-11-02T00:00:00Z"].map(|at| at.parse().expect("a time"));
        let range = TimeRange::new(start, end).expect("a range");
        let filters = [
            ("search", "a b"),
            ("cwd", "/work/404"),
            ("harness", "codex"),
            ("status", "error"),
            ("sort", "cost"),
            ("origin", "person"),
        ]
        .map(|(key, value)| (key, value.to_owned()));
        assert_eq!(
            app_path(range, &filters),
            "/sessions?range=2026-11-01T00:00:00Z/2026-11-02T00:00:00Z&search=a+b\
             &cwd=%5B%22/work/404%22%5D&harness=%5B%22codex%22%5D&status=%5B%22error%22%5D\
             &sort=cost&origin=person&running_first=false"
        );
    }
}
