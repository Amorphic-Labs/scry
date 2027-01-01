//! A session's transcript: its messages in thread order, each with its stored content blocks
//! (the form [`scry_schema::ContentMessageRow::blocks`] documents) read into one form the
//! harnesses share.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, TimeDelta, Utc};
use scry_query::{
    CompiledQuery, HARNESS_SQL, MESSAGE_CONTENT_PICK, Param, ParamValue, PickedRevision,
    TENANT_PARAM_SQL, TOOL_RESULT_PICK, TenantCondition, session_messages_sql,
};
use scry_schema::{
    EventId, HarnessKind, MessageRole, NativeId, STORED_RESULT, SessionId, StoredResult, TenantId,
};
use serde::Deserialize;
use serde_json::Value;

use crate::facts::SESSION_SQL;

/// Where a page of a transcript starts: after the message at this place in thread order, the
/// previous page's last. Cursors order as the transcript does, by their fields in turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ThreadCursor {
    /// That message's [`MessageRow::thread_offset`].
    pub offset: u64,
    /// When it was written.
    pub at: DateTime<Utc>,
    /// The message.
    pub id: EventId,
}

/// The thread offset of a message with no offset in its file, such as an OTel prompt: it sorts
/// after every message that has one.
const NO_THREAD_OFFSET: u64 = u64::MAX;

/// The bit a cursor's token flips in its instant's nanoseconds, so earlier instants sort first.
const SIGN_BIT: u64 = 1 << 63;

impl ThreadCursor {
    /// The cursor a page starts after to read this message and every one after it, and those at
    /// its offset and instant before it: the greatest id one nanosecond earlier, which no message
    /// holds.
    #[must_use]
    pub fn before(self) -> Self {
        Self {
            at: self.at - TimeDelta::nanoseconds(1),
            id: EventId::from_bytes([u8::MAX; 16]),
            ..self
        }
    }
}

impl From<&scry_schema::MessageRow> for ThreadCursor {
    /// The place in thread order of a stored message row.
    fn from(message: &scry_schema::MessageRow) -> Self {
        Self {
            offset: message.source_offset.unwrap_or(NO_THREAD_OFFSET),
            at: message.header.ts,
            id: message.header.event_id,
        }
    }
}

/// The cursor as a transcript's page token: its offset, its instant in nanoseconds since the
/// epoch with the sign bit flipped, and its id, as 64 lowercase hex digits, so tokens sort as
/// strings in thread order. An instant past 2262, which no stored row holds, takes the last
/// nanosecond that fits.
impl fmt::Display for ThreadCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { offset, at, id } = self;
        let ns = at.timestamp_nanos_opt().unwrap_or(i64::MAX).cast_unsigned() ^ SIGN_BIT;
        write!(f, "{offset:016x}{ns:016x}{id}")
    }
}

impl FromStr for ThreadCursor {
    type Err = ParseThreadCursorError;

    /// The cursor a page token names; refused when [`Display`](fmt::Display) didn't write it.
    fn from_str(token: &str) -> Result<Self, Self::Err> {
        // Lowercase hex only, so no two tokens name one cursor and `from_str_radix` takes no sign.
        if token.len() != 64
            || !token
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(ParseThreadCursorError);
        }
        let (offset, rest) = token.split_at(16);
        let (ns, id) = rest.split_at(16);
        let hex = |digits| u64::from_str_radix(digits, 16).map_err(|_| ParseThreadCursorError);
        Ok(Self {
            offset: hex(offset)?,
            at: DateTime::from_timestamp_nanos((hex(ns)? ^ SIGN_BIT).cast_signed()),
            id: id.parse().map_err(|_| ParseThreadCursorError)?,
        })
    }
}

/// A transcript page token that no [`ThreadCursor`] wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("cannot parse a transcript page token")]
pub struct ParseThreadCursorError;

/// One message of a session, as stored.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageRow {
    /// The message.
    pub id: EventId,
    /// Its turn.
    pub turn_id: Option<EventId>,
    /// The message it follows (Claude Code's `parentUuid`); Codex names none.
    pub parent_id: Option<EventId>,
    /// When it was written.
    pub ts: DateTime<Utc>,
    /// Who wrote it.
    pub role: MessageRole,
    /// The harness that wrote it.
    pub harness: HarnessKind,
    /// Whether it sits on a side chain (Claude Code's `isSidechain`).
    pub is_sidechain: bool,
    /// Whether the harness wrote it into the conversation; null where no record says.
    pub is_injected: Option<bool>,
    /// Whether Claude Code wrote it to end a request that failed for good.
    pub is_api_error: bool,
    /// The model call that wrote it; null where its record names none.
    pub llm_call_id: Option<EventId>,
    /// Its byte offset in its file, or `u64::MAX` when it has none, which puts it after every
    /// message that has one.
    pub thread_offset: u64,
    /// Its content blocks, in the stored form of [`scry_schema::ContentMessageRow::blocks`],
    /// whose stored result blocks [`MessageContent::new`] fills from the page's result rows; null
    /// when no content row holds them.
    pub blocks: Option<String>,
    /// The normalizer version of the content row `blocks` comes from; null with `blocks`.
    pub normalizer_version: Option<u32>,
    /// That row's [`MESSAGE_CONTENT_PICK`] hash of `blocks`; null with `blocks`.
    pub content_hash: Option<u64>,
    /// The setting that would have captured content the harness withheld, as the harness spells
    /// it; null when it sent the content.
    pub withheld_by: Option<String>,
    /// The withheld content's length in the harness's own unit, when it sent one: characters for
    /// Codex, UTF-16 code units for Claude Code.
    pub withheld_length: Option<u64>,
}

