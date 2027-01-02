//! `get_costs`: what it cost.

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use rmcp::model::JsonObject;
use scry_query::TimeRange;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use utoipa::ToSchema;

use super::answer::{Answer, List, Slice, Total, dollars, line, range_param};
use super::session_row::nothing_found;
use super::tools::{arguments, range_of};
use crate::api::ListRange;
use crate::api::period::days_of;
use crate::api::sessions::TokenCounts;
use crate::api::usage_cost::{
    CostByBillingKind, CostliestLimit, CostliestSessionsParams, DailyUsage, DayUsage, SpendBasis,
    WorkCostsParams, WorkGroup, WorkGroupBy, daily_usage, ranked_sessions, ranked_work,
};
use crate::caller::Caller;
use crate::features::USAGE_PATH;
use crate::{App, Problem};

pub(super) const GET_COSTS: &str = "get_costs";

pub(super) const DESCRIPTION: &str = "Adds up what a range cost, and breaks it down by day, model, harness, project, branch, pull \
     request or session, the costliest first and days in order, then `undated` for balances with no known day. `cost_usd` values every token at \
     API prices, plan usage included; `spent_usd` is the part no plan covers. A call on a model \
     without a known price adds nothing to them: `unpriced_calls` counts those left out.";

/// What to add up; every argument may be left out.
#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Arguments {
    /// What each row adds up; `model` when absent.
    #[schema(inline)]
    by: Option<Group>,
    /// The start: an age such as `7d` or `12h`, a day such as `2026-12-31`, or an RFC 3339 time
    /// with an offset; 7 days ago when absent.
    from: Option<String>,
    /// The end, in the same forms; now when absent. A day counts in full.
    to: Option<String>,
    /// The most rows to answer, 1 to 50; 20 when absent.
    limit: Option<u32>,
    /// How many to pass over first.
    skip: Option<u32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum Group {
    Day,
    #[default]
    Model,
    Harness,
    Project,
    Branch,
    PullRequest,
    Session,
}

/// What one row, or the whole range, cost, and how many calls that leaves out.
fn cost(cost: &CostByBillingKind, unpriced_calls: u64) -> Map<String, Value> {
    Map::from_iter([
        ("cost_usd".to_owned(), json!(dollars(cost.total()))),
        ("spent_usd".to_owned(), json!(dollars(cost.spent()))),
        ("unpriced_calls".to_owned(), json!(unpriced_calls)),
    ])
}

fn tokens(tokens: &TokenCounts) -> Value {
    json!({
        "input": tokens.input_uncached,
        "cache_read": tokens.cache_read,
        "cache_write": tokens.cache_write_5m + tokens.cache_write_1h
            + tokens.cache_write_unspecified,
        "output": tokens.output,
    })
}

/// The rows of a breakdown that a slice asks for, and how many there are.
struct Rows {
    rows: Vec<Map<String, Value>>,
    total: Total,
}

pub(super) async fn answer(
    app: &Arc<App>,
    caller: Caller,
    now: DateTime<Utc>,
    given: JsonObject,
) -> Result<Answer, Problem> {
    let Arguments {
        by,
        from,
        to,
        limit,
        skip,
    } = arguments(given)?;
    let by = by.unwrap_or_default();
    // The work and session lists read at most their costliest 100.
    let readable = match by {
        Group::Day | Group::Model | Group::Harness => u32::MAX,
        Group::Project | Group::Branch | Group::PullRequest | Group::Session => CostliestLimit::MAX,
    };
    let slice = Slice::new(skip, limit, readable)?;
    let range = range_of(app, now, from, to, TimeDelta::days(7)).await?;
    let time_zone = app.time_zones.first();
    // The breakdown and its total must come from the same count, even during a refresh.
    let (usage, read) = daily_usage(app, caller, range, time_zone).await?;
    let work = |group_by| work_rows(app, caller, range, group_by, slice, read.number);
    let ranked = match by {
        Group::Day | Group::Model | Group::Harness => None,
        Group::Project => Some(work(WorkGroupBy::Repository).await?),
        Group::Branch => Some(work(WorkGroupBy::Branch).await?),
        Group::PullRequest => Some(work(WorkGroupBy::PullRequest).await?),
        Group::Session => Some(session_rows(app, caller, range, slice, read.number).await?),
    };

    let mut all = Used::default();
    for row in &usage.rows {
        all.add(row);
    }
    let mut total = cost(&all.cost, all.unpriced_calls);
    total.insert("calls".to_owned(), json!(usage.call_count));
    total.insert("sessions".to_owned(), json!(usage.session_count));
    total.insert("tokens".to_owned(), tokens(&all.tokens));
    let answer = Answer::default()
        .with_usage(Some(read))
        .over(range)
        .with("total", &total)
        .with("by", &by)
        .with_app_path(format!("{USAGE_PATH}?{}", range_param(range)));
    if usage.rows.is_empty() {
        let why = nothing_found(app, caller, "No model call was made", range).await?;
        return Ok(answer.with("nothing_found", &why));
    }
    let Rows { rows, total } = match ranked {
        Some(rows) => rows,
        None => used_rows(app, by, &usage, slice).await?,
    };
    Ok(answer.with_lists(slice, vec![List::new("rows", rows, total)]))
}

