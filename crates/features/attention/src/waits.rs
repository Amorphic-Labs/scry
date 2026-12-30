//! The inbox's waits: the sessions waiting on a person now, read from core rows, and the facts that
//! label the sessions the inbox names.

use chrono::{DateTime, TimeDelta, Utc};
use scry_query::{
    CompiledQuery, HARNESS_SQL, InvalidTimeRangeError, Param, ParamValue, TENANT_PARAM_SQL,
    TenantCondition, TimeRange, links_from_scalar_sql, links_scalar_sql, session_titles_sql,
    ts_in_range_sql, wait_ends_sql, wait_links_sql,
};
use scry_schema::{
    EventId, HarnessKind, InboxFingerprint, InboxItem, InboxProducer, SESSION_FACT_TABLE,
    SessionId, SubjectKind, SubjectRef, TenantId, ToolKind, TurnId, WaitKind,
};
use serde::Deserialize;

/// A wait that may still hold a person's prompt: one started in the range with no end.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenWaitRow {
    /// The wait's `event_id`.
    pub wait_id: EventId,
    /// The session waiting.
    pub session_id: SessionId,
    /// The turn it waits in; null when its harness keys it on the session alone (Codex).
    pub turn_id: Option<TurnId>,
    /// The harness that wrote it.
    pub harness: HarnessKind,
    /// What the person is waited on for.
    pub kind: WaitKind,
    /// When the wait started.
    pub started_at: DateTime<Utc>,
    /// The tool call it waits for, by the name tool semantics gives it; null when unpaired.
    pub tool: Option<String>,
    /// That call's kind; null when unpaired.
    pub tool_kind: Option<ToolKind>,
    /// That call's MCP server; null for a call to no MCP server.
    pub mcp_server: Option<String>,
}

impl OpenWaitRow {
    /// The wait as an inbox item: about its tool, then its session, and always urgent.
    pub fn to_inbox_item(&self) -> InboxItem {
        let tool = self.tool.as_deref().and_then(|tool| {
            SubjectRef::new(SubjectKind::Tool, &format!("{}/{tool}", self.harness)).ok()
        });
        let title = match (self.kind, self.tool.as_deref()) {
            (WaitKind::Permission, Some(tool)) => format!("{tool} waits for permission"),
            (WaitKind::Permission, None) => "A permission prompt waits".to_owned(),
            (WaitKind::UserInput, _) => "A question waits for an answer".to_owned(),
        };
        InboxItem {
            id: self.wait_id.into(),
            fingerprint: InboxFingerprint::new(
                InboxProducer::AttentionWait,
                self.wait_id.to_string(),
            )
            .expect("an event id is never empty"),
            other_subjects: tool.into_iter().collect(),
            session_id: Some(self.session_id),
            title: title.into(),
            is_urgent: true,
            opened_at: self.started_at,
            resolved_at: None,
        }
    }
}

/// The `WITH` clause's scalar holding the current links of the units the waits sit in
/// ([`wait_links_sql`]).
const WAIT_LINKS: &str = "wait_link_rows";

/// How long a wait with no end stays open: a backstop for a session killed at its prompt, whose
/// wait no later call answers.
const OPEN_WAIT_HOURS: i64 = 24;

/// The sessions with a wait in the query's range, as a subquery of session ids.
fn waited_sessions_sql() -> String {
    format!(
        "(SELECT session_id FROM core_wait WHERE {TENANT_PARAM_SQL} AND {})",
        ts_in_range_sql()
    )
}

/// The current links [`open_waits`] holds in its scalar: those of the units the waits in the
/// query's range sit in ([`wait_links_sql`]), of the bound tenant, over the range's settings.
pub fn open_wait_links_sql() -> String {
    wait_links_sql(&waited_sessions_sql())
}