impl MessageRow {
    /// Its place in thread order.
    pub const fn cursor(&self) -> ThreadCursor {
        ThreadCursor {
            offset: self.thread_offset,
            at: self.ts,
            id: self.id,
        }
    }
}

/// What a message holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MessageContent {
    /// Its blocks, from its content row.
    Blocks {
        /// The blocks, in order.
        blocks: Vec<ContentBlock>,
        /// The revision of the content row they come from, which a reveal of their secrets
        /// sends.
        revision: PickedRevision,
    },
    /// No content row holds its blocks: an empty prompt, or a message whose content row a replay
    /// is swapping.
    Unstored,
    /// The harness withheld its content.
    Withheld {
        /// The harness.
        harness: HarnessKind,
        /// The setting that would capture it, as the harness spells it.
        setting: String,
        /// Its length in the harness's own unit, when it sent one: characters for Codex, UTF-16
        /// code units for Claude Code.
        length: Option<u64>,
    },
}

/// One content block, in a form the harnesses share.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContentBlock {
    /// Text: Claude Code `text`, Codex `input_text` and `output_text`.
    Text(String),
    /// The model's reasoning: Claude Code `thinking` and `redacted_thinking` (null), Codex
    /// `summary_text` and `reasoning_text`.
    Thinking(Option<String>),
    /// A tool call the model asked for.
    ToolUse {
        /// The stored tool call it is, by its native id in the session.
        tool_call_id: Option<EventId>,
        /// The tool's name.
        name: String,
        /// Its arguments, as JSON text.
        input: String,
    },
    /// A tool call's result.
    ToolResult {
        /// The stored tool call it answers.
        tool_call_id: Option<EventId>,
        /// Its text and the row that holds it, or the row it names while that isn't stored yet.
        content: ToolResultContent,
        /// Whether the harness marked it an error.
        is_error: bool,
    },
    /// An image, with its media type when known.
    Image(Option<String>),
    /// A block no other variant reads: its `type` (empty when it has none) and its JSON.
    Other {
        /// Its type, as the harness named it.
        block_type: String,
        /// The whole block, as JSON text.
        raw: String,
    },
}

impl ContentBlock {
    /// Stored text that doesn't parse as JSON, shown as one block of it with no type.
    pub(crate) fn unparsed(raw: &str) -> Self {
        Self::Other {
            block_type: String::new(),
            raw: raw.to_owned(),
        }
    }
}

/// Where a tool result's text comes from: the row that holds the text, its text parts joined by
/// newlines, whose secrets its placeholders name, or the row it names while that isn't stored yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolResultContent {
    /// The message's own content row holds the text.
    Inline(String),
    /// A tool call's stored result row holds the text.
    Stored {
        /// The tool call whose result row it is.
        row_id: EventId,
        /// The row's result: its text as stored, or its JSON content's text parts joined.
        text: String,
        /// The result row's revision, which a reveal of its secrets sends.
        revision: PickedRevision,
    },
    /// It names the result row of a tool call, which isn't stored yet, as while the tools
    /// normalizer runs behind the conversation one or a replay swaps its session's rows.
    Unstored {
        /// The tool call whose result row it names.
        row_id: EventId,
    },
}

/// A block as a harness writes it, for the types [`ContentBlock`] reads.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum NativeBlock {
    #[serde(alias = "input_text", alias = "output_text")]
    Text {
        text: String,
    },
    Thinking {
        thinking: String,
    },
    RedactedThinking,
    #[serde(alias = "reasoning_text")]
    SummaryText {
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        tool_use_id: String,
        #[serde(default)]
        content: Value,
        #[serde(default)]
        is_error: Option<bool>,
    },
    Image {
        source: Option<ImageSource>,
    },
    InputImage {
        image_url: Option<String>,
    },
}

/// A Claude Code image block's source.
#[derive(Deserialize)]
struct ImageSource {
    media_type: Option<String>,
}

