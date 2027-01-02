//! `read_session`: what was said and done in one session.

use std::sync::Arc;

use chrono::DateTime;
use rmcp::model::JsonObject;
use scry_feature_sessions::{TranscriptPage, transcript_extent};
use scry_store::ReaderPool;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::ToSchema;

use super::answer::{Answer, Slice, dollars, json_len, json_start, line, seconds};
use super::session_row::{SessionRow, session_path};
use super::tools::arguments;
use crate::api::sessions::markdown::message_markdown;
use crate::api::sessions::{
    Artifact, ArtifactRole, SessionDetail, find_session, read_messages, session_detail,
};
use crate::caller::Caller;
use crate::metrics::parse_instant;
use crate::{App, Problem};

pub(super) const READ_SESSION: &str = "read_session";

pub(super) const DESCRIPTION: &str = "Reads one session: its facts, its subagents and pull requests, then its conversation as \
     Markdown in order, with every tool call and its result. Long texts lose their middle unless \
     `full` is true. Start anywhere: `skip` -20 reads the last 20 messages, and `at`, the time \
     another tool gave, starts a few messages before it. Figures take in its subagents, but for \
     those that start with `own_`.";

/// Which session to read, and from where.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Arguments {
    /// The session's id or the start of it, as scry lists it or as its harness shows it (the id
    /// `claude --resume` takes).
    session: String,
    /// How many messages to pass over; a negative number counts from the end. 0 when absent.
    skip: Option<i64>,
    /// Start a few messages before this RFC 3339 time, to read what led to it; has no effect
    /// beside `skip`.
    at: Option<String>,
    /// The most messages to answer, 1 to 50; 20 when absent.
    limit: Option<u32>,
    /// Keep every text whole, but for the messages before `at`; false when absent.
    #[serde(default)]
    full: bool,
    /// How many characters of the first message to pass over, when an answer ended inside it.
    skip_chars: Option<usize>,
}

/// The characters a text keeps unless the call asks for all of it.
const TEXT_CHARS_MAX: usize = 1_500;

/// The most messages an answer shows before the time asked about. A failure is told at its end,
/// so its command, and the prompt behind it, stand a few messages earlier.
const LEAD_IN_MAX: u32 = 5;

pub(super) async fn answer(
    app: &Arc<App>,
    caller: Caller,
    given: JsonObject,
) -> Result<Answer, Problem> {
    let Arguments {
        session,
        skip,
        at,
        limit,
        full,
        skip_chars,
    } = arguments(given)?;
    let slice = Slice::new(None, limit, u32::MAX)?;
    let at = at
        .as_deref()
        .map(|at| parse_instant("at", at))
        .transpose()?;
    let id = find_session(app, caller, &session).await?;
    let tenant = app.content_reader_tenant(caller).await?;
    let extent_query = transcript_extent(tenant, id, at.unwrap_or(DateTime::UNIX_EPOCH));
    let (detail, extent) = tokio::try_join!(session_detail(app, caller, id, true), async {
        let clickhouse = &app.stores.clickhouse;
        clickhouse
            .fetch_in(ReaderPool::Session, &extent_query)
            .await
            .map_err(Problem::internal)
    })?;
    let total = extent.first().map_or(0, |extent| extent.message_count);
    let asked = at.and(extent.first()).map(|extent| extent.position);
    let first = start(total, skip, asked, slice.end());
    // A part read on from an earlier answer leaves out the facts that answer gave.
    let mut answer = Answer::default().with_app_path(session_path(&detail.session.id));
    if skip.is_none_or(|skip| skip <= 0) && skip_chars.is_none() {
        answer = answer.with("session", &facts(&detail));
    }
    if first >= total {
        let why = if total == 0 {
            "scry holds no message of this session: its harness kept no transcript, or hasn't \
             written one yet"
                .to_owned()
        } else {
            format!(
                "the session has {total} messages, and none starts there: give a smaller `skip`"
            )
        };
        return Ok(answer.with("nothing_found", &why));
    }

    let page = TranscriptPage {
        tenant,
        session: id,
        after: None,
        skip: first,
        limit: slice.end(),
    };
    let messages = read_messages(app, &page).await?;
    // What leads to a time stays short, so it never crowds out the message asked about.
    let lead_in_end = asked.filter(|_| skip.is_none()).unwrap_or_default();
    let sections = (first..).zip(&messages).map(|(place, message)| {
        let is_short = !full || place < lead_in_end;
        message_markdown(message, is_short.then_some(TEXT_CHARS_MAX))
    });
    let Part {
        text,
        whole_count,
        read_chars,
    } = fitting(
        sections,
        skip_chars.unwrap_or_default(),
        answer.bytes_left(),
    );
    let next = first + whole_count;
    let again = format!("call again with the same arguments and `skip` {next}");
    let more = match read_chars {
        Some(chars) => Some(format!(
            "message {} goes on: {again} and `skip_chars` {chars}",
            next + 1
        )),
        None if next == total => None,
        // The place this call gave within its first message isn't the next one's.
        None if skip_chars.is_some() => Some(format!(
            "{} later messages: {again} and `skip_chars` 0",
            total - next
        )),
        None => Some(format!("{} later messages: {again}", total - next)),
    };
    let shown = next + u32::from(read_chars.is_some());
    answer = answer.with(
        "messages",
        &json!({ "first": first + 1, "last": shown, "total": total }),
    );
    if let Some(more) = more {
        answer = answer.with("more", &more);
    }
    Ok(answer.with("untrusted", &json!({ "conversation": text })))
}

