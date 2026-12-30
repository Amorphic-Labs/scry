//! `core_message` and its content `core_content_messages`.

use std::iter;

use serde::{Deserialize, Serialize};

use super::RowHeader;
use crate::class::Column;
use crate::name::check_non_empty;
use crate::{CoreRow, EventId, LlmCallId, NativeId, SessionId, TurnId};

string_enum! {
    /// Who wrote a message.
    pub enum MessageRole {
        /// The person, or a harness speaking for them (a prompt).
        User => "user",
        /// The model.
        Assistant => "assistant",
        /// The harness's own instructions or notices.
        System => "system",
        /// Codex's developer instructions.
        Developer => "developer",
    }
}

string_newtype! {
    /// The harness setting that, turned on, sends content the harness withholds, as the harness
    /// spells it (Codex `log_user_prompt`, Claude Code `OTEL_LOG_USER_PROMPTS`).
    pub struct CaptureSetting, checked by check_non_empty;
}

/// A prompt whose text the harness withheld.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Withheld {
    /// The setting that would have sent the text.
    pub by: CaptureSetting,
    /// The text's length in the harness's own unit: Codex counts Unicode scalar values
    /// (`chars().count()`), Claude Code UTF-16 code units (JavaScript `String.length`).
    pub length: u64,
}

/// What an OTel prompt event holds of its prompt's text.
#[derive(Debug)]
pub enum PromptText<'a> {
    /// The text the harness sent.
    Sent(&'a str),
    /// The text the harness withheld.
    Withheld(Withheld),
    /// No text, such as a Codex input of only images: nothing to show and nothing withheld.
    Empty,
}

/// The user message an OTel prompt event writes under an id of its own, beside the transcript's
/// or rollout's message of the same prompt.
#[derive(Debug)]
pub struct OtelPrompt<'a> {
    /// The message's header.
    pub header: RowHeader,
    /// The session.
    pub session_id: SessionId,
    /// The turn, when the event names it.
    pub turn_id: Option<TurnId>,
    /// See [`MessageRow::native_id`].
    pub native_id: NativeId,
    /// See [`MessageRow::claude_code_agent_id`].
    pub claude_code_agent_id: Option<NativeId>,
    /// See [`MessageRow::is_injected`]: null where the harness's prompt event can't say who
    /// wrote the prompt.
    pub is_injected: Option<bool>,
    /// The prompt's text, or the mark of its withholding.
    pub text: PromptText<'a>,
}

impl OtelPrompt<'_> {
    /// The prompt's `core_message` row, then its `core_content_messages` row of the text as one
    /// text block when the harness sent it; a withheld or empty prompt has no content row.
    pub fn rows(self) -> Vec<CoreRow> {
        let Self {
            header,
            session_id,
            turn_id,
            native_id,
            claude_code_agent_id,
            is_injected,
            text,
        } = self;
        let (content, withheld) = match text {
            PromptText::Sent(text) => (
                Some(ContentMessageRow::from_text(
                    header.clone(),
                    session_id,
                    text,
                )),
                None,
            ),
            PromptText::Withheld(withheld) => (None, Some(withheld)),
            PromptText::Empty => (None, None),
        };
        let message = MessageRow {
            header,
            session_id,
            turn_id,
            native_id,
            parent_event_id: None,
            role: MessageRole::User,
            is_injected,
            claude_code_is_sidechain: None,
            claude_code_is_api_error: None,
            claude_code_agent_id,
            source_offset: None,
            llm_call_id: None,
            withheld,
        };
        iter::once(CoreRow::Message(Box::new(message)))
            .chain(content.map(|content| CoreRow::ContentMessages(Box::new(content))))
            .collect()
    }
}