/// The tool calls and results a page's tool blocks join.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageTools {
    /// The session's tool calls, by native id.
    calls: BTreeMap<NativeId, EventId>,
    /// The tool results the page's messages' lines wrote, by tool call.
    results: BTreeMap<EventId, ToolResultRow>,
}

impl PageTools {
    /// The session's tool calls `calls`, from [`tool_call_ids`], and the page's tool results
    /// `results`, from [`TranscriptPage::results`].
    pub fn new(calls: Vec<ToolCallIdRow>, results: Vec<ToolResultRow>) -> Self {
        Self {
            calls: calls
                .into_iter()
                .map(|row| (row.native_id, row.id))
                .collect(),
            results: results.into_iter().map(|row| (row.id, row)).collect(),
        }
    }

    /// The stored tool call of native id `native_id`.
    fn call(&self, native_id: &str) -> Option<EventId> {
        let native_id = native_id.parse::<NativeId>().ok()?;
        self.calls.get(&native_id).copied()
    }

    /// The text of the result row `stored` names, with that row's revision; unstored when the
    /// page read no such row.
    fn stored_content(&self, stored: StoredResult) -> ToolResultContent {
        let (StoredResult::Text(id) | StoredResult::Json(id)) = stored;
        let Some(row) = self.results.get(&id) else {
            return ToolResultContent::Unstored { row_id: id };
        };
        let text = match stored {
            StoredResult::Text(_) => row.result.clone(),
            StoredResult::Json(_) => {
                serde_json::from_str(&row.result).map_or_default(|content| result_text(&content))
            }
        };
        ToolResultContent::Stored {
            row_id: id,
            text,
            revision: PickedRevision {
                normalizer_version: row.normalizer_version,
                content_hash: row.content_hash,
            },
        }
    }
}

impl MessageContent {
    /// What the message `row` holds, from its content columns: its blocks and their content
    /// row's revision, [`MessageContent::Unstored`] when no content row holds them, or the fact
    /// that its harness withheld them. Its tool blocks join their stored tool calls and results in
    /// `tools`.
    pub fn new(row: MessageRow, tools: &PageTools) -> Self {
        let MessageRow {
            harness,
            blocks,
            normalizer_version,
            content_hash,
            withheld_by,
            withheld_length,
            ..
        } = row;
        if let Some(setting) = withheld_by {
            return Self::Withheld {
                harness,
                setting,
                length: withheld_length,
            };
        }
        // The page left-joins the content row, so its columns are all null or all set.
        match (blocks, normalizer_version, content_hash) {
            (Some(blocks), Some(normalizer_version), Some(content_hash)) => Self::Blocks {
                blocks: content_blocks(&blocks, tools),
                revision: PickedRevision {
                    normalizer_version,
                    content_hash,
                },
            },
            _ => Self::Unstored,
        }
    }
}

/// The blocks of a message's content JSON, `blocks`, an array of stored blocks (the form
/// [`scry_schema::ContentMessageRow::blocks`] documents).
///
/// A block of a type or shape it doesn't read, or text that isn't such an array, comes back as
/// [`ContentBlock::Other`]. A tool block's call and a stored result block's content come from
/// `tools`.
fn content_blocks(blocks: &str, tools: &PageTools) -> Vec<ContentBlock> {
    match serde_json::from_str::<Value>(blocks) {
        Ok(Value::Array(blocks)) => blocks
            .iter()
            .map(|block| content_block(block, tools))
            .collect(),
        Ok(other) => vec![other_block(&other)],
        Err(_) => vec![ContentBlock::unparsed(blocks)],
    }
}

/// A stored or API content block as the transcript page shows it, its tool call and stored result
/// from `tools`; a block it can't read comes back as [`other_block`]'s [`ContentBlock::Other`].
pub(crate) fn content_block(block: &Value, tools: &PageTools) -> ContentBlock {
    let Ok(native) = NativeBlock::deserialize(block) else {
        return other_block(block);
    };
    match native {
        NativeBlock::Text { text } => ContentBlock::Text(text),
        NativeBlock::Thinking { thinking: text } | NativeBlock::SummaryText { text } => {
            ContentBlock::Thinking(Some(text))
        }
        NativeBlock::RedactedThinking => ContentBlock::Thinking(None),
        NativeBlock::ToolUse { id, name, input } => ContentBlock::ToolUse {
            tool_call_id: tools.call(&id),
            name,
            input: input.to_string(),
        },
        NativeBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
        } => {
            let Ok(stored) = block
                .get(STORED_RESULT)
                .map(StoredResult::deserialize)
                .transpose()
            else {
                return other_block(block);
            };
            let content = match stored {
                Some(stored) => tools.stored_content(stored),
                None => ToolResultContent::Inline(result_text(&content)),
            };
            ContentBlock::ToolResult {
                tool_call_id: tools.call(&tool_use_id),
                content,
                is_error: is_error.unwrap_or(false),
            }
        }
        NativeBlock::Image { source } => {
            ContentBlock::Image(source.and_then(|source| source.media_type))
        }
        // Codex sends an image as a data URL, `data:<media type>;base64,…`.
        NativeBlock::InputImage { image_url } => ContentBlock::Image(image_url.and_then(|url| {
            let (media_type, _) = url.strip_prefix("data:")?.split_once(';')?;
            Some(media_type.to_owned())
        })),
    }
}

