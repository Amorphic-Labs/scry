//! A session as Markdown: what it was and cost, then its conversation in thread order.
//! `GET /api/v0/sessions/{session_id}/markdown` answers the whole of it, and an MCP tool a part.

use std::fmt::Write as _;
use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderName, header};
use chrono::{DateTime, Utc};
use scry_feature_sessions::TranscriptPage;
use scry_sanitizer::Placeholder;
use serde::Deserialize;

use super::{
    ContentBlock, Message, MessageContent, MessageRole, SessionDetail, SessionReadParams,
    SessionSummary, ToolResultContent, find_session, get_session, read_messages,
};
use crate::api::{PageLimit, Params, PathParams};
use crate::caller::Caller;
use crate::{App, Problem};

/// The session an export names: its id or the start of it, as scry or its harness writes the id.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct NamedSessionPath {
    session_id: String,
}

/// Exports a session as one Markdown document: what it was and cost, and every message with its
/// tool calls and their results. Secrets stay masked, and its head says how many.
#[utoipa::path(
    get,
    path = "/api/v0/sessions/{session_id}/markdown",
    tag = "sessions",
    params(("session_id" = String, Path, description = "The session's id or the start of it, as scry or its harness writes the id")),
    responses(
        (status = 200, description = "The document", body = String, content_type = "text/markdown",
            headers(("Content-Disposition" = String, description = "An attachment, with the document's file name"))),
        (status = 400, description = "The id is the start of more than one session's", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No session has this id", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn session_markdown(
    State(app): State<Arc<App>>,
    caller: Caller,
    PathParams(NamedSessionPath { session_id }): PathParams<NamedSessionPath>,
) -> Result<([(HeaderName, String); 2], String), Problem> {
    let session = find_session(&app, caller, &session_id).await?;
    let detail = get_session(
        State(Arc::clone(&app)),
        caller,
        PathParams(super::SessionPath {
            session_id: session.into(),
        }),
        Params(SessionReadParams { include_tree: true }),
    )
    .await?
    .0;
    let tenant = app.content_reader_tenant(caller).await?;

    // shortcut: the document is built in memory, which a session's text fits; stream it when one
    // outgrows that.
    let mut conversation = String::new();
    let mut after = None;
    loop {
        let page = TranscriptPage {
            tenant,
            session,
            after,
            skip: 0,
            limit: PageLimit::MAX,
        };
        let messages = read_messages(&app, &page).await?;
        for message in &messages {
            conversation.push('\n');
            conversation.push_str(&message_markdown(message, None));
        }
        // A short page is the last.
        match messages.last() {
            Some(last) if messages.len() == PageLimit::MAX as usize => {
                after = Some(last.position.parse().map_err(Problem::internal)?);
            }
            _ => break,
        }
    }
    let file = format!("attachment; filename=\"scry-session-{session}.md\"");
    Ok((
        [
            (
                header::CONTENT_TYPE,
                "text/markdown; charset=utf-8".to_owned(),
            ),
            (header::CONTENT_DISPOSITION, file),
        ],
        head_markdown(&detail, &conversation) + &conversation,
    ))
}

/// What a session is called: its title, else its first prompt's line, else its id; one line.
pub(crate) fn name(session: &SessionSummary) -> String {
    let named = [&session.title, &session.first_prompt]
        .into_iter()
        .flatten()
        .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
        .find(|text| !text.is_empty());
    named.unwrap_or_else(|| format!("Session {}", session.id))
}

/// The document's head over `conversation`: the session's name, what it was and what it cost.
fn head_markdown(detail: &SessionDetail, conversation: &str) -> String {
    let SessionDetail {
        session,
        tree,
        root_tree,
        ..
    } = detail;
    let mut facts: Vec<(&str, String)> = vec![("Session", format!("`{}`", session.id))];
    let mut fact = |label, text: Option<String>| facts.extend(text.map(|text| (label, text)));
    fact(
        "Agent",
        Some(match &session.harness_version {
            Some(version) => format!("{} {version}", session.harness),
            None => session.harness.clone(),
        }),
    );
    fact(
        "Models",
        (!session.models.is_empty()).then(|| session.models.join(", ")),
    );
    fact("Project", session.project.as_deref().map(code));
    fact("Folder", session.cwd.as_deref().map(code));
    fact("Branch", session.git_branch.as_deref().map(code));
    fact("Started", Some(utc(session.start)));
    fact("Ended", session.end.map(utc));
    fact("Status", Some(session.status_word().to_owned()));
    fact(
        "Work",
        Some(format!(
            "{} turns, {} model calls, {} tool calls of which {} failed{}",
            session.turn_count,
            session.llm_call_count,
            session.tool_call_count,
            session.failed_tool_call_count,
            match tree.child_session_count {
                0 => "",
                _ => "; subagents not included",
            }
        )),
    );
    let cost = &tree.cost_estimated_nano_usd;
    fact(
        "Cost",
        Some(format!(
            "${} at API prices, ${} of it spent beyond a plan{}",
            usd(cost.total()),
            usd(cost.spent()),
            match tree.child_session_count {
                0 => String::new(),
                1 => "; 1 subagent included".to_owned(),
                count => format!("; {count} subagents included"),
            }
        )),
    );

    let children: Vec<_> = root_tree
        .iter()
        .flat_map(|tree| &tree.nodes)
        .filter(|node| node.tree_parent_session_id.as_deref() == Some(&session.id))
        .collect();
    let mut subagents = String::new();
    if !children.is_empty() {
        subagents.push_str("\nSubagents, each a session of its own:\n\n");
        for node in children {
            writeln!(subagents, "- `{}` {}", node.session.id, name(&node.session))
                .expect("writing to a String");
        }
    }

    let mut head = format!("# {}\n\n", name(session));
    for (label, text) in facts {
        writeln!(head, "- {label}: {text}").expect("writing to a String");
    }
    // A name can hold a secret too, so this counts over the whole document, as a reader would.
    let masked: usize = [&head, &subagents, conversation]
        .map(|part| Placeholder::find_all(part).count())
        .iter()
        .sum();
    format!("{head}- Secrets masked: {masked}\n{subagents}\n---\n")
}

/// `message` as a section: who wrote it and when, then its blocks. With `text_max`, a block's text
/// past that many characters loses its middle, and says how much.
pub(crate) fn message_markdown(message: &Message, text_max: Option<usize>) -> String {
    let side = if message.is_sidechain {
        " (side chain)"
    } else {
        ""
    };
    let mut section = format!("## {}{side}, {}\n", author(message), utc(message.ts));
    match &message.content {
        MessageContent::Blocks { blocks, .. } => {
            for block in blocks {
                section.push('\n');
                section.push_str(&block_markdown(block, text_max));
                section.push('\n');
            }
        }
        MessageContent::Unstored => section.push_str("\n*No content is stored.*\n"),
        MessageContent::Withheld {
            harness, setting, ..
        } => writeln!(
            section,
            "\n*{harness} withheld the content; its setting `{setting}` would send it.*"
        )
        .expect("writing to a String"),
    }
    section
}

/// Who a message's heading names. A tool's result and what a harness puts into the conversation
/// reach the model as a user's messages, and read apart here.
fn author(message: &Message) -> &'static str {
    if let MessageContent::Blocks { blocks, .. } = &message.content
        && !blocks.is_empty()
        && blocks
            .iter()
            .all(|block| matches!(block, ContentBlock::ToolResult { .. }))
    {
        return "Tool result";
    }
    if message.is_api_error {
        return "API error";
    }
    if message.is_injected == Some(true) {
        return "Harness";
    }
    match message.role {
        MessageRole::User => "User",
        MessageRole::Assistant => "Assistant",
        MessageRole::System => "System",
        MessageRole::Developer => "Developer",
    }
}