/// The costliest sessions, each with its subagents.
async fn session_rows(
    app: &App,
    caller: Caller,
    range: TimeRange,
    slice: Slice,
    table: u64,
) -> Result<Rows, Problem> {
    let params = CostliestSessionsParams {
        limit: CostliestLimit::try_from(CostliestLimit::MAX.min(slice.end() + 1)).ok(),
        rank_by: SpendBasis::Total,
        tree: true,
    };
    let pairs = vec![("table".to_owned(), table.to_string())];
    let (sessions, _) = ranked_sessions(app, caller, params, ListRange(range), pairs).await?;
    // The longest list doesn't say whether more follow it, so it counts as cut.
    let total = match u32::try_from(sessions.items.len()) {
        Ok(CostliestLimit::MAX) => Total::More,
        _ => Total::of_read(sessions.items.len(), slice),
    };
    let rows = slice.of(&sessions.items).map(|session| {
        let mut row = cost(
            &session.cost_estimated_nano_usd,
            session.unpriced_line_count,
        );
        row.insert("session".to_owned(), json!(session.session_id));
        row.insert("harness".to_owned(), json!(session.harness));
        row.insert("model".to_owned(), json!(session.model));
        let text = |text: &Option<String>| text.as_deref().map(line);
        row.insert(
            "untrusted".to_owned(),
            json!({ "title": text(&session.title), "folder": text(&session.cwd) }),
        );
        row
    });
    Ok(Rows {
        rows: rows.collect(),
        total,
    })
}

/// The costliest repositories, branches or pull requests.
async fn work_rows(
    app: &Arc<App>,
    caller: Caller,
    range: TimeRange,
    group_by: WorkGroupBy,
    slice: Slice,
    table: u64,
) -> Result<Rows, Problem> {
    let params = WorkCostsParams {
        group_by,
        repository: None,
        limit: CostliestLimit::try_from(slice.end()).ok(),
        rank_by: SpendBasis::Total,
    };
    let pairs = vec![("table".to_owned(), table.to_string())];
    let (work, _) = ranked_work(app, caller, params, range, pairs).await?;
    let text = |text: &Option<String>| text.as_deref().map(line);
    let rows = slice.of(&work.items).map(|item| {
        let mut row = cost(&item.cost_estimated_nano_usd, item.unpriced_line_count);
        row.insert("sessions".to_owned(), json!(item.session_count));
        let group = match &item.group {
            WorkGroup::Repository { repository } => json!({ "project": text(repository) }),
            WorkGroup::Branch { repository, branch } => {
                json!({ "project": text(repository), "branch": text(branch) })
            }
            WorkGroup::PullRequest { pull_request, .. } => json!({
                "url": line(&pull_request.url),
                "title": text(&pull_request.title),
            }),
            WorkGroup::NoPullRequest => json!({ "url": null }),
        };
        row.insert("untrusted".to_owned(), group);
        row
    });
    Ok(Rows {
        rows: rows.collect(),
        total: if work.is_truncated {
            Total::More
        } else {
            Total::Exactly(work.items.len())
        },
    })
}

/// What some calls used.
#[derive(Debug)]
struct Used {
    cost: CostByBillingKind,
    unpriced_calls: u64,
    tokens: TokenCounts,
}

impl Default for Used {
    fn default() -> Self {
        Self {
            cost: CostByBillingKind::new(0, 0, 0, 0),
            unpriced_calls: 0,
            tokens: TokenCounts::default(),
        }
    }
}

impl Used {
    fn add(&mut self, row: &DayUsage) {
        self.cost += &row.cost_estimated_nano_usd;
        self.unpriced_calls += row.unpriced_call_count();
        self.tokens += &row.tokens;
    }
}

/// `usage` by day, model or harness.
async fn used_rows(
    app: &App,
    by: Group,
    usage: &DailyUsage,
    slice: Slice,
) -> Result<Rows, Problem> {
    let days = match by {
        Group::Day => {
            let starts = usage.rows.iter().filter_map(|row| row.day);
            days_of(app, app.time_zones.first(), starts).await?
        }
        _ => BTreeMap::new(),
    };
    let mut groups: BTreeMap<String, Used> = BTreeMap::new();
    for row in &usage.rows {
        let key = match by {
            Group::Day => row.day_label(&days),
            Group::Harness => row.harness.clone(),
            _ => row.model.clone(),
        };
        groups.entry(key).or_default().add(row);
    }
    let total = Total::Exactly(groups.len());
    let mut groups: Vec<(String, Used)> = groups.into_iter().collect();
    if by != Group::Day {
        groups.sort_by_key(|(_, used)| std::cmp::Reverse(used.cost.total()));
    }
    let name = match by {
        Group::Day => "day",
        Group::Harness => "harness",
        _ => "model",
    };
    let rows = groups
        .into_iter()
        .skip(slice.skip)
        .take(slice.limit)
        .map(|(key, used)| {
            let mut row = cost(&used.cost, used.unpriced_calls);
            row.insert(name.to_owned(), json!(key));
            row.insert("tokens".to_owned(), tokens(&used.tokens));
            row
        });
    Ok(Rows {
        rows: rows.collect(),
        total,
    })
}
