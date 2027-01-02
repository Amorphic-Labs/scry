//! `get_status`: what runs and waits now, and what may still be spent.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use chrono::{DateTime, TimeDelta, Utc};
use rmcp::model::JsonObject;
use scry_query::TimeRange;
use serde::Deserialize;
use serde_json::{Value, json};
use utoipa::ToSchema;

use super::answer::{Answer, List, Slice, Total, line, seconds};
use super::session_row::{SessionRow, read_sessions};
use super::tools::arguments;
use crate::api::attention::{InboxDetail, InboxItem, inbox};
use crate::api::quota::{
    RouteHint, RouteHintParams, RouteOption, Tightness, WindowOutlook, route_hint,
};
use crate::api::{ListRange, PageLimit, Params};
use crate::caller::Caller;
use crate::{App, Problem};

pub(super) const GET_STATUS: &str = "get_status";

pub(super) const DESCRIPTION: &str = "Shows now: the sessions running, those waiting for a person to allow something or to answer, \
     the alerts that fire, and what each login may still use of its plan: every limit's used \
     share, when it resets and whether it runs out before. `logins` are ordered from the one with \
     the most room. Run a whole task on one login; never split it over several.";

/// How much to show; every argument may be left out.
#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Arguments {
    /// The most entries of each list to answer, 1 to 50; 20 when absent.
    limit: Option<u32>,
    /// How many entries of each list to pass over first.
    skip: Option<u32>,
}

pub(super) async fn answer(
    app: &Arc<App>,
    caller: Caller,
    now: DateTime<Utc>,
    given: JsonObject,
) -> Result<Answer, Problem> {
    let Arguments { limit, skip } = arguments(given)?;
    // One less than a page of sessions holds, which shows whether more run.
    let slice = Slice::new(skip, limit, PageLimit::MAX - 1)?;
    // A session that started longer ago than this and still runs isn't listed.
    let recent = TimeRange::new(now - TimeDelta::days(30), now)?;
    let params = RouteHintParams { harness: None };
    let read_count = (slice.end() + 1).to_string();
    let running_first = [
        ("running_first", "true"),
        ("origin", "all"),
        ("limit", &*read_count),
    ];
    let ((sessions, _), Json(inbox), Json(hint)) = tokio::try_join!(
        read_sessions(app, caller, recent, &running_first),
        inbox(
            State(Arc::clone(app)),
            caller,
            ListRange(TimeRange::new(now - TimeDelta::hours(1), now)?)
        ),
        route_hint(State(Arc::clone(app)), caller, Params(params)),
    )?;

    let mut running = sessions.items;
    running.retain(|item| item.session.is_running);
    let open = || inbox.items.iter().filter(|item| item.resolved_at.is_none());
    let waiting: Vec<Value> = open().filter_map(|item| waiting_row(item, now)).collect();
    let alerts: Vec<Value> = open().filter_map(alert_row).collect();
    let RouteHint {
        options: logins,
        readings_days,
    } = hint;

    let mut answer = Answer::default()
        .with("now", &seconds(now))
        .with_app_path("/".to_owned());
    if slice.skip == 0 && running.is_empty() && waiting.is_empty() && alerts.is_empty() {
        answer = answer.with(
            "nothing_found",
            &"No session runs or waits for a person, and no alert fires",
        );
    }
    if logins.is_empty() {
        answer = answer.with(
            "no_logins",
            &format!(
                "No harness has reported its plan's limits in the last {readings_days} days, so \
                 what may still be spent is unknown"
            ),
        );
    }
    let lists = vec![
        List::new("waiting", slice.of(&waiting), Total::Exactly(waiting.len())),
        List::new(
            "running",
            slice
                .of(&running)
                .map(|item| SessionRow::new(&item.session, &item.tree)),
            Total::of_read(running.len(), slice),
        ),
        List::new("alerts", slice.of(&alerts), Total::Exactly(alerts.len())),
        List::new(
            "logins",
            slice.of(&logins).map(login_row),
            Total::Exactly(logins.len()),
        ),
    ];
    Ok(answer.with_lists(slice, lists))
}

/// A session waiting for a person; `None` for another item.
fn waiting_row(item: &InboxItem, now: DateTime<Utc>) -> Option<Value> {
    let InboxDetail::Wait(wait) = &item.detail else {
        return None;
    };
    let session = item.session.as_ref();
    Some(json!({
        "session": session.map(|session| &session.id),
        "harness": wait.harness,
        "waits_for": wait.wait_kind,
        "since": seconds(item.opened_at),
        "minutes": (now - item.opened_at).num_minutes(),
        "untrusted": {
            "title": session.and_then(|session| session.title.as_deref()).map(line),
            "folder": session.and_then(|session| session.cwd.as_deref()).map(line),
            "tool": wait.tool.as_deref().map(line),
        },
    }))
}

/// An alert that fires; `None` for another item.
fn alert_row(item: &InboxItem) -> Option<Value> {
    let InboxDetail::Alert { alert } = &item.detail else {
        return None;
    };
    Some(json!({
        "monitor": line(&alert.name),
        "since": seconds(item.opened_at),
        "urgent": item.is_urgent,
        "session": item.session.as_ref().map(|session| &session.id),
        "untrusted": { "title": line(&item.title) },
    }))
}

/// One login and its plan's limits.
fn login_row(option: &RouteOption) -> Value {
    json!({
        "harness": option.harness,
        "login": option.email.as_ref().or(option.account.as_ref()),
        "why": option.reason,
        "limits": option.windows.iter().map(limit_row).collect::<Vec<_>>(),
    })
}

fn limit_row(outlook: &WindowOutlook) -> Value {
    let (state, hours_left, resets) = match outlook.tightness {
        Tightness::Lasts {
            runway_hours,
            resets_at,
        } => ("lasts", runway_hours, resets_at),
        Tightness::RunsOutBeforeReset {
            runway_hours,
            resets_at,
        } => (
            "runs out before it resets",
            Some(runway_hours),
            Some(resets_at),
        ),
        Tightness::UsedUp { resets_at } => ("used up", None, resets_at),
        Tightness::RunwayUnknown { resets_at } => ("rate unknown", None, resets_at),
    };
    json!({
        "window": outlook.window,
        "used_percent": outlook.used_percent,
        "state": state,
        "hours_left_at_this_rate": hours_left.map(|hours| (hours * 10.0).round() / 10.0),
        "resets": resets.map(seconds),
    })
}