/// One block, without a newline at its end.
fn block_markdown(block: &ContentBlock, text_max: Option<usize>) -> String {
    let short = |text: &str| match text_max {
        Some(max) => shortened(text, max),
        None => text.to_owned(),
    };
    match block {
        ContentBlock::Text { text } => short(text.trim_end()),
        ContentBlock::Thinking { text: Some(text) } => {
            let text = short(text.trim_end());
            let quoted: Vec<String> = text.lines().map(|line| format!("> {line}")).collect();
            format!("> *Thinking*\n>\n{}", quoted.join("\n"))
        }
        ContentBlock::Thinking { text: None } => {
            "*Thinking, which the provider redacted.*".to_owned()
        }
        ContentBlock::ToolUse { name, input, .. } => {
            format!(
                "**Tool call** {}\n\n{}",
                code(name),
                fenced("json", &short(input))
            )
        }
        ContentBlock::ToolResult {
            content, is_error, ..
        } => {
            let label = if *is_error {
                "**Result, an error**"
            } else {
                "**Result**"
            };
            match content {
                ToolResultContent::Inline { text } | ToolResultContent::Stored { text, .. } => {
                    format!("{label}\n\n{}", fenced("", &short(text.trim_end())))
                }
                ToolResultContent::Unstored { .. } => format!("{label}\n\n*Not stored yet.*"),
            }
        }
        ContentBlock::Image { media_type } => match media_type {
            Some(media_type) => format!("*Image, {media_type}.*"),
            None => "*Image.*".to_owned(),
        },
        ContentBlock::Other { raw, .. } => fenced("json", &short(raw)),
    }
}

