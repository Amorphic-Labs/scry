//! The shared SQL over a session's messages, which every transcript reader reads them from.

use crate::metric::{TENANT_PARAM_SQL, TenantCondition};

const TRANSCRIPT_USER: &str = "role = 'user' AND NOT endsWith(stream, '.otel')";
const MESSAGE_COLUMNS: &str = "tenant_id, event_id, ts, host, stream, raw_ref, attributes, \
    session_id, turn_id, native_id, parent_event_id, role, is_injected, claude_code_is_sidechain, \
    claude_code_is_api_error, claude_code_agent_id, source_offset, llm_call_id, \
    withheld_by, withheld_length";

/// The key a read picks one of a message's `core_content_messages` rows by.
///
/// A replay leaves an old row beside the new one until its swap ends, so the newest normalizer
/// version wins, ties broken by the blocks. The transcript and the reveal both pick by it, so the
/// secret a reveal serves is the one the shown blocks' placeholder names.
pub const MESSAGE_CONTENT_PICK: &str = "(normalizer_version, cityHash64(blocks))";

/// [`MESSAGE_CONTENT_PICK`] for a tool call's `core_content_tool_results` rows.
pub const TOOL_RESULT_PICK: &str = "(normalizer_version, cityHash64(result))";

/// The input row shared by exact tool-content reads and their secret reveals.
pub const TOOL_INPUT_PICK: &str = "(normalizer_version, cityHash64(arguments))";

/// [`MESSAGE_CONTENT_PICK`] for a Claude Code request replay part's
/// `core_content_claude_code_request_parts` rows.
pub const REQUEST_PART_PICK: &str = "(normalizer_version, cityHash64(body))";

/// [`MESSAGE_CONTENT_PICK`] for a Claude Code request attempt's `core_content_claude_code_requests`
/// rows, whose `params` and `cache_control` share one `secrets` column, so the pick hashes both.
pub const REQUEST_SETTINGS_PICK: &str = "(normalizer_version, cityHash64(params, cache_control))";

/// The revision of a selected content row, the value of the key it was picked by.
///
/// That key is [`MESSAGE_CONTENT_PICK`], [`TOOL_RESULT_PICK`], [`TOOL_INPUT_PICK`],
/// [`REQUEST_PART_PICK`] or [`REQUEST_SETTINGS_PICK`]. A guarded reveal must still select a row
/// of this same revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PickedRevision {
    /// The normalizer that wrote the content.
    pub normalizer_version: u32,
    /// The pick key's hash of the content.
    pub content_hash: u64,
}

/// Every shown message of the tenant `tenant_condition` keeps whose own row meets `row_condition`,
/// as a subquery for a reader's `FROM`.
///
/// A reader names it as `FROM ({messages_sql(tenant_condition, row_condition)}) AS message`, so no
/// reader decides another way which of a session's messages to show. `row_condition` is a SQL
/// condition on `core_message`'s `event_id`, `ts` and `session_id`, such as
/// [`ts_in_range_sql`](crate::ts_in_range_sql) or
/// `session_id = toFixedString(unhex({session:String}), 16)`, and bounds the read. The messages
/// are each `core_message` row a transcript or rollout wrote, and each one an OTel prompt event
/// wrote only when its session has no user message from a transcript or rollout: both write a
/// prompt under ids of their own, so once a session's transcript or rollout user messages land
/// its OTel prompts stop showing. An OTel prompt has a null `turn_id`, unless Claude Code named
/// its turn, so a reader places it by `ts`.
///
/// A session's transcript or rollout user message is looked up by the session wherever its row
/// falls, so one that fails `row_condition` still hides the session's OTel prompts.
///
/// Its columns are `core_message`'s `tenant_id`, `event_id`, `ts`, `host`, `stream`, `raw_ref`,
/// `attributes`, `session_id`, `turn_id`, `native_id`, `parent_event_id`, `role`, `is_injected`,
/// `claude_code_is_sidechain`, `claude_code_is_api_error`, `claude_code_agent_id`,
/// `source_offset`, `llm_call_id`, `withheld_by` and `withheld_length`. A message's text is its
/// `core_content_messages` row of the same `event_id`; a withheld prompt has none, and names in
/// `withheld_by` the harness setting that would send it and in `withheld_length` its length in the
/// harness's own unit (Codex counts Unicode scalar values, Claude Code UTF-16 code units). A
/// prompt with no text, such as a Codex input of only images, skills or mentions
/// (`prompt_length` 0), has no content row either, and null `withheld_by` and `withheld_length`.
pub fn messages_sql(tenant_condition: TenantCondition, row_condition: &str) -> String {
    let shown = shown_message_sql(tenant_condition, row_condition);
    format!(
        "SELECT {MESSAGE_COLUMNS} \
         FROM core_message WHERE {tenant_condition} AND ({row_condition}) AND {shown}"
    )
}

/// [`messages_sql`] for the bound tenant and one `session`, a `FixedString(16)` SQL expression.
///
/// A transcript or rollout user message anywhere in the session hides all its OTel prompts.
pub fn session_messages_sql(session: &str) -> String {
    // Count prompts in the same scan before the reader filters by id or cursor.
    format!(
        "SELECT {MESSAGE_COLUMNS} FROM core_message \
         WHERE {TENANT_PARAM_SQL} AND session_id = {session} \
         QUALIFY NOT endsWith(stream, '.otel') OR countIf({TRANSCRIPT_USER}) OVER () = 0"
    )
}

/// Whether a row of the tenant `tenant_condition` keeps belongs to a message [`messages_sql`]
/// shows.
///
/// The row's `stream` and `session_id` decide it: it isn't an OTel prompt, or its session has
/// no user message from a transcript or rollout. A reader of a message's other rows, such as its
/// `core_content_messages` text, applies it to them with the same `tenant_condition` and
/// `row_condition` it bounds its own read by, so an OTel prompt's text is hidden wherever its
/// message is.
pub fn shown_message_sql(tenant_condition: TenantCondition, row_condition: &str) -> String {
    // OTel arrives on each harness's `<harness>.otel` stream; transcripts and rollouts on others.
    // shortcut: every OTLP surface's stream is named `<owner>.otel` by hand, which no type checks;
    // upgrade the day a surface's stream is named otherwise, for example to a stored source column.
    format!(
        "(NOT endsWith(stream, '.otel') \
          OR session_id NOT IN (SELECT session_id FROM core_message \
             WHERE {tenant_condition} AND {TRANSCRIPT_USER} \
             AND session_id IN (SELECT session_id FROM core_message \
                WHERE {tenant_condition} AND ({row_condition}) \
                AND endsWith(stream, '.otel'))))"
    )
}
