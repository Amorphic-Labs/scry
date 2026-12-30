//! How a wait reaches its end, which every reader of waits takes from the same rows: an end
//! stored under the wait's own id, or under an id of its own joined to the wait by its current
//! `end_of` link.

use scry_schema::{CLAUDE_CODE_WAIT_LINKER, CODEX_WAIT_LINKER};

use crate::link_health::current_links_sql;
use crate::metric::{TENANT_PARAM_SQL, TenantCondition};

/// The current links of the units the sessions' waits sit in.
///
/// A wait end stored under its own id reaches its wait only through an `end_of` link, which
/// Claude Code writes in the wait's turn and Codex in its session. `sessions` is a subquery of
/// session ids; the tenant is the bound `tenant_id`.
pub fn wait_links_sql(sessions: &str) -> String {
    current_links_sql(
        TenantCondition::Bound,
        &format!(
            "linker IN ('{CLAUDE_CODE_WAIT_LINKER}', '{CODEX_WAIT_LINKER}') \
             AND (unit IN {sessions} OR unit IN (SELECT assumeNotNull(turn_id) FROM core_wait \
             WHERE {TENANT_PARAM_SQL} AND session_id IN {sessions} \
             AND turn_id IS NOT NULL))"
        ),
    )
}

/// The end rows of the sessions' waits, each keyed `ended_id` by the wait it ends, with its
/// `columns`: `wait_ends` reads the end rows, as `FROM` and `WHERE`, and `wait_links` are the
/// waits' links ([`wait_links_sql`]).
pub fn wait_ends_sql(wait_ends: &str, wait_links: &str, columns: &[&str]) -> String {
    let own = columns.join(", ");
    let linked = columns
        .iter()
        .map(|column| format!("wait_end.{column}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "SELECT event_id AS ended_id, {own} {wait_ends} \
         UNION ALL SELECT assumeNotNull(link.parent_event_id), {linked} \
         FROM ({wait_links}) AS link \
         INNER JOIN (SELECT event_id, {own} {wait_ends}) AS wait_end \
            ON wait_end.event_id = link.child_event_id \
         WHERE link.kind = 'end_of'"
    )
}