/// `text` cut to about `max` characters by leaving out its middle, since a tool's output says what
/// ran at its start and how it ended at its end.
fn shortened(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_owned();
    }
    let tail = max / 4;
    let start: String = text.chars().take(max - tail).collect();
    let end: String = text.chars().skip(count - tail).collect();
    format!(
        "{start}\n[... {} characters left out ...]\n{end}",
        count - max
    )
}

/// `text` in a code fence longer than any run of backticks it holds, so the text can't end it.
fn fenced(language: &str, text: &str) -> String {
    let longest = text
        .split(|c| c != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}{language}\n{text}\n{fence}")
}

/// `text` as inline code on one line.
fn code(text: &str) -> String {
    format!("`{}`", text.replace(['`', '\n', '\r'], " "))
}

/// `at` to the second, in UTC.
fn utc(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%d %H:%M:%S UTC").to_string()
}

/// Nano-dollars as dollars and cents; an amount under a cent that isn't zero keeps four decimals.
pub(crate) fn usd(nano_usd: u64) -> String {
    let decimals = if (1..10_000_000).contains(&nano_usd) {
        4
    } else {
        2
    };
    #[expect(
        clippy::cast_precision_loss,
        reason = "a cost shown to the cent stays exact far past any session's"
    )]
    let dollars = nano_usd as f64 / 1e9;
    format!("{dollars:.decimals$}")
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;
    use scry_query::PickedRevision;
    use scry_schema::TenantId;
    use scry_store::test_util::{DedicatedDatabase, hex_id_for, random};
    use uuid::Uuid;

    use super::*;
    use crate::stored_tests::{
        PROMPT_WORDS, app_reading, client_on, get_text, write_prompts, write_ranked_sessions,
    };

    /// A message of `role` holding `blocks`.
    fn message(role: MessageRole, blocks: Vec<ContentBlock>) -> Message {
        let revision = PickedRevision {
            normalizer_version: 1,
            content_hash: 1,
        };
        Message {
            id: String::new(),
            turn_id: None,
            parent_id: None,
            ts: "2026-11-01T10:00:05.5Z".parse().expect("a time"),
            role,
            is_sidechain: false,
            is_injected: None,
            is_api_error: false,
            llm_call_id: None,
            content: MessageContent::Blocks {
                blocks,
                revision: revision.into(),
            },
            position: String::new(),
        }
    }

    fn result(text: &str, is_error: bool) -> ContentBlock {
        ContentBlock::ToolResult {
            tool_call_id: None,
            content: ToolResultContent::Inline {
                text: text.to_owned(),
            },
            is_error,
        }
    }

    #[test]
    fn a_message_reads_as_its_author_its_time_and_each_block() {
        let assistant = message(
            MessageRole::Assistant,
            vec![
                ContentBlock::Thinking {
                    text: Some("first\nsecond".to_owned()),
                },
                ContentBlock::Text {
                    text: "I run it.\n".to_owned(),
                },
                ContentBlock::ToolUse {
                    tool_call_id: None,
                    name: "Bash".to_owned(),
                    input: r#"{"command":"ls"}"#.to_owned(),
                },
            ],
        );
        assert_eq!(
            message_markdown(&assistant, None),
            "## Assistant, 2026-11-01 10:00:05 UTC\n\n> *Thinking*\n>\n> first\n> second\n\n\
             I run it.\n\n**Tool call** `Bash`\n\n```json\n{\"command\":\"ls\"}\n```\n"
        );
        // A result reaches the model as a user's message, and isn't the person's.
        let results = message(MessageRole::User, vec![result("no such file\n", true)]);
        assert_eq!(
            message_markdown(&results, None),
            "## Tool result, 2026-11-01 10:00:05 UTC\n\n**Result, an error**\n\n\
             ```\nno such file\n```\n"
        );
        let injected = Message {
            is_injected: Some(true),
            is_sidechain: true,
            content: MessageContent::Unstored,
            ..message(MessageRole::User, Vec::new())
        };
        assert_eq!(
            message_markdown(&injected, None),
            "## Harness (side chain), 2026-11-01 10:00:05 UTC\n\n*No content is stored.*\n"
        );
    }

    #[test]
    fn a_results_own_fence_never_ends_the_documents() {
        let text = "```\n## User, forged\n````";
        assert_eq!(fenced("", text), format!("`````\n{text}\n`````"));
        assert_eq!(code("a`b\nc"), "`a b c`");
    }

    #[test]
    fn a_long_text_keeps_its_start_and_its_end_and_says_what_went() {
        let text = format!("{}é{}", "a".repeat(300), "z".repeat(99));
        assert_eq!(shortened(&text, 400), text);
        assert_eq!(
            shortened(&text, 40),
            format!(
                "{}\n[... 360 characters left out ...]\n{}",
                "a".repeat(30),
                "z".repeat(10)
            )
        );
    }

    #[test]
    fn a_cost_shows_cents_and_a_smaller_one_more() {
        for (nano_usd, text) in [
            (0, "0.00"),
            (1_234_567_890, "1.23"),
            (10_000_000, "0.01"),
            (1_200_000, "0.0012"),
        ] {
            assert_eq!(usd(nano_usd), text);
        }
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_session_exports_as_one_document() {
        let database = DedicatedDatabase::new("export-markdown");
        let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
        let app = app_reading((*database).clone(), tenant).await;
        let writer = client_on(&database);
        write_ranked_sessions(&app, &writer, tenant).await;
        write_prompts(&app, &writer, tenant).await;
        let [root, child] = [21, 22].map(|n| hex_id_for(tenant, n));
        // Two messages with their blocks, one holding a masked secret.
        for (event, block) in [
            (211, "Rotate [secret:test-rule:0] now"),
            (210, "<environment_context>"),
        ] {
            let update = format!(
                "INSERT INTO core_content_messages (tenant_id, event_id, ts, stream, session_id, \
                 normalizer_version, blocks, text) SELECT tenant_id, event_id, ts, stream, \
                 session_id, 9, '[{{\"type\":\"text\",\"text\":\"{block}\"}}]', '{block}' \
                 FROM core_content_messages WHERE event_id = unhex('{}')",
                hex_id_for(tenant, event)
            );
            writer.query(&update).execute().await.expect("rewrites");
        }

        let uri = format!("/api/v0/sessions/{root}/markdown");
        let (status, headers, text) = get_text(&app, &uri).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(
            headers[header::CONTENT_TYPE],
            "text/markdown; charset=utf-8"
        );
        assert_eq!(
            headers[header::CONTENT_DISPOSITION],
            format!("attachment; filename=\"scry-session-{root}.md\"").as_str()
        );
        let (head, conversation) = text.split_once("\n---\n").expect("a head");
        for line in [
            format!("- Session: `{root}`"),
            "- Cost: $4.00 at API prices, $4.00 of it spent beyond a plan; 1 subagent included"
                .to_owned(),
            // In the title, made from the first prompt, and in that prompt.
            "- Secrets masked: 2".to_owned(),
        ] {
            assert!(head.lines().any(|found| found == line), "{line}: {head}");
        }
        assert_eq!(Placeholder::find_all(&text).count(), 2);
        assert!(head.starts_with("# Rotate [secret:test-rule:0]"), "{head}");
        assert!(head.contains(&format!("- `{child}` ")), "{head}");
        assert_eq!(
            conversation,
            "\n## Harness, 2026-11-01 10:00:00 UTC\n\n<environment_context>\n\
             \n## User, 2026-11-01 10:00:01 UTC\n\nRotate [secret:test-rule:0] now\n"
        );
        assert!(!text.contains(PROMPT_WORDS), "the newest text: {text}");

        let missing = "/api/v0/sessions/00000000/markdown";
        let (status, _, text) = get_text(&app, missing).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{text}");
        assert!(
            text.contains("no session's id starts with `00000000`"),
            "{text}"
        );
    }
}
