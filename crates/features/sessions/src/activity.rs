//! Session intervals and the recorded timings behind the activity charts.

use chrono::{DateTime, Utc};
use scry_query::{
    CompiledQuery, Param, ParamValue, TENANT_PARAM_SQL, TenantCondition, TimeRange,
    current_links_sql, project_params, project_sql, stored_session_steps_sql,
};
use scry_schema::{HarnessKind, SessionId, TenantId};
use serde::Deserialize;

use crate::list::running_sql;
use crate::tree::{SESSION_IDS_SQL, session_ids_param};

/// Each nonempty set restricts the same session. An absent range takes the named sessions in full.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ActivityFilter {
    /// The visible interval, including sessions already underway.
    pub range: Option<TimeRange>,
    /// Session ids, or empty for every session in the range.
    pub ids: Vec<SessionId>,
    /// Harnesses that ran the sessions.
    pub harnesses: Vec<HarnessKind>,
    /// Canonical repository identities, empty text for unknown.
    pub projects: Vec<String>,
    /// Host ids.
    pub hosts: Vec<String>,
    /// Login accounts.
    pub accounts: Vec<String>,
}

/// One stored session, including children and background sessions.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivitySessionRow {
    /// The session's own id.
    pub id: SessionId,
    /// Repository identity as on the session list.
    pub project: Option<String>,
    /// First recorded instant.
    pub start: DateTime<Utc>,
    /// Recorded end or last activity when the harness never reported an end.
    pub stop: DateTime<Utc>,
    /// Whether the list counts this session as running at the request's clock.
    pub is_running: bool,
    /// A session hook was recorded.
    pub has_session_hook: bool,
    /// At least one model telemetry record names this session.
    pub has_telemetry: bool,
}

/// A page in session id order. A session need only overlap the range.
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse binds the query parameters"
)]
pub fn activity_sessions(
    tenant: TenantId,
    filter: &ActivityFilter,
    as_of: DateTime<Utc>,
    after: Option<SessionId>,
    limit: u32,
) -> CompiledQuery<ActivitySessionRow> {
    let mut params = Vec::from(project_params());
    params.extend([
        TenantCondition::param(tenant),
        Param::new("as_of", ParamValue::Instant(as_of)),
        Param::new("limit", ParamValue::UInt32(limit)),
    ]);
    let mut predicates = vec![TENANT_PARAM_SQL];
    if let Some(id) = after {
        predicates.push("session_id > toFixedString(unhex({after:String}), 16)");
        params.push(Param::new("after", ParamValue::Text(id.to_string())));
    }
    if let Some(range) = filter.range {
        predicates.push(
            "start < fromUnixTimestamp64Nano({until:Int64}, 'UTC') AND \
            if(is_running, fromUnixTimestamp64Nano({as_of:Int64}, 'UTC'), stop) > \
            fromUnixTimestamp64Nano({since:Int64}, 'UTC')",
        );
        params.extend([
            Param::new("since", ParamValue::Instant(range.start())),
            Param::new("until", ParamValue::Instant(range.end())),
        ]);
    }
    let selected = format!("session_id IN {SESSION_IDS_SQL}");
    if !filter.ids.is_empty() {
        predicates.push(&selected);
        params.push(session_ids_param(&filter.ids));
    }
    if !filter.harnesses.is_empty() {
        predicates.push("harness IN {harnesses:Array(String)}");
        params.push(Param::new(
            "harnesses",
            ParamValue::TextList(
                filter
                    .harnesses
                    .iter()
                    .map(|h| h.as_str().to_owned())
                    .collect(),
            ),
        ));
    }
    if !filter.projects.is_empty() {
        predicates.push("ifNull(project, '') IN {projects:Array(String)}");
        params.push(Param::new(
            "projects",
            ParamValue::TextList(filter.projects.as_slice().into()),
        ));
    }
    if !filter.accounts.is_empty() {
        predicates.push("hasAny(accounts, {accounts_filter:Array(String)})");
        params.push(Param::new(
            "accounts_filter",
            ParamValue::TextList(filter.accounts.as_slice().into()),
        ));
    }
    let host = format!(
        "(hasAny(identities.host, {{hosts:Array(String)}}) OR session_id IN \
        (SELECT event_id FROM core_session WHERE {TENANT_PARAM_SQL} AND host IN {{hosts:Array(String)}}))"
    );
    if !filter.hosts.is_empty() {
        predicates.push(&host);
        params.push(Param::new(
            "hosts",
            ParamValue::TextList(filter.hosts.as_slice().into()),
        ));
    }
    CompiledQuery::new(
        format!(
            "SELECT lower(hex(session_id)) AS id, {project} AS project, start, \
                coalesce(end, last_activity_at, start) AS stop, {running} AS is_running, \
                toBool(session_id IN (SELECT event_id FROM core_session_hook WHERE {TENANT_PARAM_SQL})) AS has_session_hook, \
                toBool(session_id IN (SELECT session_id FROM core_llm_call_otel WHERE {TENANT_PARAM_SQL})) AS has_telemetry \
             FROM (SELECT *, ifNull(end_status, 'unknown') AS status FROM core_session_fact FINAL) \
             WHERE {conditions} ORDER BY session_id LIMIT {{limit:UInt32}}",
            project = project_sql("git_repository_url"),
            running = running_sql(),
            conditions = predicates.join(" AND "),
        ),
        params,
    )
}

/// The timeline kinds with activity of their own. Turns and compactions are containers.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(try_from = "u8")]
pub enum ActivityStepKind {
    /// A permission or user-input wait.
    Wait,
    /// A model request.
    LlmCall,
    /// A question tool, even one that failed.
    Question,
    /// A subagent call or an explicit wait for one.
    Subagent,
    /// Any other tool.
    ToolCall,
    /// A hook command.
    HookRun,
}

