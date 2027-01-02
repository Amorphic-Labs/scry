//! A session as the tools show it, and why a range holds none.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use scry_query::TimeRange;
use serde::Serialize;

use super::answer::{dollars, line, seconds};
use crate::api::sessions::{
    SessionListQuery, SessionPage, SessionSummary, TreeRollup, session_page,
};
use crate::caller::Caller;
use crate::features::SESSIONS_PATH;
use crate::{App, Problem};

/// A session in a list: what ran, how it went and what it used.
///
/// Every figure takes in its subagents, here and in what `read_session` adds, but for those whose
/// key starts with `own_`.
#[derive(Debug, Serialize)]
pub(super) struct SessionRow {
    id: String,
    harness: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    started: String,
    minutes: u64,
    status: &'static str,
    own_turns: u64,
    tool_calls: u64,
    failed_tool_calls: u64,
    request_errors: u64,
    tokens: u64,
    cost_usd: f64,
    spent_usd: f64,
    #[serde(skip_serializing_if = "is_zero")]
    unpriced_calls: u64,
    #[serde(skip_serializing_if = "is_zero")]
    subagents: u64,
    untrusted: SessionText,
}

/// The text of a session that its people, models, folders and remotes wrote.
///
/// A harness's and a model's name come from the harness itself and stay outside, as names an agent
/// passes back as arguments.
#[derive(Debug, Serialize)]
struct SessionText {
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    folder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    branch: Option<String>,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde passes a field by reference"
)]
const fn is_zero(count: &u64) -> bool {
    *count == 0
}

impl SessionRow {
    /// `session` with what `tree`, it and its subagents, used.
    pub(super) fn new(session: &SessionSummary, tree: &TreeRollup) -> Self {
        let text = |text: &Option<String>| text.as_deref().map(line);
        Self {
            id: session.id.clone(),
            harness: session.harness.clone(),
            model: session.models.first().map(|model| line(model)),
            started: seconds(session.start),
            minutes: tree.duration_ms / 60_000,
            status: session.status_word(),
            own_turns: session.turn_count,
            tool_calls: tree.tool_call_count,
            failed_tool_calls: tree.failed_tool_call_count,
            request_errors: tree.error_count,
            tokens: tree.tokens.total(),
            cost_usd: dollars(tree.cost_estimated_nano_usd.total()),
            spent_usd: dollars(tree.cost_estimated_nano_usd.spent()),
            unpriced_calls: tree.unpriced_line_count,
            subagents: tree.child_session_count,
            untrusted: SessionText {
                title: text(&session.title),
                project: text(&session.project),
                folder: text(&session.cwd),
                branch: text(&session.git_branch),
            },
        }
    }
}

/// The web app's page of the session `id`.
pub(super) fn session_path(id: &str) -> String {
    format!("{SESSIONS_PATH}/{id}")
}

/// Reads the list of root sessions that started in `range`, as `GET /api/v0/sessions` answers the
/// parameters `filters` beside it, without message text.
pub(super) async fn read_sessions(
    app: &Arc<App>,
    caller: Caller,
    range: TimeRange,
    filters: &[(&str, &str)],
) -> Result<(SessionPage, Option<crate::counter::UsageRead>), Problem> {
    let (from, to) = (range.start().to_rfc3339(), range.end().to_rfc3339());
    let pairs = [("from", &*from), ("to", &*to), ("first_prompts", "false")]
        .iter()
        .chain(filters)
        .map(|&(key, value)| (key.to_owned(), value.to_owned()))
        .collect();
    let query = SessionListQuery::parse(pairs)?;
    session_page(app, caller, query).await
}

/// Why nothing of `what` was found in `range`: what the range holds, or where the sessions are.
pub(super) async fn nothing_found(
    app: &Arc<App>,
    caller: Caller,
    what: &str,
    range: TimeRange,
) -> Result<String, Problem> {
    let (from, to) = (seconds(range.start()), seconds(range.end()));
    let all = [("origin", "all"), ("limit", "1")];
    let in_range = read_sessions(app, caller, range, &all)
        .await?
        .0
        .session_count;
    if in_range > 0 {
        return Ok(format!(
            "{what} from {from} to {to}. {in_range} sessions started then, background ones \
             included: loosen the filters or widen the range"
        ));
    }
    let ever = TimeRange::new(
        DateTime::UNIX_EPOCH,
        DateTime::<Utc>::MAX_UTC.min(range.end()),
    );
    let newest = match ever {
        Ok(ever) => read_sessions(app, caller, ever, &all).await?.0.items,
        Err(_) => Vec::new(),
    };
    Ok(match newest.first() {
        Some(newest) => format!(
            "{what} from {from} to {to}. No session started then; the newest one before started \
             {}: set `from` to reach it",
            seconds(newest.session.start)
        ),
        None => format!("{what}: scry holds no session from before {to}"),
    })
}
