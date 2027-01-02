//! `search_messages`: where something was said.

use std::sync::Arc;

use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use rmcp::model::JsonObject;
use scry_query::TimeRange;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::answer::{Answer, List, Slice, Total, one_line, query_value, range_param, seconds};
use super::session_row::nothing_found;
use super::tools::{arguments, range_of};
use crate::api::PageLimit;
use crate::api::sessions::{MessageRole, SearchHit, find_messages, find_session};
use crate::caller::Caller;
use crate::features::SESSIONS_PATH;
use crate::metrics::invalid;
use crate::{App, Problem};

pub(super) const SEARCH_MESSAGES: &str = "search_messages";

pub(super) const DESCRIPTION: &str = "Finds the messages that hold every word of `words`, the newest first: what a person, a model \
     or a tool said, in which session and when. Pass a hit's `session` and `at` to `read_session` \
     to read around it.";

/// What to look for, and where.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Arguments {
    /// Whole words, in any case and order.
    words: String,
    /// Only this session's messages, by its id or the start of it.
    session: Option<String>,
    /// The start: an age such as `7d` or `12h`, a day such as `2026-12-31`, or an RFC 3339 time
    /// with an offset; 30 days ago when absent.
    from: Option<String>,
    /// The end, in the same forms; now when absent. A day counts in full.
    to: Option<String>,
    /// The most messages to answer, 1 to 50; 20 when absent.
    limit: Option<u32>,
    /// How many to pass over first.
    skip: Option<u32>,
}

#[derive(Debug, Serialize)]
struct HitRow {
    session: String,
    at: String,
    /// Who wrote it; `harness` for what the harness put into the conversation.
    by: &'static str,
    untrusted: HitText,
}

#[derive(Debug, Serialize)]
struct HitText {
    text: String,
}

impl HitRow {
    fn new(hit: &SearchHit) -> Self {
        let by = match (hit.is_injected, hit.role) {
            (Some(true), _) | (_, Some(MessageRole::System | MessageRole::Developer)) => "harness",
            (_, Some(MessageRole::User)) => "user",
            (_, Some(MessageRole::Assistant)) => "assistant",
            (_, None) => "unknown",
        };
        Self {
            session: hit.session_id.clone(),
            // To the nanosecond, so `read_session` finds this very message.
            at: hit.ts.to_rfc3339_opts(SecondsFormat::AutoSi, true),
            by,
            // The search already cuts it short, around the first word found.
            untrusted: HitText {
                text: one_line(&hit.snippet),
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
        words,
        session,
        from,
        to,
        limit,
        skip,
    } = arguments(given)?;
    if words.trim().is_empty() {
        return Err(invalid("`words` must hold a word to find".to_owned()));
    }
    let slice = Slice::new(skip, limit, PageLimit::MAX)?;
    let range = range_of(app, now, from, to, TimeDelta::days(30)).await?;
    let session = match session {
        Some(session) => Some(find_session(app, caller, &session).await?),
        None => None,
    };
    let hits = find_messages(app, caller, range, &words, session, None, slice.end() + 1).await?;
    let answer = Answer::default().over(range).with_app_path(format!(
        "{SESSIONS_PATH}?{}&q={}",
        range_param(range),
        query_value(&words)
    ));
    if !hits.is_empty() {
        let rows = slice.of(&hits).map(HitRow::new);
        let messages = List::new("messages", rows, Total::of_read(hits.len(), slice));
        return Ok(answer.with_lists(slice, vec![messages]));
    }

    // Say where the words are, when they are anywhere before.
    let what = "No message holds every one of these words";
    let earlier = match TimeRange::new(DateTime::UNIX_EPOCH, range.start()) {
        Ok(earlier) => find_messages(app, caller, earlier, &words, session, None, 1).await?,
        Err(_) => Vec::new(),
    };
    let why = match earlier.first() {
        Some(hit) => format!(
            "{what} in this range. The newest one before it is of {}: set `from` to reach it",
            seconds(hit.ts)
        ),
        None => nothing_found(app, caller, what, range).await?,
    };
    Ok(answer.with("nothing_found", &why))
}
