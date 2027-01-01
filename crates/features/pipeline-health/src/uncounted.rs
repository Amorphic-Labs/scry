//! The records no total counts, each with where it is and why.

use chrono::{DateTime, Utc};
use scry_query::{
    CompiledQuery, HARNESS_SQL, Param, ParamValue, TENANT_SQL, TimeRange, tenant_and_range_sql,
};
use scry_schema::{EventId, HarnessKind, SESSION_FACT_TABLE, SessionId, UncountedReason};
use serde::Deserialize;

/// The record kinds that hold a reply's tokens: Claude Code's answer and its `api_request` event,
/// and Codex's usage record and running total.
const REPLY_KINDS: [&str; 4] = [
    "assistant",
    "api_request",
    "token_usage_record",
    "event_msg/token_count",
];

/// One record no total counts.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UncountedRecord {
    /// The record's row, as 32 lowercase hex digits.
    pub id: String,
    /// When it was written, or when the agent read one that states no time.
    pub at: DateTime<Utc>,
    /// The harness that wrote it.
    pub harness: HarnessKind,
    /// Its session; `None` when it names none that can be read.
    pub session_id: Option<SessionId>,
    /// Its kind; `None` when it can't be read.
    pub record_kind: Option<String>,
    /// Why it isn't counted.
    pub reason: UncountedReason,
    /// Whether it is a reply, or too damaged to tell, so that a total of tokens or cost is missing
    /// it.
    pub may_be_reply: bool,
    /// The file it is a line of; `None` for a record of no file.
    pub file: Option<String>,
    /// The line's number, from 1; `None` for a line an older agent sent, which counted none.
    pub line: Option<u64>,
    /// The line's byte offset in the file.
    pub source_offset: Option<u64>,
    /// How many records the read matched, past the ones it lists.
    pub record_count: u64,
    /// How many replies they may be: the records of one reply count once.
    pub reply_count: u64,
    /// Replies of the requested session alone, or all replies without a session filter.
    pub own_reply_count: u64,
}

/// The records of `range` no total counts, newest first and at most `limit`, of every session or of
/// the tree `session` roots, its own included.
pub fn uncounted_records(
    range: TimeRange,
    session: Option<SessionId>,
    after: Option<(DateTime<Utc>, EventId)>,
    limit: u32,
) -> CompiledQuery<UncountedRecord> {
    const OWN: &str = "record.session_id = toFixedString(unhex({session:String}), 16)";
    const AFTER: &str =
        "QUALIFY (at, id) < (fromUnixTimestamp64Nano({after_ns:Int64}, 'UTC'), {after_id:String})";
    let in_tree = if session.is_some() {
        format!(
            " AND record.session_id IN ( \
                SELECT toFixedString(unhex({{session:String}}), 16) UNION ALL \
                SELECT session_id FROM {SESSION_FACT_TABLE} FINAL \
                WHERE {TENANT_SQL} AND root_session_id = toFixedString(unhex({{session:String}}), 16))"
        )
    } else {
        String::new()
    };
    let reply_kinds = REPLY_KINDS.map(|kind| format!("'{kind}'")).join(", ");
    // A line scry doesn't know is no reply: a harness writes those as kinds scry reads.
    let may_be_reply = format!(
        "reason != '{}' AND (record_kind IS NULL OR record_kind IN ({reply_kinds}))",
        UncountedReason::UnknownKind.as_str()
    );
    let own = if session.is_some() { OWN } else { "1" };
    // Apply the cursor after the windows so each page reports the same totals. The id breaks
    // ties between lines read together, even when a newer line arrives between pages.
    let cursor = if after.is_some() { AFTER } else { "" };
    let sql = format!(
        "SELECT lower(hex(event_id)) AS id, ts AS at, toString({HARNESS_SQL}) AS harness, \
            if(session_id IS NULL, NULL, lower(hex(assumeNotNull(session_id)))) AS session_id, \
            record_kind, reason, toBool({may_be_reply}) AS may_be_reply, file, line, source_offset, \
            count() OVER () AS record_count, \
            uniqExactIf(ifNull(llm_call_id, event_id), {may_be_reply}) OVER () AS reply_count, \
            uniqExactIf(ifNull(llm_call_id, event_id), {may_be_reply} AND {own}) OVER () AS own_reply_count \
         FROM core_uncounted_record AS record WHERE {tenant_and_range}{in_tree} \
         {cursor} ORDER BY at DESC, id DESC \
         LIMIT {{limit:UInt32}}",
        tenant_and_range = tenant_and_range_sql(),
    );
    let session = session.map(|id| Param::new("session", ParamValue::Text(id.to_string())));
    let cursor = after.into_iter().flat_map(|(at, id)| {
        [
            Param::new("after_ns", ParamValue::Instant(at)),
            Param::new("after_id", ParamValue::Text(id.to_string())),
        ]
    });
    let params = session
        .into_iter()
        .chain(cursor)
        .chain([Param::new("limit", ParamValue::UInt32(limit))])
        .collect();
    CompiledQuery::over(range, sql, params)
}