/// How many of a session's `total` messages to pass over: `skip`, which a negative number counts
/// from the end, else those before the lead-in to the message at position `asked`, which takes at
/// most half of the `limit` messages an answer holds.
fn start(total: u32, skip: Option<i64>, asked: Option<u32>, limit: u32) -> u32 {
    let Some(skip) = skip else {
        let asked = asked.unwrap_or_default().min(total.saturating_sub(1));
        return asked.saturating_sub(LEAD_IN_MAX.min(limit / 2));
    };
    let skip = if skip < 0 {
        i64::from(total).saturating_add(skip).max(0)
    } else {
        skip
    };
    u32::try_from(skip).unwrap_or(u32::MAX)
}

/// The part of a conversation that fits an answer.
#[derive(Debug, PartialEq, Eq)]
struct Part {
    text: String,
    /// How many messages it reads to their end.
    whole_count: u32,
    /// How many characters it read of the message after those; `None` at a message's end.
    read_chars: Option<usize>,
}

/// As many of `sections`, the first without its first `skipped` characters, as fit `budget` bytes
/// of JSON. A first section that alone doesn't fit gives its start.
fn fitting(sections: impl Iterator<Item = String>, skipped: usize, budget: usize) -> Part {
    let (mut text, mut used, mut whole_count) = (String::new(), 0, 0);
    for (index, section) in sections.enumerate() {
        let offset = if index == 0 { skipped } else { 0 };
        let section: String = section.chars().skip(offset).collect();
        // With the line between it and the next, two bytes of JSON.
        let len = json_len(&section) + "\\n".len();
        if used + len <= budget {
            used += len;
            text.push_str(&section);
            text.push('\n');
            whole_count += 1;
            continue;
        }
        if index > 0 {
            break;
        }
        let start = json_start(&section, budget);
        return Part {
            text: start.to_owned(),
            whole_count: 0,
            read_chars: Some(offset + start.chars().count()),
        };
    }
    Part {
        text,
        whole_count,
        read_chars: None,
    }
}

/// What a session was, beyond its row in a list.
#[derive(Debug, Serialize)]
struct Facts {
    #[serde(flatten)]
    row: SessionRow,
    #[serde(skip_serializing_if = "Option::is_none")]
    ended: Option<String>,
    models: Vec<String>,
    tokens_by_kind: Value,
    own_denied_tool_calls: u64,
    own_waits: u64,
    own_wait_minutes: u64,
    own_compactions: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    own_context_peak_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    subagent_sessions: Vec<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pull_requests: Vec<Value>,
}