/// A `core_message` row: one prompt or response.
///
/// A transcript's or rollout's message is keyed on its native id without the session, so a
/// fork's copied lines collapse onto the original's rows; an OTel prompt event's ([`OtelPrompt`])
/// is keyed under an id of its own, which its harness derives from the session and the event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageRow {
    /// The row header.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session.
    pub session_id: SessionId,
    /// The turn, when the record names it.
    pub turn_id: Option<TurnId>,
    /// The harness's own message id (Claude Code line `uuid`, which its OTel prompt event names
    /// as `message.uuid`); an OTel prompt event that names none takes its `event.timestamp`.
    pub native_id: NativeId,
    /// The message it answers or follows (Claude Code `parentUuid`).
    pub parent_event_id: Option<EventId>,
    /// Who wrote it.
    pub role: MessageRole,
    /// Whether the harness, not a person or the model, wrote it into the conversation (a
    /// reminder, a notification, a command's output), by the harness's own rule; null when the
    /// harness records no marker. Claude Code writes a tool's result back as a user message,
    /// which is injected, so a reader that shows results with their calls picks those out by
    /// their `tool_result` content blocks; Codex writes tool output as tool rows, never as
    /// messages.
    pub is_injected: Option<bool>,
    /// Whether it sits on a side chain (Claude Code `isSidechain`), off the main thread.
    pub claude_code_is_sidechain: Option<bool>,
    /// Whether Claude Code wrote it to end a request that failed for good
    /// (`isApiErrorMessage`), which the retry link reads.
    pub claude_code_is_api_error: Option<bool>,
    /// Claude Code's `agentId`: null in a session's main transcript, set in a subagent's.
    pub claude_code_agent_id: Option<NativeId>,
    /// The record's byte offset in its file (`scry.offset`), which orders a chain.
    pub source_offset: Option<u64>,
    /// The model call that wrote it, from the record that holds the message: a Claude Code
    /// assistant line's `requestId` or an Antigravity planner step in its conversation.
    /// Null on input, an API error line, which writes no call, and every Codex message,
    /// since no Codex record names the response an item came from.
    pub llm_call_id: Option<LlmCallId>,
    /// A prompt the harness withheld, which then has no content row; `None` on every message
    /// with content. Stored as `withheld_by` and `withheld_length`, set or null together.
    #[serde(flatten, with = "withheld_columns")]
    pub withheld: Option<Withheld>,
}

/// [`MessageRow::withheld`] as its two columns.
mod withheld_columns {
    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::{CaptureSetting, Withheld};

    #[derive(Serialize, Deserialize)]
    struct Columns {
        withheld_by: Option<CaptureSetting>,
        withheld_length: Option<u64>,
    }

    #[expect(
        clippy::ref_option,
        reason = "serde's `with` passes the field by reference"
    )]
    pub(super) fn serialize<S: Serializer>(
        withheld: &Option<Withheld>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        Columns {
            withheld_by: withheld.as_ref().map(|withheld| withheld.by.clone()),
            withheld_length: withheld.as_ref().map(|withheld| withheld.length),
        }
        .serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Withheld>, D::Error> {
        match Columns::deserialize(deserializer)? {
            Columns {
                withheld_by: Some(by),
                withheld_length: Some(length),
            } => Ok(Some(Withheld { by, length })),
            Columns {
                withheld_by: None,
                withheld_length: None,
            } => Ok(None),
            Columns { .. } => Err(D::Error::custom(
                "withheld_by and withheld_length are set or null together",
            )),
        }
    }
}

pub(super) const COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("turn_id"),
    Column::meta("native_id"),
    Column::meta("parent_event_id"),
    Column::meta("role"),
    Column::meta("is_injected"),
    Column::meta("claude_code_is_sidechain"),
    Column::meta("claude_code_is_api_error"),
    Column::meta("claude_code_agent_id"),
    Column::meta("source_offset"),
    Column::meta("llm_call_id"),
    Column::meta("withheld_by"),
    Column::meta("withheld_length"),
];

/// A `core_content_messages` row: a message's content, under its `event_id`, with a text
/// index on `text`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentMessageRow {
    /// The row header; `event_id` is the message's.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session, so its messages read without a join.
    pub session_id: SessionId,
    /// The content blocks as the harness wrote them, a JSON array, except that a Claude Code
    /// `thinking` block keeps no `signature`, a token only Claude's API reads, and a Claude Code
    /// `tool_result` block whose content its call's `core_content_tool_results` row holds names
    /// that row, a [`StoredResult`] under [`STORED_RESULT`], in place of the content, so the
    /// output is stored once. The named row is one the same raw record wrote, since readers find
    /// it by the message's `raw_ref`.
    pub blocks: Box<str>,
    /// The blocks' text, joined, for search.
    pub text: Box<str>,
    /// The secret values masked out of the content columns, by the index their
    /// `[secret:<rule>:<index>]` placeholders name; empty when nothing was masked.
    pub secrets: Box<[Box<str>]>,
}

/// The key under which a stored `tool_result` block holds its [`StoredResult`] in place of its
/// content.
pub const STORED_RESULT: &str = "scry_result";

/// The attribute on a message row a Claude Code attachment line writes, with its type.
///
/// Its line is no `user` or `assistant` line, so it is never a line of a run
/// [`crate::CLAUDE_CODE_RUN_HASH_LINKER`] hashes, whatever its message's role.
pub const CLAUDE_CODE_ATTACHMENT_TYPE: &str = "claude-code.attachment_type";

/// The `core_content_tool_results` row a stored `tool_result` block names in place of its
/// content, by how the row holds that content. The row is one the block's own raw record wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoredResult {
    /// The content was a string, and the row's `result` is its text.
    Text(EventId),
    /// The content was other JSON, and the row's `result` is that JSON.
    Json(EventId),
}