/// The waits of `tenant` that started in the 24 hours before `now` and still wait on a person,
/// oldest first; an error when `now` is past the instants a range can hold.
///
/// A wait is open while no end reaches it, by its id or an `end_of` link, and no model call of
/// its turn (of its session, for a wait keyed on the session) started after it: a permission
/// prompt blocks its turn, so a later call means it was answered though its end didn't link
/// (a Claude Code wait among parallel calls stays unpaired). A sibling tool call's hook can fire
/// after a parallel wait starts, so only model calls count.
pub fn open_waits(
    tenant: TenantId,
    now: DateTime<Utc>,
) -> Result<CompiledQuery<OpenWaitRow>, InvalidTimeRangeError> {
    let range = TimeRange::new(now - TimeDelta::hours(OPEN_WAIT_HOURS), now)?;
    let in_range = ts_in_range_sql();
    let sessions = waited_sessions_sql();
    // The tool-link join and the wait ends both name the wait links, so they are a scalar, read
    // once.
    let wait_links = links_from_scalar_sql(WAIT_LINKS);
    let ends = wait_ends_sql(
        &format!("FROM core_wait_end WHERE {TENANT_PARAM_SQL} AND session_id IN {sessions}"),
        &wait_links,
        &["end_time"],
    );
    // Each `LEFT JOIN` that finds nothing reads its type's default, so a missing call reads the
    // epoch, before every wait, and a missing tool name reads ''.
    let sql = format!(
        "WITH {links} SELECT lower(hex(wait.event_id)) AS wait_id, lower(hex(wait.session_id)) AS session_id, \
            lower(hex(wait.turn_id)) AS turn_id, {HARNESS_SQL} AS harness, wait.kind AS kind, \
            wait.start_time AS started_at, nullIf(call.name, '') AS tool, \
            nullIf(call.kind, '') AS tool_kind, call.server AS mcp_server \
         FROM (SELECT event_id, session_id, turn_id, stream, kind, start_time, parent_event_id \
            FROM core_wait WHERE {TENANT_PARAM_SQL} AND {in_range}) AS wait \
         LEFT JOIN (SELECT child_event_id, any(parent_event_id) AS parent_event_id \
            FROM ({wait_links}) WHERE kind = 'parent_tool_call' GROUP BY child_event_id) AS tool_link \
            ON tool_link.child_event_id = wait.event_id \
         LEFT JOIN (SELECT event_id, any(name) AS name, any(kind) AS kind, any(server) AS server \
            FROM core_tool_call WHERE {TENANT_PARAM_SQL} AND session_id IN {sessions} \
            GROUP BY event_id) AS call \
            ON call.event_id = ifNull(wait.parent_event_id, tool_link.parent_event_id) \
         LEFT JOIN (SELECT session_id AS called_session, turn_id AS called_turn, \
                max(start_time) AS turn_called_at \
            FROM core_llm_call WHERE {TENANT_PARAM_SQL} AND session_id IN {sessions} \
                AND {in_range} AND turn_id IS NOT NULL \
            GROUP BY called_session, called_turn) AS turn_calls \
            ON turn_calls.called_session = wait.session_id \
            AND turn_calls.called_turn = wait.turn_id \
         LEFT JOIN (SELECT session_id AS called_session, max(start_time) AS session_called_at \
            FROM core_llm_call WHERE {TENANT_PARAM_SQL} AND session_id IN {sessions} \
                AND {in_range} \
            GROUP BY called_session) AS session_calls \
            ON session_calls.called_session = wait.session_id \
         WHERE wait.event_id NOT IN (SELECT ended_id FROM ({ends})) \
            AND if(wait.turn_id IS NULL, session_calls.session_called_at, \
                turn_calls.turn_called_at) <= wait.start_time \
         ORDER BY started_at, wait_id",
        links = links_scalar_sql(&open_wait_links_sql(), WAIT_LINKS),
    );
    Ok(CompiledQuery::over(
        range,
        sql,
        vec![TenantCondition::param(tenant)],
    ))
}

/// What labels a session the inbox names.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InboxSessionRow {
    /// The session.
    pub id: SessionId,
    /// The harness that ran it.
    pub harness: HarnessKind,
    /// Its title, by the one title rule; null when it has none.
    pub title: Option<String>,
    /// Its working folder; null when unknown.
    pub cwd: Option<String>,
    /// Its git branch at the start; null when unknown.
    pub git_branch: Option<String>,
}

/// The labels of `tenant`'s sessions `sessions`, one row each, by id; a session with neither a row
/// of its own nor stored facts has none.
pub fn inbox_sessions(tenant: TenantId, sessions: &[SessionId]) -> CompiledQuery<InboxSessionRow> {
    let ids = "(SELECT toFixedString(unhex(arrayJoin({session_ids:Array(String)})), 16))";
    // A session can wait before its facts are stored, and only its facts label one with no row of
    // its own or a folder that row doesn't state, so both are read. The title comes from the title
    // rule, not the facts, so a new one shows at once.
    let sql = format!(
        "SELECT lower(hex(session.event_id)) AS id, session.harness AS harness, \
            named.ranked_title AS title, session.cwd AS cwd, session.git_branch AS git_branch \
         FROM (SELECT event_id, any(harness) AS harness, any(cwd) AS cwd, \
                any(git_branch) AS git_branch \
            FROM (SELECT event_id, toString(harness) AS harness, cwd, git_branch \
                FROM core_session WHERE {TENANT_PARAM_SQL} AND event_id IN {ids} \
                UNION ALL SELECT session_id, harness, cwd, git_branch \
                FROM {SESSION_FACT_TABLE} FINAL \
                WHERE {TENANT_PARAM_SQL} AND session_id IN {ids}) \
            GROUP BY event_id) AS session \
         LEFT JOIN {titles} AS named ON named.titled_session_id = session.event_id \
         ORDER BY id",
        titles = session_titles_sql(TenantCondition::Bound, &format!("session_id IN {ids}")),
    );
    CompiledQuery::new(
        sql,
        vec![
            TenantCondition::param(tenant),
            Param::new(
                "session_ids",
                ParamValue::TextList(sessions.iter().map(SessionId::to_string).collect()),
            ),
        ],
    )
}