/// A tool result's text: its content when that is a string, else its text parts joined.
fn result_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|part| part.get("text")?.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// `block` shown as its JSON under its `type`, empty when it has none.
pub(crate) fn other_block(block: &Value) -> ContentBlock {
    ContentBlock::Other {
        block_type: block
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        raw: block.to_string(),
    }
}

/// A tool call's result, which a stored `tool_result` block names in place of its content.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolResultRow {
    /// The tool call.
    pub id: EventId,
    /// Its result: a string's text, or other content's JSON.
    pub result: String,
    /// The normalizer version of the row `result` comes from.
    pub normalizer_version: u32,
    /// That row's [`TOOL_RESULT_PICK`] hash of `result`.
    pub content_hash: u64,
}

/// One page of `tenant`'s session `session`'s messages in thread order: at most `limit` of the
/// ones [`session_messages_sql`] shows, starting after `after`.
///
/// Thread order is each message's byte offset in its file, then its time, then its id. A
/// session's messages all come from one file, its transcript or rollout, which the harness only
/// appends to, so a message's parent always sits at a smaller offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TranscriptPage {
    /// The tenant.
    pub tenant: TenantId,
    /// The session.
    pub session: SessionId,
    /// Where the page starts; `None` for the first page.
    pub after: Option<ThreadCursor>,
    /// How many messages it passes over from there.
    pub skip: u32,
    /// The most messages it holds.
    pub limit: u32,
}

impl TranscriptPage {
    /// The page's messages, with their blocks.
    pub fn messages(&self) -> CompiledQuery<MessageRow> {
        CompiledQuery::new(page_messages_sql(&Self::page_sql()), self.params())
    }

    /// The tool results the page's messages' transcript lines wrote, by tool call.
    ///
    /// A result comes from the same transcript line as its message, so it is picked by the
    /// page's messages' raw records, without their blocks, and reads at the same time as them.
    pub fn results(&self) -> CompiledQuery<ToolResultRow> {
        CompiledQuery::new(page_results_sql(&Self::page_sql()), self.params())
    }

    /// The page's messages, as a subquery over the parameters [`Self::params`] binds.
    fn page_sql() -> String {
        // The page is picked from the messages alone, so only its messages' text is read and
        // decompressed, not the whole session's.
        format!(
            "(SELECT * FROM {grouped} \
             WHERE NOT {{has_after:Bool}} OR (thread_offset, message_ts, message_id) > \
                ({{after_offset:UInt64}}, fromUnixTimestamp64Nano({{after_ts:Int64}}, 'UTC'), \
                 toFixedString(unhex({{after_id:String}}), 16)) \
             ORDER BY thread_offset, message_ts, message_id \
             LIMIT {{limit:UInt32}} OFFSET {{skip:UInt32}})",
            grouped = grouped_messages_sql("true")
        )
    }

    /// The parameters [`Self::page_sql`] reads.
    fn params(&self) -> Vec<Param> {
        let Self {
            tenant,
            session,
            after,
            skip,
            limit,
        } = *self;
        vec![
            TenantCondition::param(tenant),
            Param::new("session_id", ParamValue::Text(session.to_string())),
            Param::new("has_after", ParamValue::Bool(after.is_some())),
            Param::new(
                "after_offset",
                ParamValue::UInt64(after.map_or(0, |cursor| cursor.offset)),
            ),
            Param::new(
                "after_ts",
                ParamValue::Instant(after.map_or(DateTime::UNIX_EPOCH, |cursor| cursor.at)),
            ),
            Param::new(
                "after_id",
                ParamValue::Text(after.map_or_default(|cursor| cursor.id.to_string())),
            ),
            Param::new("skip", ParamValue::UInt32(skip)),
            Param::new("limit", ParamValue::UInt32(limit)),
        ]
    }
}

/// How long a session's transcript is, and where in it an instant falls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranscriptExtentRow {
    /// Its messages.
    pub message_count: u32,
    /// How many come, in thread order, before the first one written from the instant asked about on;
    /// all of them when none was.
    pub position: u32,
}