// The reader uses JSON. Send one digit per step instead of repeating the same labels.
impl TryFrom<u8> for ActivityStepKind {
    type Error = &'static str;

    fn try_from(code: u8) -> Result<Self, Self::Error> {
        match code {
            1 => Ok(Self::Wait),
            2 => Ok(Self::LlmCall),
            3 => Ok(Self::Question),
            4 => Ok(Self::Subagent),
            5 => Ok(Self::ToolCall),
            6 => Ok(Self::HookRun),
            _ => Err("unknown activity step kind"),
        }
    }
}

/// One row per session keeps a long range under the reader's row limit.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityStepsRow {
    /// The session these steps belong to.
    pub id: SessionId,
    /// Whether any call has a linked failed attempt.
    pub has_retries: bool,
    /// Earliest step start in Unix milliseconds.
    pub origin_ms: i64,
    /// Millisecond offsets from the origin, timeline kind and error flag.
    pub spans: Vec<(i64, Option<i64>, ActivityStepKind, bool)>,
}

/// A read fetches one extra span to detect overflow without returning partial totals.
pub const STEP_BATCH_MAX: usize = 1_000_000;

/// The newest visible timeline batch of each session, with no per-step content or labels.
pub fn activity_steps(
    page: &CompiledQuery<ActivitySessionRow>,
    limit: u32,
) -> CompiledQuery<ActivityStepsRow> {
    // Resolve the ids in ClickHouse. Rebinding thousands of ids as form fields costs more
    // than reading the page and can exceed the reader's 128 KiB limit per field.
    let sessions = format!(
        "(SELECT toFixedString(unhex(id), 16) FROM ({}) LIMIT {{page_size:UInt32}})",
        page.sql()
    );
    let mut params = page.params().to_vec();
    params.push(Param::new("page_size", ParamValue::UInt32(limit)));
    let steps = stored_session_steps_sql(TenantCondition::Bound, &sessions);
    CompiledQuery::new(
        format!(
            "SELECT lower(hex(session_id)) AS id, \
                toBool(max(ifNull(failed_attempt_count, 0)) > 0) AS has_retries, \
                min(start_ms) AS origin_ms, \
                arrayZip(arrayMap(t -> t - origin_ms, groupArray(start_ms)), \
                    arrayMap(t -> nullIf(t, -9223372036854775808) - origin_ms, \
                        groupArray(ifNull(toUnixTimestamp64Milli(end), -9223372036854775808))), \
                    groupArray(multiIf(kind = 'wait', 1, kind = 'llm_call', 2, kind = 'hook_run', 6, \
                        category = 'question', 3, tool_kind = 'subagent' OR (category = 'agent_message' AND \
                            splitByChar('.', ifNull(name, ''))[-1] IN ('wait', 'wait_agent')), 4, 5)), \
                    groupArray(toBool(status = 'error'))) AS spans \
             FROM (SELECT session_id, kind, status, tool_kind, category, name, toUnixTimestamp64Milli(start) AS start_ms, end, failed_attempt_count \
             FROM {steps} WHERE kind IN ('wait', 'tool_call', 'llm_call', 'hook_run') LIMIT {limit}) \
             GROUP BY session_id ORDER BY session_id",
            limit = STEP_BATCH_MAX + 1,
        ),
        params,
    )
}

/// One session's linked failures, with one interval per retried model call.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetryRow {
    /// The call's session.
    pub id: SessionId,
    /// Earliest failed attempt through the start of the final attempt in Unix milliseconds.
    pub spans: Vec<(i64, i64)>,
}

/// The same attempt links the timeline counts. A count alone cannot time a back-off.
pub fn activity_retries(tenant: TenantId, ids: &[SessionId]) -> CompiledQuery<RetryRow> {
    let links = current_links_sql(
        TenantCondition::Bound,
        &format!("unit IN {SESSION_IDS_SQL}"),
    );
    let steps = stored_session_steps_sql(TenantCondition::Bound, SESSION_IDS_SQL);
    let requests = format!(
        "(SELECT event_id, ts FROM core_claude_code_api_request \
        WHERE {TENANT_PARAM_SQL} AND session_id IN {SESSION_IDS_SQL})"
    );
    CompiledQuery::new(
        format!(
            "SELECT lower(hex(owner)) AS id, groupArray((start_ms, end_ms)) AS spans FROM ( \
             SELECT call.session_id AS owner, toUnixTimestamp64Milli(min(failed.ts)) AS start_ms, \
                toUnixTimestamp64Milli(own.ts) AS end_ms \
             FROM (SELECT event_id, session_id, claude_code_api_request_id FROM core_llm_call \
                WHERE {TENANT_PARAM_SQL} AND session_id IN {SESSION_IDS_SQL} \
                AND event_id IN (SELECT event_id FROM {steps} WHERE failed_attempt_count > 0)) AS call \
             INNER JOIN (SELECT child_event_id, parent_event_id FROM ({links}) WHERE kind = 'attempt_of') AS link \
                ON link.parent_event_id = call.event_id \
             INNER JOIN {requests} AS failed ON failed.event_id = link.child_event_id \
             INNER JOIN {requests} AS own ON own.event_id = call.claude_code_api_request_id \
             GROUP BY call.session_id, call.event_id, own.ts) GROUP BY owner ORDER BY owner"
        ),
        vec![TenantCondition::param(tenant), session_ids_param(ids)],
    )
}
