//! `list_failures`: why it failed.

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::sync::Arc;

use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use rmcp::model::JsonObject;
use scry_schema::SessionId;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::answer::{Answer, List, Slice, Total, line, range_param, seconds};
use super::session_row::{nothing_found, session_path};
use super::tools::{arguments, range_of};
use crate::api::period::Period;
use crate::api::sessions::{SessionDetail, SessionSummary, find_session, session_detail};
use crate::api::tools::{ErrorGroup, ErrorGroupFailure, read_error_groups};
use crate::caller::Caller;
use crate::features::TOOLS_PATH;
use crate::{App, IDS_PER_QUERY, Problem};

pub(super) const LIST_FAILURES: &str = "list_failures";

pub(super) const DESCRIPTION: &str = "Groups what failed by its cause, the most frequent first: model requests, tool calls and \
     hooks that ended in an error, each group with its count, its message and its latest example. \
     Searches that found nothing are left out. With `session`, the failures of that session and \
     its subagents over their whole life. Pass an example's `session` and `at` to `read_session` \
     to read what led to it.";

/// Whose failures to list; every argument may be left out.
#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Arguments {
    /// Only those of this session and its subagents, by its id or the start of it.
    session: Option<String>,
    /// The start: an age such as `7d` or `12h`, a day such as `2026-12-31`, or an RFC 3339 time
    /// with an offset; 7 days ago when absent, or the session's start.
    from: Option<String>,
    /// The end, in the same forms; now when absent. A day counts in full.
    to: Option<String>,
    /// The most groups to answer, 1 to 50; 20 when absent.
    limit: Option<u32>,
    /// How many to pass over first.
    skip: Option<u32>,
}

/// One cause's failures.
#[derive(Debug, Serialize)]
struct FailureRow {
    failures: u64,
    sessions: u64,
    what: &'static str,
    harness: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    http_status: Option<u16>,
    first: String,
    /// The latest failure.
    latest: Occurrence,
    untrusted: FailureText,
}

#[derive(Debug, Serialize)]
struct Occurrence {
    session: String,
    at: String,
}

#[derive(Debug, Serialize)]
struct FailureText {
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

/// The session of `detail`, read with its tree, and every session below it.
fn with_subagents(detail: &SessionDetail) -> Vec<&SessionSummary> {
    let mut ids = BTreeSet::from([detail.session.id.as_str()]);
    let mut sessions = vec![&detail.session];
    // Each parent comes before its children.
    for node in detail.root_tree.iter().flat_map(|tree| &tree.nodes) {
        let parent = node.tree_parent_session_id.as_deref();
        if parent.is_some_and(|parent| ids.contains(parent)) {
            ids.insert(&node.session.id);
            sessions.push(&node.session);
        }
    }
    sessions
}

impl FailureRow {
    fn new(group: &ErrorGroup) -> Self {
        let (what, exit_code, http_status) = match &group.failure {
            ErrorGroupFailure::Request { http_status, .. } => ("model request", None, *http_status),
            ErrorGroupFailure::ToolCall { exit_code, .. } => ("tool call", *exit_code, None),
            ErrorGroupFailure::HookRun { exit_code, .. } => ("hook", *exit_code, None),
        };
        Self {
            failures: group.failure_count,
            sessions: group.session_count,
            what,
            harness: group.harness.clone(),
            exit_code,
            http_status,
            first: seconds(group.first_seen_at),
            latest: Occurrence {
                session: group.representative.session_id.clone(),
                at: group
                    .last_seen_at
                    .to_rfc3339_opts(SecondsFormat::AutoSi, true),
            },
            untrusted: FailureText {
                title: line(&group.title),
                message: group.message_template.as_deref().map(line),
            },
        }
    }
}

pub(super) async fn answer(
    app: &Arc<App>,
    caller: Caller,
    now: DateTime<Utc>,
    given: JsonObject,
) -> Result<Answer, Problem> {
    let Arguments {
        session,
        from,
        to,
        limit,
        skip,
    } = arguments(given)?;
    let slice = Slice::new(skip, limit, u32::MAX)?;
    let detail = match session {
        Some(session) => {
            let id = find_session(app, caller, &session).await?;
            Some(session_detail(app, caller, id, true).await?)
        }
        None => None,
    };
    let sessions = detail.as_ref().map(with_subagents);
    let range = match &sessions {
        Some(sessions) => {
            // Up to now, since a session's last failure can come after the last activity it states.
            let start = sessions.iter().map(|session| session.start).min();
            let (time_zone, life) = (app.time_zones.first(), (start.unwrap_or(now), now));
            Period { from, to }.range(app, time_zone, now, life).await?
        }
        None => range_of(app, now, from, to, TimeDelta::days(7)).await?,
    };
    // shortcut: one query binds this many ids, so a session with more subagents leaves out the
    // failures of the rest; read the groups in parts and merge them if trees grow that large.
    let ids = sessions
        .iter()
        .flatten()
        .take(IDS_PER_QUERY)
        .map(|session| session.id.parse())
        .collect::<Result<Vec<SessionId>, _>>()
        .map_err(Problem::internal)?;
    let ids = sessions.is_some().then_some(ids.as_slice());
    let mut groups = read_error_groups(app, caller, range, false, ids).await?;
    // The list comes by its latest failure, which orders the groups that failed as often.
    groups
        .error_groups
        .sort_by_key(|group| Reverse(group.failure_count));
    let app_path = match &detail {
        Some(detail) => session_path(&detail.session.id),
        None => format!("{TOOLS_PATH}?{}", range_param(range)),
    };
    let answer = Answer::default().over(range).with_app_path(app_path);
    let total = groups.error_groups.len();
    if total == 0 {
        let why = match &detail {
            Some(detail) => format!(
                "Nothing failed for good in this session{} from {} to {}. Its status is {}",
                match detail.tree.child_session_count {
                    0 => String::new(),
                    count => format!(" nor in its subagents, {count} in all,"),
                },
                seconds(range.start()),
                seconds(range.end()),
                detail.session.status_word()
            ),
            None => nothing_found(app, caller, "Nothing failed for good", range).await?,
        };
        return Ok(answer.with("nothing_found", &why));
    }
    let rows = slice.of(&groups.error_groups).map(FailureRow::new);
    let answer = if groups.is_truncated {
        answer.with(
            "left_out",
            &format!("only the {total} causes that failed last are here: narrow the range"),
        )
    } else {
        answer
    };
    let failures = List::new("failures", rows, Total::Exactly(total));
    Ok(answer.with_lists(slice, vec![failures]))
}