/// The extent of `tenant`'s session `session`'s transcript, as [`TranscriptPage`] pages it, with
/// the position of the first message written at `at` or later.
pub fn transcript_extent(
    tenant: TenantId,
    session: SessionId,
    at: DateTime<Utc>,
) -> CompiledQuery<TranscriptExtentRow> {
    // A thread's lines don't always follow its clock, so the earliest message from `at` on is
    // found by time and placed by its line.
    CompiledQuery::new(
        format!(
            "SELECT toUInt32(count()) AS message_count, \
                if(countIf(is_from_at) = 0, message_count, \
                    argMinIf(earlier, (message_ts, earlier), is_from_at)) AS position \
             FROM (SELECT message_ts, toUInt32(row_number() \
                    OVER (ORDER BY thread_offset, message_ts, message_id) - 1) AS earlier, \
                message_ts >= fromUnixTimestamp64Nano({{at:Int64}}, 'UTC') AS is_from_at \
                FROM {grouped})",
            grouped = grouped_messages_sql("true")
        ),
        vec![
            TenantCondition::param(tenant),
            Param::new("session_id", ParamValue::Text(session.to_string())),
            Param::new("at", ParamValue::Instant(at)),
        ],
    )
}

/// A read of the messages `ids` of `tenant`'s session `session`, in thread order, as a transcript
/// page shows them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TranscriptRead<'a> {
    /// The tenant whose rows the read binds.
    pub tenant: TenantId,
    /// The session the messages belong to.
    pub session: SessionId,
    /// The messages, by `event_id`.
    pub ids: &'a [EventId],
}

impl TranscriptRead<'_> {
    /// The messages, with their blocks.
    pub fn messages(&self) -> CompiledQuery<MessageRow> {
        CompiledQuery::new(page_messages_sql(&Self::by_id_sql()), self.params())
    }

    /// The tool results the messages' transcript lines wrote, by tool call.
    pub fn results(&self) -> CompiledQuery<ToolResultRow> {
        CompiledQuery::new(page_results_sql(&Self::by_id_sql()), self.params())
    }

    /// The messages, as a subquery over the parameters [`Self::params`] binds.
    fn by_id_sql() -> String {
        // Count prompts across the session's message rows before filtering by id. Only the
        // requested messages need their text read.
        format!(
            "(SELECT * FROM {grouped} ORDER BY thread_offset, message_ts, message_id)",
            grouped = grouped_messages_sql(
                "event_id IN (SELECT arrayJoin(\
                    arrayMap(id -> toFixedString(unhex(id), 16), {message_ids:Array(String)})))"
            )
        )
    }

    /// The tenant, the session and the ids.
    fn params(&self) -> Vec<Param> {
        vec![
            TenantCondition::param(self.tenant),
            Param::new("session_id", ParamValue::Text(self.session.to_string())),
            Param::new(
                "message_ids",
                ParamValue::TextList(self.ids.iter().map(ToString::to_string).collect()),
            ),
        ]
    }
}

/// The messages of `messages`, a subquery of grouped messages ([`grouped_messages_sql`]) in
/// thread order, with their blocks.
fn page_messages_sql(messages: &str) -> String {
    // The page is a scalar that the rows and the content filter both read: ClickHouse inlines
    // a subquery at every place that names it, so naming the page twice groups the messages
    // twice.
    let columns = [
        "message_id",
        "message_turn",
        "message_parent",
        "message_ts",
        "message_role",
        "message_harness",
        "sidechain",
        "injected",
        "api_error",
        "message_llm_call",
        "thread_offset",
        "message_withheld_by",
        "message_withheld_length",
    ];
    let page_columns = columns
        .iter()
        .enumerate()
        .map(|(index, column)| format!("page_row.{} AS {column}", index + 1))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "WITH (SELECT groupArray(({tuple})) FROM {messages}) AS page_rows \
         SELECT lower(hex(message_id)) AS id, lower(hex(message_turn)) AS turn_id, \
            lower(hex(message_parent)) AS parent_id, message_ts AS ts, message_role AS role, \
            message_harness AS harness, ifNull(sidechain, false) AS is_sidechain, \
            injected AS is_injected, ifNull(api_error, false) AS is_api_error, \
            lower(hex(message_llm_call)) AS llm_call_id, thread_offset, content.content_blocks AS blocks, \
            content.content_normalizer_version AS normalizer_version, \
            content.content_hash AS content_hash, \
            message_withheld_by AS withheld_by, message_withheld_length AS withheld_length \
         FROM (SELECT {page_columns} FROM (SELECT arrayJoin(page_rows) AS page_row)) AS message \
         LEFT JOIN (SELECT event_id AS content_id, toNullable(argMax(blocks, {MESSAGE_CONTENT_PICK})) AS content_blocks, \
            toNullable(max({MESSAGE_CONTENT_PICK}).1) AS content_normalizer_version, \
            toNullable(max({MESSAGE_CONTENT_PICK}).2) AS content_hash \
            FROM core_content_messages \
            WHERE {TENANT_PARAM_SQL} AND session_id = {SESSION_SQL} \
                AND event_id IN (SELECT arrayJoin(page_rows).1) \
            GROUP BY content_id) AS content ON content.content_id = message.message_id \
         ORDER BY thread_offset, message_ts, message_id",
        tuple = columns.join(", "),
    )
}