/// The facts of the session `detail` holds with its tree.
fn facts(detail: &SessionDetail) -> Facts {
    /// The most subagents, the costliest first, and the most pull requests it names.
    const NAMED_MAX: usize = 10;
    let SessionDetail {
        session,
        tree,
        root_tree,
        ..
    } = detail;
    let mut children: Vec<_> = root_tree
        .iter()
        .flat_map(|tree| &tree.nodes)
        .filter(|node| node.tree_parent_session_id.as_deref() == Some(&session.id))
        .collect();
    children.sort_by_key(|node| std::cmp::Reverse(node.tree.cost_estimated_nano_usd.total()));
    let tokens = &tree.tokens;
    Facts {
        row: SessionRow::new(session, tree),
        ended: session.end.map(seconds),
        models: session
            .models
            .iter()
            .take(NAMED_MAX)
            .map(|model| line(model))
            .collect(),
        tokens_by_kind: json!({
            "input": tokens.input_uncached,
            "cache_read": tokens.cache_read,
            "cache_write": tokens.cache_write_5m + tokens.cache_write_1h
                + tokens.cache_write_unspecified,
            "output": tokens.output,
        }),
        own_denied_tool_calls: session.denied_tool_call_count,
        own_waits: session.wait_count,
        own_wait_minutes: session.wait_ms / 60_000,
        own_compactions: session.compaction_count,
        own_context_peak_tokens: session.context_peak_tokens,
        parent: session.parent_session_id.clone(),
        subagent_sessions: children
            .iter()
            .take(NAMED_MAX)
            .map(|node| {
                json!({
                    "id": node.session.id,
                    "status": node.session.status_word(),
                    "cost_usd": dollars(node.tree.cost_estimated_nano_usd.total()),
                    "untrusted": { "title": node.session.title.as_deref().map(line) },
                })
            })
            .collect(),
        pull_requests: session
            .artifacts
            .iter()
            .filter_map(|published| match &published.artifact {
                Artifact::PullRequest { role, .. } => Some(json!({
                    "opened_here": *role == ArtifactRole::Opened,
                    "untrusted": {
                        "url": line(&published.url),
                        "title": published.title.as_deref().map(line),
                    },
                })),
                Artifact::Frame => None,
            })
            .take(NAMED_MAX)
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_starts_where_its_arguments_say_and_a_little_before_a_time() {
        for (skip, asked, limit, first) in [
            (None, None, 20, 0),
            (Some(7), None, 20, 7),
            (Some(-20), None, 20, 80),
            (Some(-200), None, 20, 0),
            (Some(i64::MAX), None, 20, u32::MAX),
            (None, Some(40), 20, 35),
            (None, Some(2), 20, 0),
            // No message is that late: the last ones lead to it.
            (None, Some(100), 20, 94),
            // The message itself is always among those read.
            (None, Some(40), 1, 40),
            (None, Some(40), 3, 39),
            (Some(41), Some(40), 20, 41),
        ] {
            assert_eq!(
                start(100, skip, asked, limit),
                first,
                "{skip:?} {asked:?} {limit}"
            );
        }
    }

    #[test]
    fn a_message_that_doesnt_fit_fills_the_answer_and_says_where_it_stopped() {
        let sections = ["a\"é".repeat(100), "next".to_owned()];
        // Each of its three characters takes 5 bytes of JSON together.
        let first = fitting(sections.clone().into_iter(), 0, 103);
        assert_eq!(
            first,
            Part {
                text: format!("{}a\"", "a\"é".repeat(20)),
                whole_count: 0,
                read_chars: Some(62),
            }
        );
        let rest = fitting(sections.into_iter(), 62, 10_000);
        assert_eq!(rest.whole_count, 2);
        assert_eq!(rest.read_chars, None);
        assert_eq!(first.text + &rest.text, "a\"é".repeat(100) + "\nnext\n");
    }
}
