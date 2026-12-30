//! The first prompt a person typed into a session, whose first line names a session with no title.

use scry_query::{CompiledQuery, NEWEST_ROW_ORDER, TENANT_PARAM_SQL, TenantCondition};
use scry_schema::{SESSION_FACT_TABLE, SessionId, TenantId};
use serde::Deserialize;

use crate::tree::session_ids_param;

/// The heading a Codex editor extension puts between the editor's context and the person's own
/// words; Codex names its threads by the text after it (`strip_user_message_prefix`,
/// `protocol/src/protocol.rs`, 0.165.0).
const CODEX_REQUEST_HEADING: &str = "## My request for Codex:";

/// The most characters a line keeps, more than a name's widest place shows.
const LINE_CHARS_MAX: usize = 200;

/// The start of the first prompt a person typed into one session.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FirstPromptRow {
    /// The session.
    pub session_id: SessionId,
    /// The prompt's first 1,000 characters, each secret the sanitizer tagged a placeholder, as
    /// the transcript reads them.
    pub text: String,
}

impl FirstPromptRow {
    /// The first line that isn't blank, ending in an ellipsis past 200 characters; none when the
    /// prompt has no words, as one of only an image.
    pub fn line(&self) -> Option<String> {
        let command = slash_command(&self.text);
        let line = command
            .as_deref()
            .unwrap_or(&self.text)
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())?;
        Some(match line.char_indices().nth(LINE_CHARS_MAX) {
            Some((end, _)) => format!("{}…", line[..end].trim_end()),
            None => line.to_owned(),
        })
    }
}

/// The slash command a person typed, `/name arguments`, out of the tags Claude Code records one
/// in; none for any other prompt.
fn slash_command(text: &str) -> Option<String> {
    let tagged = |open: &str| {
        let (_, rest) = text.split_once(open)?;
        rest.split("</command-").next()
    };
    if !text.trim_start().starts_with("<command-") {
        return None;
    }
    let name = tagged("<command-name>")?;
    let arguments = tagged("<command-args>").unwrap_or_default();
    Some(format!("{name} {arguments}"))
}

/// The first prompt a person typed into each of `tenant`'s `sessions`, at most 1,000 of them, by
/// session; no row for one with none, or whose first has no stored text.
///
/// A message its harness marks as its own, or doesn't mark at all, isn't a prompt a person typed,
/// nor is any of a subagent's, whose prompts its parent's model wrote. A prompt from a transcript
/// or rollout comes before an OTel copy of one, which the transcript hides beside it
/// ([`messages_sql`](scry_query::messages_sql)). The read keys the messages by session, then one
/// message's content for each.
pub fn first_prompts(tenant: TenantId, sessions: &[SessionId]) -> CompiledQuery<FirstPromptRow> {
    let among =
        "session_id IN (SELECT toFixedString(unhex(arrayJoin({session_ids:Array(String)})), 16))";
    // Of one normalizer version's rows, the transcript picks by a hash of `blocks`
    // (`MESSAGE_CONTENT_PICK`). `text` holds the same words, and hashing it leaves the table's
    // widest column unread.
    let sql = format!(
        "SELECT lower(hex(prompt_session)) AS session_id, prompt AS text \
         FROM (SELECT session_id AS prompt_session, \
                argMax(substringUTF8(splitByString('{CODEX_REQUEST_HEADING}', text)[-1], 1, 1000), \
                    (normalizer_version, cityHash64(text))) AS prompt \
            FROM core_content_messages \
            WHERE {TENANT_PARAM_SQL} AND (session_id, event_id) IN \
                (SELECT session_id, \
                    argMin(event_id, (endsWith(stream, '.otel'), {NEWEST_ROW_ORDER})) \
                FROM core_message \
                WHERE {TENANT_PARAM_SQL} AND {among} AND role = 'user' AND is_injected = false \
                    AND ifNull(claude_code_is_sidechain, false) = false \
                    AND session_id NOT IN (SELECT session_id FROM {SESSION_FACT_TABLE} FINAL \
                        WHERE {TENANT_PARAM_SQL} AND {among} AND relation = 'subagent') \
                GROUP BY session_id) \
            GROUP BY prompt_session) \
         ORDER BY session_id"
    );
    CompiledQuery::new(
        sql,
        vec![TenantCondition::param(tenant), session_ids_param(sessions)],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str) -> Option<String> {
        FirstPromptRow {
            session_id: format!("{:032x}", 1).parse().expect("32 hex digits"),
            text: text.to_owned(),
        }
        .line()
    }

    #[test]
    fn a_prompts_line_is_its_first_with_words_and_a_slash_command_reads_as_it_was_typed() {
        let cases = [
            (
                "\n  Fix the parser  \nIt drops rows.",
                Some("Fix the parser"),
            ),
            (" \n\t\n", None),
            ("", None),
            // A placeholder stays whole, and only Claude Code's own command tags are read.
            (
                "Rotate [secret:github-pat:0] now",
                Some("Rotate [secret:github-pat:0] now"),
            ),
            ("<Button> loses its label", Some("<Button> loses its label")),
            (
                "<command-message>review</command-message>\n<command-name>/review</command-name>\n\
                 <command-args>src/parser\nand its tests</command-args>",
                Some("/review src/parser"),
            ),
            (
                "<command-name>/cost</command-name>\n<command-args></command-args>",
                Some("/cost"),
            ),
        ];
        for (text, expected) in cases {
            assert_eq!(line(text).as_deref(), expected, "{text:?}");
        }
    }

    #[test]
    fn a_line_past_the_limit_ends_in_an_ellipsis() {
        let whole = "é".repeat(LINE_CHARS_MAX);
        assert_eq!(line(&whole), Some(whole.clone()));
        assert_eq!(line(&format!("{whole}é")), Some(format!("{whole}…")));
    }
}