/// The tool results the transcript lines of `messages`, a subquery of grouped messages
/// ([`grouped_messages_sql`]), wrote, by tool call.
fn page_results_sql(messages: &str) -> String {
    format!(
        "SELECT id, picked.1 AS result, picked.2.1 AS normalizer_version, \
            picked.2.2 AS content_hash \
         FROM (SELECT lower(hex(event_id)) AS id, \
            argMax((result, {TOOL_RESULT_PICK}), {TOOL_RESULT_PICK}) AS picked \
            FROM core_content_tool_results \
            WHERE {TENANT_PARAM_SQL} AND session_id = {SESSION_SQL} \
                AND raw_ref IN (SELECT arrayJoin(message_refs) FROM {messages}) \
            GROUP BY event_id) \
         ORDER BY id"
    )
}

/// One row per message in the bound session. `row_condition` filters the messages left
/// after [`session_messages_sql`] hides duplicate OTel prompts.
fn grouped_messages_sql(row_condition: &str) -> String {
    let messages = session_messages_sql(SESSION_SQL);
    format!(
        "(SELECT event_id AS message_id, any(turn_id) AS message_turn, \
            any(parent_event_id) AS message_parent, min(ts) AS message_ts, \
            any(role) AS message_role, toString(any({HARNESS_SQL})) AS message_harness, \
            any(claude_code_is_sidechain) AS sidechain, \
            any(is_injected) AS injected, any(claude_code_is_api_error) AS api_error, \
            any(llm_call_id) AS message_llm_call, \
            ifNull(min(source_offset), {NO_THREAD_OFFSET}) AS thread_offset, \
            any(withheld_by) AS message_withheld_by, \
            any(withheld_length) AS message_withheld_length, \
            groupUniqArray(raw_ref) AS message_refs \
         FROM ({messages}) WHERE {row_condition} GROUP BY message_id)"
    )
}

/// A stored tool call of a session, by the id its harness gave it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCallIdRow {
    /// The harness's id, such as Claude Code's `tool_use` id.
    pub native_id: NativeId,
    /// The tool call.
    pub id: EventId,
}

