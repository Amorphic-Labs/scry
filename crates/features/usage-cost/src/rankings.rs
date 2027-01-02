//! Only the names and lifetime facts on the selected page come from storage.

use scry_query::{CompiledQuery, Param, ParamValue, TENANT_SQL};
use scry_schema::SESSION_FACT_TABLE;

/// Display fields for a ranked session. Missing facts never drop its usage.
#[derive(serde::Deserialize)]
pub struct RankedFacts {
    /// The session, as 32 lowercase hex digits.
    #[serde(rename = "id")]
    pub session_id: String,
    /// Latest title, when known.
    pub title: Option<String>,
    /// Working directory, when known.
    pub cwd: Option<String>,
    /// Lifetime turns.
    pub turn_count: u64,
    /// Lifetime compactions.
    pub compaction_count: u64,
    /// Largest prompt over the session's lifetime.
    pub context_peak_tokens: Option<u64>,
    /// Window of the model that received that prompt.
    pub context_window_tokens: Option<u64>,
}

/// The latest facts for just the ranked page, in arbitrary order.
pub fn ranked_facts(sessions: Box<[String]>) -> CompiledQuery<RankedFacts> {
    CompiledQuery::new(
        format!(
            "SELECT lower(hex(session_id)) AS id, title, cwd, turn_count, compaction_count, \
            context_peak_tokens, context_window_tokens FROM {SESSION_FACT_TABLE} FINAL \
            WHERE {TENANT_SQL} AND session_id IN \
            (SELECT unhex(arrayJoin({{sessions:Array(String)}})))"
        ),
        vec![Param::new("sessions", ParamValue::TextList(sessions))],
    )
}
