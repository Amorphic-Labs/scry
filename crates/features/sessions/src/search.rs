//! Message search on the content text index.

use chrono::{DateTime, Utc};
use scry_query::{
    CompiledQuery, Param, ParamValue, TenantCondition, TimeRange, shown_message_sql,
    tenant_and_range_sql, ts_in_range_sql,
};
use scry_schema::{EventId, MessageRole, SessionId};
use serde::Deserialize;

use crate::cursor::Cursor;
use crate::facts::SESSION_SQL;

/// One message whose text holds every word searched for.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HitRow {
    /// The session it belongs to.
    pub session_id: SessionId,
    /// The message.
    pub message_id: EventId,
    /// When it was written.
    pub ts: DateTime<Utc>,
    /// Who wrote it; null when its message row hasn't arrived.
    pub role: Option<MessageRole>,
    /// Whether the harness wrote it into the conversation, rather than a person or the model;
    /// null when the harness records no such marker or its message row hasn't arrived.
    pub is_injected: Option<bool>,
    /// Up to 240 characters of its text around the first word searched for.
    pub snippet: String,
}

/// One page of the reading tenant's shown messages written in `range` whose text holds every
/// token of `text`, newest first, starting after `after`.
///
/// A token matches in any case of any script, as the index's tokenizer splits the text. With
/// `session`, only that session's messages.
pub fn search_messages(
    range: TimeRange,
    text: &str,
    session: Option<SessionId>,
    after: Option<Cursor>,
    limit: u32,
) -> CompiledQuery<HitRow> {
    // An OTel prompt's text is searched only while its message is shown, so a prompt its
    // transcript or rollout also holds is found once.
    let shown = shown_message_sql(TenantCondition::Setting, &ts_in_range_sql());
    // The snippet starts 80 characters before the first token, so the match sits near its
    // start whatever the text's length. The text index covers `lowerUTF8(text)`, so the
    // search compares that very expression and the index serves it.
    let tenant_and_range = tenant_and_range_sql();
    let sql = format!(
        "SELECT lower(hex(hit.session_id)) AS session_id, lower(hex(hit.event_id)) AS message_id, \
            hit.ts AS ts, message.role AS role, message.is_injected AS is_injected, \
            substringUTF8(hit.text, greatest(1, toInt64(positionCaseInsensitiveUTF8(hit.text, \
                tokens({{text:String}}, 'splitByNonAlpha')[1])) - 80), 240) AS snippet \
         FROM (SELECT session_id, event_id, ts, text FROM core_content_messages \
            WHERE {tenant_and_range} AND hasAllTokens(lowerUTF8(text), lowerUTF8({{text:String}})) \
            AND {shown} \
            AND (NOT {{has_session:Bool}} OR session_id = {SESSION_SQL}) \
            AND (NOT {{has_after:Bool}} OR (ts, event_id) < \
                (fromUnixTimestamp64Nano({{after_ts:Int64}}, 'UTC'), \
                 toFixedString(unhex({{after_id:String}}), 16))) \
            ORDER BY ts DESC, event_id DESC LIMIT {{limit:UInt32}}) AS hit \
         LEFT JOIN (SELECT event_id AS message_id, toNullable(any(role)) AS role, \
            any(is_injected) AS is_injected FROM core_message \
            WHERE {tenant_and_range} GROUP BY message_id) AS message \
            ON message.message_id = hit.event_id \
         ORDER BY ts DESC, message_id DESC"
    );
    CompiledQuery::over(
        range,
        sql,
        vec![
            Param::new("text", ParamValue::Text(text.to_owned())),
            Param::new("has_session", ParamValue::Bool(session.is_some())),
            Param::new(
                "session_id",
                ParamValue::Text(session.map_or_default(|session| session.to_string())),
            ),
            Param::new("has_after", ParamValue::Bool(after.is_some())),
            Param::new(
                "after_ts",
                ParamValue::Instant(after.map_or(range.end(), |cursor| cursor.at)),
            ),
            Param::new(
                "after_id",
                ParamValue::Text(after.map_or_default(|cursor| cursor.id.to_string())),
            ),
            Param::new("limit", ParamValue::UInt32(limit)),
        ],
    )
}
