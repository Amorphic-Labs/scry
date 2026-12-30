//! Exact, bounded tool arguments/results for a selected call, with one unique current parent.
use scry_query::{
    CompiledQuery, Param, ParamValue, TENANT_PARAM_SQL, TOOL_INPUT_PICK, TOOL_RESULT_PICK,
    TenantCondition, current_links_sql,
};
use scry_schema::{EventId, SessionId, ShellParseStatus, TenantId, ToolCategory, ToolKind};
use serde::Deserialize;

use crate::facts::SESSION_SQL;

/// The maximum bytes of one displayed input or result; oversized rows transfer no body.
pub const TOOL_CONTENT_MAX_BYTES: u64 = 1024 * 1024;

/// A recorded shell stage, including an unknown program, as the named ClickHouse tuple reads.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolContentStageRow {
    /// The recorded program, absent when parsing could not identify it.
    pub program: Option<String>,
    /// The recorded subcommand, when known.
    pub subcommand: Option<String>,
}

/// One exact call and its independently selected content rows.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolContentRow {
    /// The exact stored call event.
    pub call_id: EventId,
    /// The selected call's recorded name.
    pub name: String,
    /// What executes this call.
    pub tool_kind: ToolKind,
    /// Its recorded semantic category, when available.
    pub category: Option<ToolCategory>,
    /// Whether and how its shell stages were parsed.
    pub parse_status: Option<ShellParseStatus>,
    /// Recorded stages in order, each with nullable program and subcommand.
    pub stages: Vec<ToolContentStageRow>,
    /// Complete masked arguments, absent if missing or oversized.
    pub input: Option<String>,
    /// The stored arguments' byte count, including oversized rows.
    pub input_bytes: Option<u64>,
    /// The normalizer version selected for the arguments.
    pub input_version: Option<u32>,
    /// The arguments' selection hash as an exact decimal string.
    pub input_hash: Option<String>,
    /// Complete masked result, absent if missing or oversized.
    pub result: Option<String>,
    /// The stored result's byte count, including oversized rows.
    pub result_bytes: Option<u64>,
    /// The normalizer version selected for the result.
    pub result_version: Option<u32>,
    /// The result's selection hash as an exact decimal string.
    pub result_hash: Option<String>,
}

const CALL_SQL: &str = "toFixedString(unhex({call_id:String}), 16)";

/// The parent context of one call: its one current `parent_tool_call` parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCallParentRow {
    /// The parent call; null when no current link names one, or when several name different ones.
    pub id: Option<EventId>,
}

/// The current parent of `tenant`'s call `call` in `session`, as one row.
pub fn tool_call_parent(
    tenant: TenantId,
    session: SessionId,
    call: EventId,
) -> CompiledQuery<ToolCallParentRow> {
    // A linker's unit is a session or a turn, and a turn's linker links that turn's rows, so the
    // call's links sit in its session's unit or its own turn's, both read by `unit_idx`.
    let links = current_links_sql(
        TenantCondition::Bound,
        &format!(
            "unit IN (SELECT event_id FROM core_session WHERE {TENANT_PARAM_SQL} AND event_id = {SESSION_SQL} \
             UNION DISTINCT SELECT assumeNotNull(turn_id) FROM core_tool_call \
                WHERE {TENANT_PARAM_SQL} AND session_id = {SESSION_SQL} AND event_id = {CALL_SQL} \
                AND turn_id IS NOT NULL)"
        ),
    );
    CompiledQuery::new(
        format!(
            "SELECT lower(hex(if(length(parents) = 1, parents[1], NULL))) AS id \
             FROM (SELECT groupUniqArray(parent_event_id) AS parents FROM ({links}) \
                WHERE kind = 'parent_tool_call' AND child_event_id = {CALL_SQL})"
        ),
        vec![
            TenantCondition::param(tenant),
            Param::new("session_id", ParamValue::Text(session.to_string())),
            Param::new("call_id", ParamValue::Text(call.to_string())),
        ],
    )
}

/// The call `call` of `tenant`'s `session` and its parent `parent` ([`tool_call_parent`]), at
/// most two rows, each content cell bounded before it crosses the SQL boundary.
pub fn tool_content(
    tenant: TenantId,
    session: SessionId,
    call: EventId,
    parent: Option<EventId>,
) -> CompiledQuery<ToolContentRow> {
    let input = content_sql("core_content_tool_io", "arguments", TOOL_INPUT_PICK);
    let result = content_sql("core_content_tool_results", "result", TOOL_RESULT_PICK);
    let sql = format!(
        "WITH arrayMap(id -> toFixedString(unhex(id), 16), {{call_ids:Array(String)}}) AS calls \
         SELECT lower(hex(call.event_id)) AS call_id, call.facts.1 AS name, \
            call.facts.2 AS tool_kind, call.facts.3 AS category, \
            shell.facts.1 AS parse_status, shell.facts.2 AS stages, \
            input.cell.1 AS input, input.cell.2 AS input_bytes, input.cell.3 AS input_version, \
            input.cell.4 AS input_hash, result.cell.1 AS result, result.cell.2 AS result_bytes, \
            result.cell.3 AS result_version, result.cell.4 AS result_hash \
         FROM (SELECT event_id, argMax((name, kind, category), \
            (normalizer_version, name, kind, category)) AS facts FROM core_tool_call \
            WHERE {TENANT_PARAM_SQL} AND session_id = {SESSION_SQL} AND event_id IN calls \
                AND {SESSION_SQL} IN (SELECT event_id FROM core_session WHERE {TENANT_PARAM_SQL} AND event_id = {SESSION_SQL}) \
            GROUP BY event_id) AS call \
         LEFT JOIN ({input}) AS input ON input.event_id = call.event_id \
         LEFT JOIN ({result}) AS result ON result.event_id = call.event_id \
         LEFT JOIN (SELECT event_id, argMax((toNullable(parse_status), stages), \
            (normalizer_version, parse_status, stages)) AS facts FROM core_tool_call_shell \
            WHERE {TENANT_PARAM_SQL} AND session_id = {SESSION_SQL} AND event_id IN calls \
            GROUP BY event_id) AS shell ON shell.event_id = call.event_id \
         ORDER BY call.event_id LIMIT 2"
    );
    let calls = [Some(call), parent].into_iter().flatten();
    CompiledQuery::new(
        sql,
        vec![
            TenantCondition::param(tenant),
            Param::new("session_id", ParamValue::Text(session.to_string())),
            Param::new(
                "call_ids",
                ParamValue::TextList(calls.map(|call| call.to_string()).collect()),
            ),
        ],
    )
}

/// Wrap nullable projections in a tuple so argMax retains an absent/oversized cell honestly.
fn content_sql(table: &str, column: &str, pick: &str) -> String {
    format!(
        "SELECT event_id, argMax((if(length({column}) <= {TOOL_CONTENT_MAX_BYTES}, \
            toNullable({column}), NULL), toNullable(toUInt64(length({column}))), \
            toNullable(normalizer_version), toNullable(toString(cityHash64({column})))), {pick}) AS cell \
         FROM {table} WHERE {TENANT_PARAM_SQL} AND session_id = {SESSION_SQL} AND event_id IN calls \
         GROUP BY event_id"
    )
}
