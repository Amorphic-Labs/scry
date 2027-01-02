//! Finding a session by what a person or an agent calls it.

use scry_query::{CompiledQuery, Param, ParamValue, TENANT_PARAM_SQL, TenantCondition};
use scry_schema::{SESSION_FACT_TABLE, SessionId, TenantId};
use serde::Deserialize;

/// A session [`named_sessions`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportSessionRow {
    /// The session.
    pub id: SessionId,
}

/// The stored sessions of `tenant` whose id starts with `text`: scry's own id, in any case, or the
/// one its harness gave it, such as Claude Code's `--resume` id. At most `limit`, by id, each once.
pub fn named_sessions(tenant: TenantId, text: &str, limit: u32) -> CompiledQuery<ExportSessionRow> {
    // Only ids are read, so a scan of every session's costs less than an index would save.
    let sql = format!(
        "SELECT lower(hex(named)) AS id FROM (\
            SELECT session_id AS named FROM {SESSION_FACT_TABLE} FINAL \
            WHERE {TENANT_PARAM_SQL} AND (startsWith(lower(hex(session_id)), lower({{text:String}})) \
                OR session_id IN (SELECT event_id FROM core_session \
                    WHERE {TENANT_PARAM_SQL} AND startsWith(native_id, {{text:String}})))) \
         ORDER BY id LIMIT {{limit:UInt32}}"
    );
    CompiledQuery::new(
        sql,
        vec![
            TenantCondition::param(tenant),
            Param::new("text", ParamValue::Text(text.to_owned())),
            Param::new("limit", ParamValue::UInt32(limit)),
        ],
    )
}