/// Every tool call of `tenant`'s session `session`, by native id, for joining its transcript's
/// tool blocks to them.
pub fn tool_call_ids(tenant: TenantId, session: SessionId) -> CompiledQuery<ToolCallIdRow> {
    CompiledQuery::new(
        format!(
            "SELECT tool_native_id AS native_id, lower(hex(tool_call)) AS id \
             FROM (SELECT native_id AS tool_native_id, any(event_id) AS tool_call FROM core_tool_call \
                WHERE {TENANT_PARAM_SQL} AND session_id = {SESSION_SQL} \
                GROUP BY tool_native_id) \
             ORDER BY native_id"
        ),
        vec![
            TenantCondition::param(tenant),
            Param::new("session_id", ParamValue::Text(session.to_string())),
        ],
    )
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn cursor(offset: u64, at: &str, id: u128) -> ThreadCursor {
        ThreadCursor {
            offset,
            at: at.parse().expect("a time"),
            id: format!("{id:032x}").parse().expect("32 hex digits"),
        }
    }

    #[test]
    fn a_cursor_round_trips_as_a_token_sorting_in_thread_order_and_a_foreign_one_is_refused() {
        let last = cursor(u64::MAX, "2026-11-01T01:02:03.000000004Z", 7);
        let token = last.to_string();
        assert_eq!(token.parse(), Ok(last));
        // Thread order: by offset, then instant (one before 1970 included), then id.
        let ordered = [
            cursor(1, "1969-12-31T23:59:59Z", u128::MAX),
            cursor(1, "2026-11-01T00:00:00Z", 1),
            cursor(1, "2026-11-01T00:00:00Z", 2),
            cursor(1, "2026-11-01T00:00:00.000000001Z", 0),
            cursor(2, "2026-01-01T00:00:00Z", 0),
            last,
        ];
        for pair in ordered.windows(2) {
            assert!(pair[0] < pair[1], "{pair:?}");
            assert!(pair[0].to_string() < pair[1].to_string(), "{pair:?}");
            assert_eq!(pair[0].to_string().parse(), Ok(pair[0]));
        }
        for foreign in [
            "",
            "7",
            &token.to_uppercase(),
            &format!("+{}", &token[1..]),
            &token[1..],
        ] {
            assert_eq!(
                foreign.parse::<ThreadCursor>(),
                Err(ParseThreadCursorError),
                "{foreign}"
            );
        }
    }

    #[test]
    fn a_cursor_before_a_message_reads_it_and_each_one_at_its_offset_and_instant() {
        let first = cursor(1, "2026-11-01T00:00:00Z", 2);
        let before = first.before();
        // The greatest place one nanosecond earlier: a message there or earlier is left out, and
        // each one at the first's offset and instant is read.
        assert_eq!(
            before,
            cursor(1, "2026-10-31T23:59:59.999999999Z", u128::MAX)
        );
        assert!(cursor(1, "2026-10-31T23:59:59.999999999Z", u128::MAX - 1) < before);
        assert!(before < cursor(1, "2026-11-01T00:00:00Z", 0));
    }

    proptest! {
        #[test]
        fn parsing_any_page_token_never_panics(token in ".*") {
            let _ = token.parse::<ThreadCursor>();
        }
    }

    fn call(n: u32) -> EventId {
        format!("{n:032x}").parse().expect("32 hex digits")
    }

    /// The tools of a page whose session's call `toolu_1` is call 7, with the page's `results`.
    fn tools(results: &[(u32, &str)]) -> PageTools {
        PageTools {
            calls: BTreeMap::from([("toolu_1".parse().expect("a native id"), call(7))]),
            results: results
                .iter()
                .map(|&(n, result)| {
                    let row = ToolResultRow {
                        id: call(n),
                        result: result.to_owned(),
                        normalizer_version: n,
                        content_hash: u64::from(n) << 32,
                    };
                    (row.id, row)
                })
                .collect(),
        }
    }

    #[test]
    fn each_harness_block_reads_as_its_shared_form() {
        let blocks = r#"[
            {"type": "text", "text": "hi"},
            {"type": "output_text", "text": "codex"},
            {"type": "thinking", "thinking": "hmm", "signature": "x"},
            {"type": "redacted_thinking", "data": "x"},
            {"type": "summary_text", "text": "plan"},
            {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "ls"}},
            {"type": "tool_result", "tool_use_id": "toolu_1", "is_error": true,
             "content": [{"type": "text", "text": "a"}, {"type": "image"}, {"type": "text", "text": "b"}]},
            {"type": "tool_result", "tool_use_id": "toolu_9", "content": "plain"},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png"}},
            {"type": "input_image", "image_url": "data:image/jpeg;base64,AAAA"},
            {"type": "text", "text": 7},
            {"type": "server_tool_use", "id": "s"}
        ]"#;
        assert_eq!(
            content_blocks(blocks, &tools(&[])),
            [
                ContentBlock::Text("hi".to_owned()),
                ContentBlock::Text("codex".to_owned()),
                ContentBlock::Thinking(Some("hmm".to_owned())),
                ContentBlock::Thinking(None),
                ContentBlock::Thinking(Some("plan".to_owned())),
                ContentBlock::ToolUse {
                    tool_call_id: Some(call(7)),
                    name: "Bash".to_owned(),
                    input: r#"{"command":"ls"}"#.to_owned(),
                },
                ContentBlock::ToolResult {
                    tool_call_id: Some(call(7)),
                    content: ToolResultContent::Inline("a\nb".to_owned()),
                    is_error: true,
                },
                ContentBlock::ToolResult {
                    tool_call_id: None,
                    content: ToolResultContent::Inline("plain".to_owned()),
                    is_error: false,
                },
                ContentBlock::Image(Some("image/png".to_owned())),
                ContentBlock::Image(Some("image/jpeg".to_owned())),
                // A known type in a shape it doesn't take, and an unknown type, keep their JSON.
                ContentBlock::Other {
                    block_type: "text".to_owned(),
                    raw: r#"{"text":7,"type":"text"}"#.to_owned(),
                },
                ContentBlock::Other {
                    block_type: "server_tool_use".to_owned(),
                    raw: r#"{"id":"s","type":"server_tool_use"}"#.to_owned(),
                },
            ]
        );
    }

    #[test]
    fn a_stored_result_block_reads_its_content_from_its_result_row() {
        let tools = tools(&[
            (7, "[{\"type\":\"text\",\"text\":\"a\"}]"),
            (
                8,
                r#"[{"type":"text","text":"a"},{"type":"text","text":"b"}]"#,
            ),
            (10, ""),
        ]);
        let blocks = serde_json::json!([
            { "type": "tool_result", "tool_use_id": "toolu_1", STORED_RESULT: { "text": call(7) } },
            { "type": "tool_result", "tool_use_id": "toolu_2", STORED_RESULT: { "json": call(8) },
              "is_error": true },
            { "type": "tool_result", "tool_use_id": "toolu_3", STORED_RESULT: { "text": call(10) } },
            { "type": "tool_result", "tool_use_id": "toolu_4", STORED_RESULT: { "text": call(9) } },
            { "type": "tool_result", "tool_use_id": "toolu_5", STORED_RESULT: { "json": call(9) } },
            { "type": "tool_result", "tool_use_id": "toolu_6", STORED_RESULT: "x" },
        ]);
        let result = |tool_call_id, text: Option<&str>, row, is_error| ContentBlock::ToolResult {
            tool_call_id,
            // Each block reads its own row's revision, and names the row while it isn't stored.
            content: match text {
                Some(text) => ToolResultContent::Stored {
                    row_id: call(row),
                    text: text.to_owned(),
                    revision: PickedRevision {
                        normalizer_version: row,
                        content_hash: u64::from(row) << 32,
                    },
                },
                None => ToolResultContent::Unstored { row_id: call(row) },
            },
            is_error,
        };
        assert_eq!(
            content_blocks(&blocks.to_string(), &tools),
            [
                // A text result keeps its text, even text that reads as JSON.
                result(
                    Some(call(7)),
                    Some("[{\"type\":\"text\",\"text\":\"a\"}]"),
                    7,
                    false
                ),
                result(None, Some("a\nb"), 8, true),
                result(None, Some(""), 10, false),
                // Its result row isn't stored yet, which an empty result can't be taken for.
                result(None, None, 9, false),
                result(None, None, 9, false),
                ContentBlock::Other {
                    block_type: "tool_result".to_owned(),
                    raw: r#"{"scry_result":"x","tool_use_id":"toolu_6","type":"tool_result"}"#
                        .to_owned(),
                },
            ]
        );
    }

    #[test]
    fn content_that_is_no_array_of_blocks_is_kept_whole() {
        let none = PageTools::default();
        assert_eq!(
            content_blocks("not json", &none),
            [ContentBlock::Other {
                block_type: String::new(),
                raw: "not json".to_owned(),
            }]
        );
        assert_eq!(
            content_blocks(r#"{"type":"text","text":"x"}"#, &none),
            [ContentBlock::Other {
                block_type: "text".to_owned(),
                raw: r#"{"text":"x","type":"text"}"#.to_owned(),
            }]
        );
    }

    #[test]
    fn withheld_content_names_the_setting_and_no_blocks() {
        let row = MessageRow {
            id: call(1),
            turn_id: None,
            parent_id: None,
            ts: DateTime::UNIX_EPOCH,
            role: MessageRole::User,
            harness: HarnessKind::Codex,
            is_sidechain: false,
            is_injected: None,
            is_api_error: false,
            llm_call_id: None,
            thread_offset: 0,
            blocks: Some(r#"[{"type":"input_text","text":"x"}]"#.to_owned()),
            normalizer_version: Some(2),
            content_hash: Some(u64::MAX),
            withheld_by: Some("log_user_prompt".to_owned()),
            withheld_length: Some(12),
        };
        let none = PageTools::default();
        assert_eq!(
            MessageContent::new(row.clone(), &none),
            MessageContent::Withheld {
                harness: HarnessKind::Codex,
                setting: "log_user_prompt".to_owned(),
                length: Some(12),
            }
        );
        let sent = MessageRow {
            withheld_by: None,
            withheld_length: None,
            ..row
        };
        assert_eq!(
            MessageContent::new(sent.clone(), &none),
            MessageContent::Blocks {
                blocks: vec![ContentBlock::Text("x".to_owned())],
                revision: PickedRevision {
                    normalizer_version: 2,
                    content_hash: u64::MAX,
                },
            }
        );
        // A message no content row holds has no blocks and no revision.
        let unread = MessageRow {
            blocks: None,
            normalizer_version: None,
            content_hash: None,
            ..sent
        };
        assert_eq!(MessageContent::new(unread, &none), MessageContent::Unstored);
    }

    proptest::proptest! {
        // It reads stored harness JSON: blocks, never a panic.
        #[test]
        fn the_block_parser_never_panics(text in proptest::prelude::any::<String>()) {
            let _ = content_blocks(&text, &PageTools::default());
        }

        // Arbitrary values in each read field of a block still give blocks.
        #[test]
        fn a_block_of_any_field_values_never_panics(
            block_type in "text|thinking|redacted_thinking|tool_use|tool_result|image|input_image|.*",
            field in proptest::prelude::any::<String>(),
        ) {
            let block = serde_json::json!([{
                "type": block_type, "text": field, "thinking": field, "id": field, "name": field,
                "tool_use_id": field, "content": field, "image_url": field,
                STORED_RESULT: { "text": field },
            }]);
            let _ = content_blocks(&block.to_string(), &PageTools::default());
        }
    }
}