impl ContentMessageRow {
    /// The content of a message of plain text, as one text block.
    pub fn from_text(header: RowHeader, session_id: SessionId, text: &str) -> Self {
        Self {
            header,
            session_id,
            blocks: serde_json::json!([{ "type": "text", "text": text }])
                .to_string()
                .into(),
            text: text.into(),
            secrets: Box::default(),
        }
    }
}

pub(super) const CONTENT_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::content("blocks"),
    Column::content("text"),
    Column::secret("secrets"),
];

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::CoreTable;
    use crate::entity::fixtures::{assert_round_trip, header, id, id_in};

    pub(crate) fn message_row() -> MessageRow {
        MessageRow {
            header: header(CoreTable::Message, "m-2"),
            session_id: id("s-1"),
            turn_id: Some(id("t-1")),
            native_id: "m-2".parse().expect("valid id"),
            parent_event_id: Some(id_in(CoreTable::Message, "m-1")),
            role: MessageRole::Assistant,
            is_injected: Some(false),
            claude_code_is_sidechain: Some(false),
            claude_code_is_api_error: Some(false),
            claude_code_agent_id: None,
            source_offset: Some(512),
            llm_call_id: Some(id("req-1")),
            withheld: None,
        }
    }

    fn withheld_message() -> MessageRow {
        MessageRow {
            header: header(CoreTable::Message, "m-3"),
            session_id: id("s-1"),
            turn_id: None,
            native_id: "2026-11-05T17:00:00.000Z".parse().expect("valid id"),
            parent_event_id: None,
            role: MessageRole::User,
            is_injected: Some(false),
            claude_code_is_sidechain: None,
            claude_code_is_api_error: None,
            claude_code_agent_id: None,
            source_offset: None,
            llm_call_id: None,
            withheld: Some(Withheld {
                by: "log_user_prompt".parse().expect("valid setting"),
                length: 18,
            }),
        }
    }

    #[test]
    fn withheld_message_round_trip() {
        assert_round_trip(CoreTable::Message, &withheld_message());
    }

    #[test]
    fn a_withheld_mark_is_read_only_with_both_its_columns() {
        let json = serde_json::to_value(withheld_message()).expect("serializes");
        for column in ["withheld_by", "withheld_length"] {
            let mut half = json.clone();
            half[column] = serde_json::Value::Null;
            assert!(
                serde_json::from_value::<MessageRow>(half).is_err(),
                "{column} null"
            );
        }
    }

    #[test]
    fn an_otel_prompt_has_a_content_row_only_when_its_text_was_sent() {
        let rows = |text| {
            OtelPrompt {
                header: header(CoreTable::Message, "m-3"),
                session_id: id("s-1"),
                turn_id: None,
                native_id: "2026-11-05T17:00:00.000Z".parse().expect("valid id"),
                claude_code_agent_id: None,
                is_injected: Some(false),
                text,
            }
            .rows()
        };
        let withheld = withheld_message().withheld.expect("withheld");
        let withheld_rows = rows(PromptText::Withheld(withheld));
        let [CoreRow::Message(message)] = withheld_rows.as_slice() else {
            panic!("the message alone");
        };
        assert_eq!(**message, withheld_message());

        let empty_rows = rows(PromptText::Empty);
        let [CoreRow::Message(message)] = empty_rows.as_slice() else {
            panic!("the message alone");
        };
        assert_eq!(message.withheld, None);

        let sent_rows = rows(PromptText::Sent("Rename it."));
        let [CoreRow::Message(message), CoreRow::ContentMessages(content)] = sent_rows.as_slice()
        else {
            panic!("the message and its content");
        };
        assert_eq!(
            **message,
            MessageRow {
                withheld: None,
                ..withheld_message()
            }
        );
        assert_eq!(
            (content.header.event_id, &*content.blocks, &*content.text),
            (
                message.header.event_id,
                r#"[{"text":"Rename it.","type":"text"}]"#,
                "Rename it."
            )
        );
    }

    #[test]
    fn message_round_trip() {
        assert_round_trip(CoreTable::Message, &message_row());
    }

    pub(crate) fn content_message_row() -> ContentMessageRow {
        ContentMessageRow {
            header: header(CoreTable::Message, "m-2"),
            session_id: id("s-1"),
            blocks: r#"[{"type":"text","text":"Done."}]"#.into(),
            text: "Done.".into(),
            secrets: Box::default(),
        }
    }

    #[test]
    fn content_message_round_trip() {
        assert_round_trip(CoreTable::ContentMessages, &content_message_row());
    }
}
