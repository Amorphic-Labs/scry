//! The shared SQL over model calls that more than one metric or rollup reads.
//!
//! So no reader repeats a formula: [`calls_sql`] is the one place among scry-query's SQL where
//! calls are counted, [`attributed_calls`] the one place a call's speed, tier, account and starter
//! are read, [`call_lines_insert_sql`] the one place its lines and billing kind are computed, which
//! the link loop stores per session, and [`stored_call_lines_sql`] and [`priced_call_lines_sql`]
//! the one place a stored line's person and estimated cost are read. The records views copy them:
//! core's `llm_calls` and `llm_usage_lines` (`scry-store`'s `20270101084347_call_sources.sql`) the stored
//! lines' read, person and prices, and usage-cost's `llm_call_idle_gaps` and `reported_costs` the
//! counting rule. A change to any of them goes into a migration that replaces those views too. [`calls_without_otel_facet_sql`] alone reads `core_llm_call` rather than
//! [`calls_sql`]: it asks which calls a transcript or rollout recorded lack a facet, and a call
//! counted from its facet has one. `scry-feature-changes`' `changes` reads both call tables for
//! each value's first use, and copies [`calls_sql`]'s rule that leaves out a Claude Code facet of a
//! stored call; a change to that rule changes it too.

mod unlisted;

use scry_schema::{
    CALL_LINE_COLUMNS, CALL_LINE_TABLE, CLAUDE_CODE_RETRY_LINKER,
    CLAUDE_CODE_UNKEYED_CALL_ATTRIBUTE, CODEX_SPAN_LINKER, CODEX_TIER_LINKER, CoreTable,
    IdentityKind, SessionId, USAGE_SOURCE_ATTRIBUTE, UsageSource,
};

use crate::link_health::current_links_sql;
use crate::metric::{TENANT_SQL, TenantCondition, tenant_and_range_sql, ts_in_range_sql};
use crate::price_catalog::{MODEL_SPELLING, TokenBucket};
use unlisted::{totals_sql, unlisted_lines_sql};

/// The harness that wrote a row: its stream's owner, the label before the first dot.
// shortcut: a dotted harness kind (`acme.agent`) reads as its first label (`acme`); upgrade with
// `ExtId::writes` the day such a kind exists, for example to a `harness` column. The `errors`
// view's `harness` column copies this rule (`20261228105809_records_views.sql` in `scry-store`),
// and an applied migration can't change, so the upgrade also adds a migration that replaces the
// view.
pub const HARNESS_SQL: &str = "splitByChar('.', stream)[1]";

/// The key a Codex OTel facet shares with its session's rollout calls: no OTel event names the
/// `response_id` that keys a rollout call, so they match by session and requested model. A null
/// model is compared as '' because `NOT IN` never matches a null.
const CODEX_CALL_KEY_SQL: &str = "session_id, ifNull(requested_model, '')";

/// Every counted model call of the tenant `tenant_condition` keeps whose own row meets
/// `row_condition`, as a subquery for a reader's `FROM`.
///
/// A reader names it as `FROM ({calls_sql(tenant_condition, row_condition)}) AS call`, so no
/// reader counts calls another way. `row_condition` is a SQL condition on the `event_id`, `ts` and
/// `session_id` both call tables hold, such as [`ts_in_range_sql`], and bounds each table's read.
/// The calls are each `core_llm_call` row and two kinds of `core_llm_call_otel` facet, whose check
/// buckets are that call's tokens:
/// - a Claude Code facet with no call of its `event_id`, a side request the transcript doesn't
///   record; both are keyed on the request id, so a facet whose call landed never counts. A
///   response a cloud provider or a gateway sent without one leaves the two with keys of their own
///   ([`CLAUDE_CODE_UNKEYED_CALL_ATTRIBUTE`]), so such a facet counts only while its session has no
///   transcript call at all;
/// - a Codex facet unless its session has a rollout call of the same requested model: no OTel
///   event names the `response_id` that keys a rollout call, so once the session's rollout calls
///   of a model land its facets of that model stop counting, while its side models' still count.
///
/// A facet's call is looked up by key wherever its row falls, so a call whose row fails
/// `row_condition` still stops its facet counting.
///
/// Its columns are `core_llm_call`'s `tenant_id`, `event_id`, `ts`, `host`, `stream`,
/// `session_id`, `root_session_id`, `turn_id`, `start_time`, `end_time`,
/// `claude_code_api_request_id`, `requested_model`, `served_model`, `reasoning_effort`, the five
/// buckets, `output_reasoning`, `service_tier`, `claude_code_inference_geo`, `speed` and
/// `requested_speed`, `cache_write_unspecified`, `usage_source`, a [`UsageSource`], and
/// `source_offset`; a facet has no `root_session_id`, `start_time`, `end_time`,
/// `claude_code_api_request_id`, `served_model`, `claude_code_inference_geo`, `speed` or
/// `source_offset`.
pub fn calls_sql(tenant_condition: TenantCondition, row_condition: &str) -> String {
    let facets = format!("core_llm_call_otel WHERE {tenant_condition} AND ({row_condition})");
    let is_unkeyed = format!("mapContains(attributes, '{CLAUDE_CODE_UNKEYED_CALL_ATTRIBUTE}')");
    let recorded = UsageSource::Recorded.as_str();
    format!(
        "SELECT tenant_id, event_id, ts, host, stream, session_id, root_session_id, turn_id, \
            start_time, end_time, claude_code_api_request_id, requested_model, served_model, \
            reasoning_effort, input_uncached, cache_read, cache_write_5m, cache_write_1h, output, \
            output_reasoning, service_tier, claude_code_inference_geo, speed, requested_speed, \
            toUInt64OrNull(attributes['grok-build.cache_creation_tokens']) AS cache_write_unspecified, \
            ifNull(nullIf(attributes['{USAGE_SOURCE_ATTRIBUTE}'], ''), '{recorded}') AS usage_source, \
            source_offset \
         FROM core_llm_call WHERE {tenant_condition} AND ({row_condition}) \
         UNION ALL \
         SELECT tenant_id, event_id, ts, host, stream, session_id, NULL, turn_id, NULL, NULL, NULL, \
            requested_model, NULL, reasoning_effort, check_input_uncached, check_cache_read, \
            check_cache_write_5m, check_cache_write_1h, check_output, output_reasoning, service_tier, \
            NULL, NULL, requested_speed, NULL, '{recorded}', NULL \
         FROM {facets} \
           AND ((startsWith(stream, 'claude-code.') \
                 AND event_id NOT IN (SELECT event_id FROM core_llm_call \
                    WHERE {tenant_condition} AND startsWith(stream, 'claude-code.') \
                    AND event_id IN (SELECT event_id FROM {facets})) \
                 AND NOT ({is_unkeyed} AND session_id IN (SELECT session_id FROM core_llm_call \
                    WHERE {tenant_condition} AND startsWith(stream, 'claude-code.') \
                    AND session_id IN (SELECT session_id FROM {facets} AND {is_unkeyed})))) \
             OR (startsWith(stream, 'codex.') \
                 AND ({CODEX_CALL_KEY_SQL}) NOT IN (SELECT {CODEX_CALL_KEY_SQL} FROM core_llm_call \
                    WHERE {tenant_condition} AND startsWith(stream, 'codex.') \
                    AND session_id IN (SELECT session_id FROM {facets}))))"
    )
}

/// The `event_id`s of every row of either call table that [`calls_sql`] reads its calls from, of
/// the tenant `tenant_condition` keeps, whose own row meets `row_condition`, as a subquery: a
/// superset of the calls' ids without `calls_sql`'s facet checks, for the OTel facets' lookup,
/// whose rows can name another session than their call's.
fn call_ids_sql(tenant_condition: TenantCondition, row_condition: &str) -> String {
    // ClickHouse inlines a subquery at every place that names it, so reading `calls_sql` here
    // would run its facet checks again.
    format!(
        "(SELECT event_id FROM core_llm_call WHERE {tenant_condition} AND ({row_condition}) \
         UNION ALL \
         SELECT event_id FROM core_llm_call_otel WHERE {tenant_condition} AND ({row_condition}))"
    )
}

/// Whether a model other than the one asked for served a call, as 1 or 0.
///
/// One did when the call's served model differs from its own requested model (a server-side
/// fallback), or a Claude Code model fallback line before it covers it and names its served model.
/// A turn-scoped line covers its own session's turn; a session-scoped one covers its own session
/// and, when that session is a root, the subagent sessions under it. A `/model` switch writes no
/// line, so a call is never compared with the session's model.
pub fn served_by_another_model_sql(call: &str) -> String {
    // shortcut: the subquery reads every call of the sessions that hold a fallback line; upgrade
    // to a stored mark from the linking stage if fallbacks stop being rare.
    format!(
        "(ifNull({call}.served_model != {call}.requested_model, 0) \
         OR ({call}.tenant_id, {call}.event_id) IN ( \
            SELECT covered.tenant_id, covered.event_id \
            FROM core_llm_call AS covered \
            INNER JOIN core_claude_code_model_fallback AS line \
                ON line.tenant_id = covered.tenant_id \
                AND line.fallback_model = covered.served_model \
            WHERE line.ts <= covered.ts \
              AND ((line.session_id = covered.session_id \
                    AND (line.scope = 'session' OR line.turn_id = covered.turn_id)) \
                OR (line.scope = 'session' AND line.session_id = covered.root_session_id))))"
    )
}

/// A request identifies the prompt slot but not its rewind generation. Resolve
/// the same replacement for timeline steps, costs and starter attribution.
pub(crate) fn rewind_join_sql(tenant: TenantCondition, sessions: &str) -> String {
    format!(
        "ASOF LEFT JOIN (SELECT session_id AS rewound_session, \
            attributes['grok-build.turn_slot'] AS slot, start_time AS replaced_at, \
            toNullable(argMax(event_id, (toUInt64OrZero(attributes['grok-build.offset']), event_id))) AS replacement \
         FROM core_turn WHERE {tenant} AND session_id IN {sessions} \
            AND stream = 'grok-build.updates' AND notEmpty(attributes['grok-build.turn_slot']) \
         GROUP BY rewound_session, slot, replaced_at) AS rewind \
         ON call.session_id = rewind.rewound_session \
            AND lower(hex(ifNull(call.turn_id, toFixedString('', 16)))) = rewind.slot \
            AND ifNull(call.start_time, call.ts) >= rewind.replaced_at"
    )
}

/// The turn of `call` after [`rewind_join_sql`].
pub(crate) const EFFECTIVE_TURN_SQL: &str = "coalesce(rewind.replacement, call.turn_id)";

/// The model calls of [`calls_sql`] of the sessions `sessions` names, of the tenant
/// `tenant_condition` keeps, each with what it is attributed to, with the current links of those
/// sessions read from `links`.
///
/// Columns, one row per call: `tenant_id`, `event_id`, `ts`, `session_id`, `turn_id` (nullable),
/// `host`, `stream`; then each a `String`, `''` when unknown: `harness`, `model` (the served,
/// else the requested), `requested_model`, `speed` and `service_tier` (Codex's from its `tier_of`
/// facet when linked, else its row's; Claude Code's served speed, else the speed requested on its
/// attempt or on the OTel call itself), `region` (Claude Code's `inference_geo`), and the
/// identities a person is read from: `account` (the call's OTel facet's, a facet call's own; a
/// Codex rollout call's through `tier_of`; a Claude Code call's on no login, its OTel `user.id`),
/// `account_kind` (an [`AccountKind`], `''` with no account), `user_email` and `scry_person` (the
/// `scry.person` its OTel record's sender named); `started_by` (its turn's); `turn_start`, its
/// turn's start, else its own `ts`; the call's six token buckets as stored; its OTel or Antigravity
/// facet's `facet_duration_ms` and `ttft_ms` (nullable), a Codex rollout call's TTFT through
/// `tier_of`; `has_own_attempt`, whether its row names its own Claude Code attempt; and its
/// `usage_source`.
///
/// A row whose `usage_source` isn't a call's ([`UsageSource::is_call`]) is the remainder of a running
/// total that a Codex rollout's normalizer wrote.
fn attributed_calls(tenant_condition: TenantCondition, sessions: &str, links: &str) -> String {
    let calls_where = format!("session_id IN {sessions}");
    let (login, install) = (AccountKind::Login.as_str(), AccountKind::Install.as_str());
    let joined = format!(
        "SELECT call.tenant_id AS tenant_id, call.event_id AS event_id, call.ts AS ts, \
            call.session_id AS session_id, {EFFECTIVE_TURN_SQL} AS turn_id, call.host AS host, \
            call.stream AS stream, toString({HARNESS_SQL}) AS harness, \
            {EFFECTIVE_MODEL_SQL} AS model, \
            toString(ifNull(call.requested_model, '')) AS requested_model, \
            toString(ifNull(if(otel.is_tier_facet, otel.requested_speed, \
                coalesce(call.speed, attempt.requested_speed, call.requested_speed)), '')) AS speed, \
            toString(ifNull(if(otel.is_tier_facet, otel.service_tier, call.service_tier), '')) \
                AS service_tier, \
            toString(ifNull(call.claude_code_inference_geo, '')) AS region, \
            // A Claude Code record names an organization whenever a claude.ai login sent it, so
            // one with a user id and neither an organization nor an account ran on an API key or
            // a cloud provider. A facet the OTel normalizer wrote before its version 8 names no
            // user id, so it keeps its old kind.
            multiIf(otel.account IS NOT NULL, '{login}', \
                harness = 'claude-code' AND otel.claude_code_user_id IS NOT NULL \
                    AND otel.claude_code_organization_id IS NULL, '{install}', '') \
                AS account_kind, \
            toString(ifNull( \
                if(account_kind = '{install}', otel.claude_code_user_id, otel.account), '')) \
                AS account, \
            toString(ifNull(otel.user_email, '')) AS user_email, \
            toString(ifNull(otel.person, '')) AS scry_person, \
            toString(ifNull(turn.started_by, '')) AS started_by, \
            // An unmatched join fills a non-null column with its default, here the epoch.
            if(ifNull(toUnixTimestamp64Nano(turn.start_time), 0) > 0, turn.start_time, call.ts) \
                AS turn_start, \
            call.input_uncached AS input_uncached, call.cache_read AS cache_read, \
            call.cache_write_5m AS cache_write_5m, call.cache_write_1h AS cache_write_1h, \
            call.cache_write_unspecified AS cache_write_unspecified, \
            call.output AS output, coalesce(otel.duration_ms, generation.duration_ms) AS facet_duration_ms, \
            coalesce(otel.ttft_ms, generation.ttft_ms) AS ttft_ms, \
            call.claude_code_api_request_id IS NOT NULL AS has_own_attempt, \
            call.usage_source AS usage_source \
         FROM calls AS call {rewind} \
         {generation} \
         LEFT JOIN otel ON otel.call_id = call.event_id \
         LEFT JOIN attempt ON attempt.attempt_id = call.claude_code_api_request_id \
         LEFT JOIN turn ON turn.turn_id = {EFFECTIVE_TURN_SQL}",
        rewind = rewind_join_sql(tenant_condition, sessions),
        generation = generation_join_sql(tenant_condition, sessions),
    );
    format!(
        "(WITH calls AS ({calls}), {facets} {joined})",
        calls = calls_sql(tenant_condition, &calls_where),
        facets = facets_sql(tenant_condition, sessions, links),
    )
}

/// The model used for pricing and context comparisons, empty if neither source names it.
pub(crate) const EFFECTIVE_MODEL_SQL: &str =
    "toString(coalesce(call.served_model, generation.response_model, call.requested_model, ''))";

/// Matches a planner to its transcript at the transcript's whole-second precision.
/// A later read can fill a missing field. Two starts within that second are ambiguous.
pub(crate) fn generation_join_sql(tenant: TenantCondition, sessions: &str) -> String {
    format!(
        "LEFT JOIN (SELECT llm_call_id AS generation_call, toStartOfSecond(start_time) AS generation_second, \
            toNullable(min(start_time)) AS generation_start, toNullable(max(end_time)) AS generation_end, \
            argMax(response_model, (raw_ref.block, raw_ref.offset, event_id)) AS response_model, \
            argMax(ttft_ms, (raw_ref.block, raw_ref.offset, event_id)) AS ttft_ms, \
            toNullable(toUInt64(intDiv(toUnixTimestamp64Nano(max(end_time)) - \
                toUnixTimestamp64Nano(min(start_time)), 1000000))) AS duration_ms \
         FROM core_antigravity_generation WHERE {tenant} AND session_id IN {sessions} \
         GROUP BY llm_call_id, generation_second HAVING min(start_time) = max(start_time)) AS generation \
         ON generation.generation_call = call.event_id AND generation.generation_second = toStartOfSecond(call.ts)"
    )
}

/// A scalar subquery of the map from each host to the name its agent last reported (`core_host`).
///
/// It holds the tenant `tenant_condition` keeps; a host that reported no name isn't a key, so it
/// reads `''`. A tenant's hosts are few, so one map serves every row of a read.
pub fn host_names_sql(tenant_condition: TenantCondition) -> String {
    format!(
        "(SELECT mapFromArrays(groupArray(host), groupArray(name)) \
         FROM (SELECT host, argMax(name, ts) AS name FROM core_host \
            WHERE {tenant_condition} GROUP BY host))"
    )
}

/// A `LEFT JOIN` that adds `host_person_id`, the id of the person the host of `row` maps to, or
/// null.
///
/// A record that isn't a model call names no account, so its host's person is its person. `row` is
/// the alias of a table with `host`, and `tenant_condition` keeps its tenant.
pub fn host_person_join_sql(tenant_condition: TenantCondition, row: &str) -> String {
    identity_person_join_sql(
        tenant_condition,
        IdentityKind::Host,
        &format!("toString({row}.host)"),
    )
}

/// The columns that say whose record a row is, as [`person_sql`] reads them.
#[derive(Clone, Copy, Debug)]
pub struct PersonColumns<'a> {
    /// The `scry.person` the record's sender named, or `None` for records that carry none.
    pub scry_person: Option<&'a str>,
    /// The record's account.
    pub account: &'a str,
    /// The record's email.
    pub email: &'a str,
    /// The alias of the table whose `host` the record came from.
    pub host_row: &'a str,
}

/// Whose record a row is, as SQL: the joins that name each identity's person, and the person's
/// id they give.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersonSql {
    /// The `LEFT JOIN`s, to follow the row's table.
    pub joins: String,
    /// The person's id (a nullable UUID): the person of the `scry.person` the record names, else,
    /// unless its account is shared, its account's person, else its email's, else its host's.
    pub person_id: String,
}

/// Whose record a row with `columns` is, among the people of the tenant `tenant_condition` keeps.
pub fn person_sql(tenant_condition: TenantCondition, columns: PersonColumns<'_>) -> PersonSql {
    let PersonColumns {
        scry_person,
        account,
        email,
        host_row,
    } = columns;
    let (scry_person_join, scry_person_id) = scry_person.map_or_else(Default::default, |on| {
        (
            format!(
                "{} ",
                identity_person_join_sql(tenant_condition, IdentityKind::ScryPerson, on)
            ),
            "scry_person_person_id, ",
        )
    });
    // An account is shared only when settings mark it: a record's person never depends on the
    // query's range. An account whose calls come from the hosts of two persons isn't taken as
    // shared. A shared account's email is its login's, so it names no one either.
    PersonSql {
        joins: format!(
            "{scry_person_join}{} {} {}",
            identity_person_join_sql(tenant_condition, IdentityKind::Account, account),
            identity_person_join_sql(tenant_condition, IdentityKind::Email, email),
            host_person_join_sql(tenant_condition, host_row),
        ),
        person_id: format!(
            "coalesce({scry_person_id}if(is_shared_account, NULL, \
                coalesce(account_person_id, email_person_id)), host_person_id)"
        ),
    }
}

/// A `LEFT JOIN` that adds the person a `kind` identity names, and whether it is shared.
///
/// It adds `{kind}_person_id`, the id of the person the identity `on` names among the people of
/// the tenant `tenant_condition` keeps, or null, and `is_shared_{kind}`, whether it is marked
/// shared.
fn identity_person_join_sql(
    tenant_condition: TenantCondition,
    kind: IdentityKind,
    on: &str,
) -> String {
    // A join on `core_people`, never a dictionary: the readers' row policy binds a table, while a
    // dictionary lookup takes any tenant's key.
    format!(
        "LEFT JOIN (SELECT identity AS {kind}_identity, person_id AS {kind}_person_id, \
            is_shared AS is_shared_{kind} \
         FROM core_people WHERE {tenant_condition} AND identity_kind = '{kind}') \
         AS {kind}_people ON {kind}_people.{kind}_identity = {on}"
    )
}

/// The sessions the `sessions` parameter binds, as an array of ids for an `IN`.
///
/// They are the sessions a consumer's `INSERT … SELECT` stores, whether a settle pass's or the
/// startup bulk's: the one definition of them every consumer shares. `scry-store`'s
/// `store_sessions` sets the parameter, to [`sessions_param`]'s text.
// Not a subquery of hex ids: a rule repeats it up to 65 times, and ClickHouse plans each subquery.
pub const SESSIONS_PARAM_SQL: &str = "{sessions:Array(FixedString(16))}";

/// The text that binds `sessions` to [`SESSIONS_PARAM_SQL`]'s parameter, each id's bytes escaped
/// as ClickHouse reads a quoted string, since they needn't be text.
pub fn sessions_param(sessions: &[SessionId]) -> String {
    let ids: Vec<String> = sessions
        .iter()
        .map(|session| format!("'{}'", session.as_bytes().escape_ascii()))
        .collect();
    format!("[{}]", ids.join(","))
}

/// The link queue's consumer that stores call lines: with [`CALL_LINES_VERSION`], it keys the
/// consumer's batches in `core_link` and `core_llm_call_line`.
pub const CALL_LINES_CONSUMER: &str = "core.call_lines";

/// The version of [`call_lines_insert_sql`]'s rule. A change to the rule, or to anything it
/// reads, bumps it, which stores every session again.
pub const CALL_LINES_VERSION: u32 = 12;

/// The `ts` of each row of the bound tenant's `sessions` in the two call tables, as a subquery:
/// every call [`calls_sql`] counts is a row of one of them.
fn call_rows_sql(sessions: &str) -> String {
    let condition = format!("{} AND session_id IN {sessions}", TenantCondition::Bound);
    format!(
        "(SELECT ts FROM core_llm_call WHERE {condition} \
         UNION ALL SELECT ts FROM core_llm_call_otel WHERE {condition})"
    )
}

/// A query with one row when the bound tenant's `sessions` have a model call or a line their
/// deletion kept, and none otherwise, when [`call_lines_insert_sql`] would store nothing.
pub fn has_calls_sql(sessions: &str) -> String {
    format!(
        "SELECT 1 FROM ({} UNION ALL SELECT ts FROM {CALL_LINE_TABLE} WHERE {} AND session_id IN {sessions} AND is_kept) LIMIT 1",
        call_rows_sql(sessions),
        TenantCondition::Bound
    )
}

/// The core tables whose rows change a session's call lines, as [`call_lines_insert_sql`] reads
/// them, and the session's end fact, which settles it at once.
///
/// The main query also reads `core_link`, whose batches queue their session themselves, and
/// the lines of the batch before. The server also queues tool results for the separate lookup
/// of missing subagents before the main query runs.
pub const CALL_LINES_READS: [CoreTable; 14] = [
    CoreTable::Session,
    CoreTable::SessionEnd,
    CoreTable::SessionMetric,
    CoreTable::SessionBilling,
    CoreTable::Turn,
    CoreTable::LlmCall,
    CoreTable::LlmCallOtel,
    CoreTable::AntigravityGeneration,
    CoreTable::ClaudeCodeLlmCallEnd,
    CoreTable::ClaudeCodeLlmCallIteration,
    CoreTable::ClaudeCodeApiRequest,
    CoreTable::CodexLlmCallSpan,
    CoreTable::QuotaSample,
    CoreTable::UncountedRecord,
];

/// The `INSERT` that stores, as one batch, the lines of every call of the sessions `sessions`
/// names.
///
/// The tenant is the one the `tenant_id` parameter binds, and the batch the `linker_version` and
/// `generation` parameters name. Every call of those sessions is stored, whenever it was made.
///
/// `sessions` is the right side of an `IN`: a subquery or a tuple of session ids, such as
/// `(toFixedString(unhex({session:String}), 16))`.
///
/// A line is a call's own usage, or, when the call has Claude Code iteration rows, one line per
/// iteration, so tokens count each iteration at its own model and nothing counts the call's
/// top-level usage beside them. Every line carries its call's facts: what it is attributed to (its
/// speed, tier, region, identities and turn), its `billing_kind`, its `line_count`, its own five
/// buckets as `call_*` beside the line's, and its latency facts: `duration_ms`, its OTel facet's,
/// else its Codex `codex.sampling` span's through `span_of`, null when the span ends before it
/// starts; `ttft_ms`, its facet's, else its Codex `response.completed` facet's through `tier_of`;
/// and `attempts`, 1 plus its `attempt_of` children for a call whose row names its own attempt,
/// else null. A line's output, and the call's, is its row's, else its Claude Code end fact's. Its
/// `source` says where its tokens come from, a [`UsageSource`]: the remainder of a running total
/// stands as a line of its own, whose `call_prompt_tokens` is 0, since no one prompt held them.
///
/// A session someone deleted or that expired can keep its lines without a call row
/// ([`kept_call_lines_insert_sql`]). Each batch carries them on, but those whose call's row is back.
/// Until it is, a kept line also stands for the call wherever an OTel facet of it counts as one, as
/// a Claude Code subagent's does in the session that ran it. No call's row is ever a remainder's, and
/// a total still holds what a deletion took from its tree, so a tree a deletion reached keeps the
/// remainders it has and gets no new one ([`totals_sql`]).
pub fn call_lines_insert_sql(sessions: &str) -> String {
    lines_insert_sql(sessions, false)
}

/// [`call_lines_insert_sql`] for a session about to be deleted whose usage stays: it marks every
/// line as kept.
pub fn kept_call_lines_insert_sql(sessions: &str) -> String {
    lines_insert_sql(sessions, true)
}

fn lines_insert_sql(sessions: &str, is_kept: bool) -> String {
    let tenant_condition = TenantCondition::Bound;
    let columns = CALL_LINE_COLUMNS
        .iter()
        .map(|column| column.name)
        .collect::<Vec<_>>()
        .join(", ");
    let carried_columns = CALL_LINE_COLUMNS
        .iter()
        .map(|column| match column.name {
            "linker_version" => "{linker_version:UInt32} AS linker_version".to_owned(),
            "generation" => "{generation:UInt64} AS generation".to_owned(),
            "is_kept" => format!("carried.is_kept OR {is_kept} AS is_kept"),
            name => name.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(", ");
    let calls_where = format!("{tenant_condition} AND session_id IN {sessions}");
    // Every read goes by the sessions, which lead each table's key or name its rows, so a
    // session's rewrite reads its own rows, but four: the turns are also read from its calls' root
    // sessions (`facets_sql`); the OTel facets and end facts are looked up by its calls' ids (a
    // Codex call's tier facet by its `tier_of` link), since either can name another session;
    // `codex.span`'s links go by its Codex calls' turns; and the quota samples that decide a
    // call's billing kind are read around the calls' own first and last instants: every call
    // `calls_sql` counts is a row of one of the two call tables, so their rows' instants bound the
    // calls without its filters.
    let instants = call_rows_sql(sessions);
    let calls_start = format!("(SELECT min(ts) FROM {instants})");
    let calls_end = format!("(SELECT max(ts) FROM {instants})");
    // The rule reads only `tier_of`, `span_of` and `attempt_of` edges, which Codex's `codex.tier`
    // and `codex.span` and Claude Code's `claude-code.retry` linkers alone write, so the reads take
    // those linkers' rows by `core_link`'s key rather than every linker's: the session linkers' by
    // the sessions, the turn linker's by its Codex calls' turns. Only Codex calls' turns are looked
    // up: each turn reads the key granule it would sit in, even with no batch there, so a Claude
    // Code session's 80 turns would read 640,000 rows of `core_link` at every read of the links.
    let session_links = format!(
        "({})",
        current_links_sql(
            tenant_condition,
            &format!(
                "linker IN ('{CODEX_TIER_LINKER}', '{CLAUDE_CODE_RETRY_LINKER}') \
                 AND unit IN {sessions}"
            )
        )
    );
    let turn_links = format!(
        "({})",
        current_links_sql(
            tenant_condition,
            &format!(
                "linker = '{CODEX_SPAN_LINKER}' AND unit IN (SELECT assumeNotNull(turn_id) \
                    FROM core_llm_call WHERE {calls_where} AND startsWith(stream, 'codex.') \
                    AND turn_id IS NOT NULL)"
            )
        )
    );
    // The calls a kept line stands for, a facet's among these sessions whose call has no row in
    // them. A facet lies within a request's length of its call, which bounds the read to the calls'
    // own months.
    let kept_calls = format!(
        "kept AS (SELECT llm_call_id AS call_id FROM {CALL_LINE_TABLE} \
          WHERE {tenant_condition} AND is_kept \
            AND ts >= {calls_start} - INTERVAL 1 DAY AND ts < {calls_end} + INTERVAL 1 DAY \
            AND llm_call_id IN (SELECT event_id FROM core_llm_call_otel WHERE {calls_where}) \
            AND llm_call_id NOT IN (SELECT event_id FROM core_llm_call WHERE {calls_where}))"
    );
    let carried_lines = carried_lines_sql(tenant_condition, sessions);
    // A tree is deleted from its subagents up, so by the time its root is, the total holds more than
    // the calls still listed explain: the remainders stored before stay as they are.
    let (totals, unlisted, keeps_remainder) = if is_kept {
        (String::new(), String::new(), "true")
    } else {
        (
            format!("{}, ", totals_sql(tenant_condition, sessions)),
            format!(
                " UNION ALL {}",
                unlisted_lines_sql(tenant_condition, sessions)
            ),
            "session_id IN reduced_roots",
        )
    };
    // The `INSERT` maps columns by position, so each `SELECT` lists them as the table's columns,
    // by name from the inner one.
    format!(
        "INSERT INTO {CALL_LINE_TABLE} ({columns}) \
         WITH {totals}attributed AS {attributed}, {kept_calls}, {call_facts}, {samples} \
         SELECT {columns} FROM ( \
         SELECT {columns} FROM ( \
         SELECT tenant_id, session_id, llm_call_id, toUInt32(line_number) AS line, \
            {{linker_version:UInt32}} AS linker_version, {{generation:UInt64}} AS generation, ts, \
            turn_id, host, stream, harness, call_model, requested_model, speed, service_tier, \
            region, account, account_kind, user_email, scry_person, started_by, turn_start, \
            billing_kind, \
            length(lines) AS line_count, \
            if(has_iterations, entry.index, NULL) AS iteration, \
            toString(ifNull(entry.model, call_model)) AS line_model, \
            entry.input_uncached AS input_uncached, entry.cache_read AS cache_read, \
            entry.cache_write_5m AS cache_write_5m, entry.cache_write_1h AS cache_write_1h, \
            cache_write_unspecified, entry.output AS output, call_input_uncached, call_cache_read, call_cache_write_5m, \
            call_cache_write_1h, call_output, call_prompt_tokens, duration_ms, ttft_ms, attempts, \
            {is_kept} AS is_kept, usage_source AS source \
         FROM ({billed}) \
         ARRAY JOIN lines AS entry, arrayEnumerate(lines) AS line_number{unlisted}) \
         UNION ALL \
         SELECT {carried_columns} FROM {carried_lines} AS carried \
         WHERE if(carried.is_kept, (session_id, llm_call_id) NOT IN ( \
            SELECT session_id, event_id FROM core_llm_call WHERE {calls_where}), {keeps_remainder})) \
         ORDER BY session_id, llm_call_id, line",
        attributed = attributed_calls(tenant_condition, sessions, &session_links),
        call_facts = call_facts_sql(tenant_condition, sessions, &session_links, &turn_links),
        samples = samples_sql(tenant_condition, sessions, &calls_start, &calls_end),
        billed = billed_calls_sql(),
    )
}

/// The lines of the newest batches of the sessions `sessions` names that can be in the next ones
/// without a call row: those a deletion kept, and the remainders of a running total.
fn carried_lines_sql(tenant_condition: TenantCondition, sessions: &str) -> String {
    let carried = format!(
        "session_id IN {sessions} AND (is_kept OR source = '{}')",
        UsageSource::Unlisted.as_str()
    );
    current_lines_sql(
        tenant_condition,
        &carried,
        &format!(
            "(SELECT session_id FROM {CALL_LINE_TABLE} WHERE {tenant_condition} AND {carried})"
        ),
    )
}

/// The stored lines (`core_llm_call_line`) of the tenant `tenant_condition` keeps that
/// `line_condition` keeps, from each session's newest batch only, each with `person_id`, as a
/// subquery.
///
/// `line_condition` is a SQL condition on a stored line's columns, such as a range on `ts` or
/// `session_id IN (…)`. A session's newest batch is its newest header in `core_link`, so a
/// session whose newest batch stored no lines has none, and a line an older batch stored waits
/// for the consumer's delete without counting. `person_id` is whose usage it is: the person of the
/// `scry.person` its OTel record's sender named, else, unless its account is shared, its account's
/// person, else its email's, else its host's, as a UUID, or `''`. People are settings, so a line's
/// person is read here rather than stored.
pub fn stored_call_lines_sql(tenant_condition: TenantCondition, line_condition: &str) -> String {
    let person = person_sql(
        tenant_condition,
        PersonColumns {
            scry_person: Some("stored.scry_person"),
            account: "stored.account",
            email: "stored.user_email",
            host_row: "stored",
        },
    );
    format!(
        "(SELECT stored.*, ifNull(toString({person_id}), '') AS person_id \
         FROM {newest} AS stored {joins})",
        person_id = person.person_id,
        newest = stored_call_lines_without_person_sql(tenant_condition, line_condition),
        joins = person.joins,
    )
}

/// [`stored_call_lines_sql`] without the person: the table's columns only.
///
/// It is the read for a reader that resolves people itself.
pub(crate) fn stored_call_lines_without_person_sql(
    tenant_condition: TenantCondition,
    line_condition: &str,
) -> String {
    let sessions = format!(
        "(SELECT session_id FROM {CALL_LINE_TABLE} WHERE {tenant_condition} AND ({line_condition}))"
    );
    current_lines_sql(tenant_condition, line_condition, &sessions)
}

/// The bound tenant's current call lines without people for the given sessions.
///
/// As in [`crate::stored_session_steps_sql`], `sessions` is the right side of an `IN`. When the
/// reader knows these ids, the header lookup needs no second read of the lines.
pub fn stored_session_call_lines_sql(sessions: &str) -> String {
    current_lines_sql(
        TenantCondition::Bound,
        &format!("session_id IN {sessions}"),
        sessions,
    )
}

fn current_lines_sql(
    tenant_condition: TenantCondition,
    line_condition: &str,
    sessions: &str,
) -> String {
    format!(
        "(SELECT * FROM {CALL_LINE_TABLE} WHERE {tenant_condition} AND ({line_condition}) \
            AND (session_id, linker_version, generation) IN ( \
                SELECT unit, newest.1, newest.2 FROM ( \
                    SELECT unit, max((linker_version, generation)) AS newest FROM core_link \
                    WHERE {tenant_condition} AND linker = '{CALL_LINES_CONSUMER}' AND kind = 'batch' \
                    AND unit IN {sessions} GROUP BY unit)))"
    )
}

/// The priced model-call lines of the tenant `tenant_condition` keeps whose stored line meets
/// `line_condition`, as a subquery that reads no query range.
///
/// `line_condition` is a SQL condition on a stored line's `session_id` and `ts`, such as
/// `session_id IN (…)` for a set of sessions' whole-life cost; it may read the same tenant. The
/// lines are the sessions' stored ones ([`stored_call_lines_sql`], which the `core.call_lines`
/// consumer of the link queue writes with [`call_lines_insert_sql`]), priced here, so a price
/// change needs no relink. A session the consumer hasn't stored yet has no lines. Columns:
///
/// - Its call's attribution: `tenant_id`, `llm_call_id` (its `event_id`), `ts`, `session_id`,
///   `turn_id` (nullable), `host`, `stream`, then each a `String`, `''` when unknown: `harness`,
///   `requested_model`, `speed` and `service_tier`, `region`, `account`, `account_kind` (an
///   [`AccountKind`]), `started_by` and `person_id`; the call's `billing_kind`: `included`,
///   `overflow`, `metered` or `unknown`; `line_count`, the call's lines, so a count of calls is
///   `uniqExact(llm_call_id)`.
/// - `model`, now the line's: the iteration's, else the call's; `call_model`, the call's own (the
///   served, else the requested), the same on each of its lines; `priced_model`, the model whose
///   prices apply: the model's alias (`model_aliases`) first, then the model itself when `prices`
///   holds its own rows, else the price catalog's model of that name ([`MODEL_SPELLING`]), else the
///   model itself; `is_aliased` when that isn't `model`.
/// - The line's five buckets (nullable: null is unknown; a call's output is its row's, else its
///   Claude Code end fact's), `prompt_tokens` (its input side), `prompt_tier` (`base` or `long`),
///   `cost_estimated_nano_usd`: null when all counts are missing or a bucket with tokens has no
///   price in force, and the price in force for each bucket, `price_<bucket>_nano_usd_per_mtok`
///   (nullable).
/// - `call_prompt_tokens`, the call's own input side, and `context_window_tokens`, its priced
///   model's window (nullable), for context use.
pub fn priced_call_lines_sql(tenant_condition: TenantCondition, line_condition: &str) -> String {
    let lines = format!(
        "SELECT {PRICED_LINE_ATTRIBUTION}, person_id, {PRICED_LINE_USAGE} FROM {stored}",
        stored = stored_call_lines_sql(tenant_condition, line_condition),
    );
    priced_rows_sql(&lines, &line_prompt_tier_sql())
}

/// [`stored_session_call_lines_sql`] priced as in [`priced_call_lines_sql`], with the
/// stored call's nullable `duration_ms` for the timeline.
pub fn priced_session_call_lines_sql(sessions: &str) -> String {
    let lines = format!(
        "SELECT {PRICED_LINE_ATTRIBUTION}, {PRICED_LINE_USAGE}, duration_ms FROM {stored}",
        stored = stored_session_call_lines_sql(sessions),
    );
    priced_rows_sql(&lines, &line_prompt_tier_sql())
}

/// The stored line's columns a priced call line keeps before its person: its call's attribution.
const PRICED_LINE_ATTRIBUTION: &str = "tenant_id, ts, llm_call_id, line, iteration, session_id, turn_id, host, \
    stream, source, harness, requested_model, speed, service_tier, region, account, account_kind, \
    started_by";

/// The stored line's columns a priced call line keeps after its person: its call's billing kind,
/// line count and model, then its own model and buckets, which [`priced_rows_sql`] prices.
const PRICED_LINE_USAGE: &str = "billing_kind, line_count, call_model, line_model AS model, \
    input_uncached, cache_read, cache_write_5m, cache_write_1h, cache_write_unspecified, output, call_prompt_tokens";

/// A priced call line's prompt tier, for [`priced_rows_sql`]: `long` when its input side passes
/// its priced model's threshold on its day, else `base`, as is a line of more than one call, whose
/// prompts' sizes nothing tells.
fn line_prompt_tier_sql() -> String {
    format!(
        "if({is_call} AND ifNull(prompt_tokens > {LONG_PROMPT_ABOVE_SQL}, 0), 'long', 'base')",
        is_call = is_call_sql("source")
    )
}

/// Whether the SQL expression `source`, a stored call line's [`UsageSource`], is one of a call's own
/// ([`UsageSource::is_call`]).
pub fn is_call_sql(source: &str) -> String {
    let calls = UsageSource::ALL
        .iter()
        .filter(|source| source.is_call())
        .map(|source| format!("'{}'", source.as_str()))
        .collect::<Vec<_>>()
        .join(", ");
    format!("({source} IN ({calls}))")
}

/// The ClickHouse dictionaries a cost is priced with: the prices, models, aliases and model rules
/// that [`priced_rows_sql`] reads. [`price_digest_sql`] hashes them, and the store reloads them
/// after a price edit.
pub const PRICE_DICTIONARIES: [&str; 4] = [
    "dict_prices",
    "dict_models",
    "dict_model_aliases",
    "dict_model_rules",
];

/// A hash of the price dictionaries' contents ([`PRICE_DICTIONARIES`]), as a scalar subquery.
///
/// It names what a cost stored with it was priced at, so a row whose digest differs from this one
/// is priced at an older catalog.
pub fn price_digest_sql() -> String {
    // Each row is hashed as a tuple: `cityHash64` of a null argument is null, which `groupArray`
    // would drop, and an open range's last day is null.
    let dictionaries = PRICE_DICTIONARIES
        .map(|dictionary| {
            format!(
                "(SELECT arraySort(groupArray(cityHash64(tuple(*)))) \
                 FROM dictionary('{dictionary}'))"
            )
        })
        .join(", ");
    format!("(SELECT cityHash64({dictionaries}))")
}

/// The size above which the priced model's `long` prices apply on the row's day, in tokens, or
/// null when it has none, for a row that [`priced_rows_sql`] has resolved.
pub const LONG_PROMPT_ABOVE_SQL: &str =
    "dictGetOrNull('dict_models', 'long_prompt_above_tokens', tuple(priced_model), toDate(ts))";

/// `rows` priced at the prices in force on each row's day, as a subquery.
///
/// `rows` is a `SELECT` of rows with a `model`, `ts`, `service_tier`, `speed`, `region` and the
/// five priced buckets and `cache_write_unspecified` (nullable). Beside `rows`' columns it adds `priced_model` (the model's alias first,
/// then the model itself when prices hold its own rows, else the catalog model of that name, else
/// the model itself), `prompt_tokens` (the row's input side), `is_aliased`,
/// `prompt_tier` as the SQL `prompt_tier` gives it (`'base'` or `'long'`, which may read
/// [`LONG_PROMPT_ABOVE_SQL`]), `context_window_tokens` (nullable), each bucket's price in force
/// ([`TokenBucket::price_column`], nullable), and `cost_estimated_nano_usd`: the row's tokens at
/// those prices rounded to the nano-dollar, or null when every count is missing or a bucket with
/// tokens has no price.
pub fn priced_rows_sql(rows: &str, prompt_tier: &str) -> String {
    // Each step is its own subquery: ClickHouse inlines an alias into every expression that names
    // it, so the model rules' match copied into each price lookup would run once per lookup.
    // Each bucket's column and the column of its price.
    let buckets = TokenBucket::ALL.map(|bucket| (bucket.as_str(), bucket.price_column()));
    let prices = buckets
        .each_ref()
        .map(|(bucket, price)| format!(", {} AS {price}", price_sql(bucket)))
        .concat();
    let costs = buckets
        .each_ref()
        .map(|(bucket, price)| {
            format!("toUInt128(ifNull({bucket}, 0)) * toUInt128(ifNull({price}, 0))")
        })
        .join(" + ");
    // A count of the buckets with tokens and no price, not an `OR` of them: ClickHouse 26.3's
    // short-circuit `AND`/`OR` over these lookups took 2 GiB, this way 54 MiB.
    let counts = TokenBucket::ALL.map(TokenBucket::as_str).join(", ");
    let gaps = buckets
        .each_ref()
        .map(|(bucket, price)| format!("(ifNull({bucket}, 0) > 0) * isNull({price})"))
        .join(" + ");
    let named = format!(
        "SELECT *, ifNull(dictGetOrNull('dict_model_aliases', 'model', tuple(model), toDate(ts)), \
            model) AS named_model \
         FROM ({rows})"
    );
    let spelled = format!(
        "SELECT *, {} AS spelled_model FROM ({named})",
        spelled_model_sql("named_model")
    );
    let resolved = format!(
        "SELECT *, {priced_model} AS priced_model, \
            ifNull(input_uncached, 0) + ifNull(cache_read, 0) + ifNull(cache_write_5m, 0) \
                + ifNull(cache_write_1h, 0) + ifNull(cache_write_unspecified, 0) AS prompt_tokens \
         FROM ({spelled})",
        priced_model = priced_model_sql(),
    );
    let tiered = format!(
        "SELECT *, toBool(priced_model != model) AS is_aliased, \
            {prompt_tier} AS prompt_tier, \
            dictGetOrNull('dict_models', 'context_window_tokens', tuple(priced_model), toDate(ts)) \
                AS context_window_tokens \
         FROM ({resolved})"
    );
    format!(
        "(SELECT * EXCEPT (named_model, spelled_model), \
            if((ifNull(cache_write_unspecified, 0) > 0) + isNull(coalesce({counts})) + {gaps} > 0, NULL, \
               toUInt64(intDiv({costs} + 500000, 1000000))) AS cost_estimated_nano_usd \
         FROM (SELECT *{prices} FROM ({tiered})))"
    )
}

impl TokenBucket {
    /// The column of a priced line ([`priced_call_lines_sql`]) that holds the bucket's price in
    /// force, in nano-dollars per million tokens, as the `llm_usage_lines` view names it.
    pub fn price_column(self) -> String {
        format!("price_{}_nano_usd_per_mtok", self.as_str())
    }
}

/// The model a row's `named_model`, an id as its provider spells it, is priced as: itself when
/// prices hold its own rows, else the catalog model a rule names by the whole id, else the model of
/// the name the id spells ([`MODEL_SPELLING`]) when prices hold that one's rows or a rule names it,
/// else `named_model` itself, which has no price. It reads rows that have `spelled_model`, that
/// name, beside `named_model`.
///
/// `PriceCatalog::resolve` names the same catalog model, and the `llm_usage_lines` view
/// (`scry-store`'s `20270101084347_call_sources.sql`) copies it.
fn priced_model_sql() -> String {
    let has_prices = |model: &str| {
        format!(
            "dictGetOrNull('dict_prices', 'nano_usd_per_mtok', \
                ({model}, 'input_uncached', '', 'standard', '', 'base'), toDate(ts)) IS NOT NULL"
        )
    };
    // The model of the first rule by position that gives the name: an unmatched `arrayFirst` gives
    // an empty tuple, whose model is `''`.
    let catalog_model = |name: &str| {
        format!(
            "nullIf(arrayFirst(rule -> rule.2 = {name}, \
                (SELECT arraySort(rule -> rule.1, groupArray((position, \
                    trim(TRAILING '-@' FROM pattern), model))) FROM dict_model_rules)).3, '')"
        )
    };
    format!(
        "if({own}, named_model, coalesce({by_id}, if({spelled_own}, spelled_model, {by_name}), \
            named_model))",
        own = has_prices("named_model"),
        by_id = catalog_model("named_model"),
        spelled_own = has_prices("spelled_model"),
        by_name = catalog_model("spelled_model"),
    )
}

/// The name of the model the SQL expression `model` holds the id of, without its provider's marks
/// and its day ([`MODEL_SPELLING`]).
fn spelled_model_sql(model: &str) -> String {
    // The ClickHouse client takes a `?` for a value to bind, so the pattern writes it as its code.
    let pattern = MODEL_SPELLING.replace('\\', r"\\").replace('?', r"\x3F");
    format!(r"replaceRegexpOne({model}, '{pattern}', '\\1\\2\\3\\4\\5\\6')")
}

/// The CTEs [`attributed_calls`] reads besides `calls`, of the tenant `tenant_condition` keeps: a
/// call's OTel facet (`otel`), looked up by the ids of the calls of the sessions `sessions` names,
/// the sessions' Claude Code attempts (`attempt`), and their calls' turns (`turn`), read from
/// the sessions and their calls' root sessions, with the current links read from `links`.
fn facets_sql(tenant_condition: TenantCondition, sessions: &str, links: &str) -> String {
    format!(
        // A Claude Code facet shares its call's `event_id`, and a facet counted as a call is
        // its own; a Codex `response.completed` facet reaches its rollout call through its
        // current `tier_of` link, and gives it a time to first token but no duration, which is its
        // `codex.sampling` span's (`call_facts_sql`). A facet is looked up by its call's id rather
        // than by the sessions, since it can name another session than its call's. A Claude Code
        // subagent's calls name the turn of the user's prompt, which sits in their root session, so
        // the turns are read from the calls' root sessions too.
        "tier_links AS (SELECT child_event_id, parent_event_id FROM {links} \
          WHERE kind = 'tier_of'), \
         otel AS (SELECT call_id, any(facet_account) AS account, \
            any(facet_user_email) AS user_email, \
            any(facet_organization_id) AS claude_code_organization_id, \
            any(facet_user_id) AS claude_code_user_id, any(facet_person) AS person, \
            any(facet_service_tier) AS service_tier, any(facet_requested_speed) AS requested_speed, \
            max(from_tier_link) = 1 AS is_tier_facet, any(facet_duration_ms) AS duration_ms, \
            any(facet_ttft_ms) AS ttft_ms \
          FROM (SELECT event_id AS call_id, account AS facet_account, \
                    user_email AS facet_user_email, \
                    claude_code_organization_id AS facet_organization_id, \
                    claude_code_user_id AS facet_user_id, person AS facet_person, \
                    service_tier AS facet_service_tier, requested_speed AS facet_requested_speed, \
                    0 AS from_tier_link, duration_ms AS facet_duration_ms, ttft_ms AS facet_ttft_ms \
                FROM core_llm_call_otel WHERE {tenant_condition} \
                AND event_id IN {call_ids} \
                UNION ALL \
                SELECT assumeNotNull(link.parent_event_id), facet.account, facet.user_email, \
                    NULL, NULL, facet.person, facet.service_tier, facet.requested_speed, 1, NULL, \
                    facet.ttft_ms \
                FROM core_llm_call_otel AS facet \
                INNER JOIN tier_links AS link ON link.child_event_id = facet.event_id \
                WHERE {tenant_condition} AND startsWith(facet.stream, 'codex.') \
                AND facet.event_id IN (SELECT child_event_id FROM tier_links)) \
          GROUP BY call_id), \
         attempt AS (SELECT event_id AS attempt_id, requested_speed \
          FROM core_claude_code_api_request \
          WHERE {tenant_condition} AND session_id IN {sessions}), \
         turn AS (SELECT event_id AS turn_id, started_by, start_time FROM core_turn \
          WHERE {tenant_condition} AND (session_id IN {sessions} \
            OR session_id IN (SELECT root_session_id FROM core_llm_call \
                WHERE {tenant_condition} AND session_id IN {sessions})))",
        call_ids = call_ids_sql(tenant_condition, &format!("session_id IN {sessions}")),
    )
}

/// The facts [`call_lines_insert_sql`] reads for each call beside `attributed`, as CTEs, of the
/// sessions `sessions` names: its Claude Code end fact (`call_end`), looked up by the calls' ids
/// since one can name another session than its call's, iterations (`iterations`), session's
/// billing facets (`billing`), Codex `codex.sampling` span's duration (`sampling`), through the
/// current links of the sessions' turns read from `turn_links`, and Claude Code failed attempts
/// (`failed_attempts`), through the sessions' current links read from `session_links`. No key
/// shares a name with a column of `attributed`, since a join renames the left one of a pair. Each
/// reads the tenant `tenant_condition` keeps.
fn call_facts_sql(
    tenant_condition: TenantCondition,
    sessions: &str,
    session_links: &str,
    turn_links: &str,
) -> String {
    // A `codex.sampling` span is the one Codex span that names its session, its call's, so it is
    // found by the sessions through the table's session index; the table is keyed by trace.
    format!(
        "call_end AS ({call_end}), \
         sampling AS (SELECT link.call_id AS call_id, \
            any(if(span.end_time < span.start_time, NULL, \
                toNullable(toUInt64(dateDiff('millisecond', span.start_time, span.end_time))))) \
                AS duration_ms \
          FROM core_codex_llm_call_span AS span \
          INNER JOIN (SELECT child_event_id, assumeNotNull(parent_event_id) AS call_id \
                FROM {turn_links} WHERE kind = 'span_of') AS link \
            ON link.child_event_id = span.event_id \
          WHERE {tenant_condition} AND span.kind = 'codex.sampling' \
            AND span.session_id IN {sessions} \
          GROUP BY call_id), \
         failed_attempts AS (SELECT assumeNotNull(parent_event_id) AS call_id, \
            uniqExact(child_event_id) AS failed_count \
          FROM {session_links} WHERE kind = 'attempt_of' GROUP BY call_id), \
         iterations AS ({iterations}), \
         billing AS (SELECT event_id AS billing_session_id, provider, auth_mode FROM core_session_billing \
          WHERE {tenant_condition} AND event_id IN {sessions})",
        call_end = call_end_sql(tenant_condition, sessions),
        iterations = iterations_sql(tenant_condition, sessions),
    )
}

/// The output (`output`) a Claude Code end fact gives each call (`call_id`) of the sessions
/// `sessions` names, looked up by the calls' ids since a fact can name another session than its
/// call's.
fn call_end_sql(tenant_condition: TenantCondition, sessions: &str) -> String {
    format!(
        "SELECT event_id AS call_id, any(output) AS output FROM core_claude_code_llm_call_end \
         WHERE {tenant_condition} AND event_id IN {call_ids} GROUP BY call_id",
        call_ids = call_ids_sql(tenant_condition, &format!("session_id IN {sessions}")),
    )
}

/// The Claude Code iterations (`lines`, each a [`LINE_TYPE`]) of each call (`call_id`) of the
/// sessions `sessions` names that has any.
fn iterations_sql(tenant_condition: TenantCondition, sessions: &str) -> String {
    format!(
        "SELECT parent_event_id AS call_id, \
            arraySort(line -> line.1, groupArray(CAST((iteration, model, input_uncached, cache_read, \
                cache_write_5m, cache_write_1h, output), '{LINE_TYPE}'))) AS lines \
         FROM core_claude_code_llm_call_iteration \
         WHERE {tenant_condition} AND session_id IN {sessions} GROUP BY call_id"
    )
}

/// The tenant's sessions with a model call in the query's range, as a subquery of their
/// `session_id`s that reads the tenant and range from the settings ([`tenant_and_range_sql`](crate::tenant_and_range_sql)).
pub fn sessions_in_range_sql() -> String {
    format!(
        "(SELECT session_id FROM ({}))",
        calls_sql(TenantCondition::Setting, &ts_in_range_sql())
    )
}

/// The tenant's `core_llm_call` rows in the query's range that no OTel record reached, as a
/// subquery that reads the tenant and range from the settings ([`tenant_and_range_sql`]).
///
/// A Claude Code call's facet shares its `event_id`. A Codex rollout call lacks one when its
/// session holds no Codex facet of its requested model, the inverse of how [`calls_sql`] counts a
/// Codex facet as a call: so a live session, whose calls aren't linked to their facets yet, never
/// counts, nor does a partial loss inside a session that still has facets of that model. A
/// harness that sends no OTel facets has no rows. Columns: `tenant_id`, `event_id`, `ts`, `stream`
/// and `harness_version`.
pub fn calls_without_otel_facet_sql() -> String {
    let columns = "call.tenant_id AS tenant_id, call.event_id AS event_id, call.ts AS ts, \
        call.stream AS stream, call.harness_version AS harness_version";
    let tenant_and_range = tenant_and_range_sql();
    format!(
        "(WITH calls AS (SELECT tenant_id, event_id, ts, session_id, stream, harness_version, \
                ({CODEX_CALL_KEY_SQL}) AS codex_key \
            FROM core_llm_call WHERE {tenant_and_range}) \
         SELECT * FROM (\
            SELECT {columns} FROM calls AS call \
            LEFT ANTI JOIN (SELECT event_id FROM core_llm_call_otel \
                    WHERE {TENANT_SQL} AND event_id IN (SELECT event_id FROM calls)) \
                AS facet ON facet.event_id = call.event_id \
            WHERE startsWith(call.stream, 'claude-code.') \
            UNION ALL \
            SELECT {columns} FROM calls AS call \
            LEFT ANTI JOIN (SELECT ({CODEX_CALL_KEY_SQL}) AS codex_key FROM core_llm_call_otel \
                    WHERE {TENANT_SQL} AND startsWith(stream, 'codex.') \
                    AND session_id IN (SELECT session_id FROM calls)) \
                AS facet ON facet.codex_key = call.codex_key \
            WHERE startsWith(call.stream, 'codex.')))"
    )
}

/// A line's tuple: the iteration index (0 for a call's own usage), model and five buckets.
const LINE_TYPE: &str = "Tuple(index UInt32, model Nullable(String), input_uncached Nullable(UInt64), \
    cache_read Nullable(UInt64), cache_write_5m Nullable(UInt64), cache_write_1h Nullable(UInt64), \
    output Nullable(UInt64))";

/// A quota window's tuple in a sample's `windows`: its name, reset in Unix milliseconds and used
/// share in basis points.
const WINDOW_TYPE: &str = "Tuple(name String, reset_ms Int64, used_basis_points Nullable(UInt32))";

/// The quota samples that can bracket a call of the sessions `sessions` names, one row per (harness, account,
/// session, fetch time) across its windows: `by_account` for samples that name their account, and
/// `by_session` for Codex rollout samples, which name only their session. A sample's windows
/// exclude `extra_usage`, whose counter and enabled flag are read on their own. Each reads the
/// tenant `tenant_condition` keeps. No column shares a name with a call's, since a join renames the
/// left one of a pair.
///
/// `start` and `end` are instants, as SQL, at or before the first of those calls and at or after
/// the last.
fn samples_sql(
    tenant_condition: TenantCondition,
    sessions: &str,
    start: &str,
    end: &str,
) -> String {
    // Per sample: `used_max`, the highest share of its windows, null when one's share is unknown,
    // so a test that every window is below 100% reads it alone; `is_extra_usage_enabled`, its
    // extra-usage entry's flag, null when it has none; `windows`, each window with a reset; and
    // `period_start_max`, the latest any window's period began, null when a window's length or
    // reset is unknown or the sample has no window. Claude Code stores no length, so its windows
    // take theirs from their names.
    let [claude_code_window_names, claude_code_window_minutes] = [
        CLAUDE_CODE_WINDOW_MINUTES.map(|(name, _)| format!("'{name}'")),
        CLAUDE_CODE_WINDOW_MINUTES.map(|(_, minutes)| minutes.to_string()),
    ]
    .map(|values| values.join(", "));
    let length_minutes = format!(
        "if(harness = 'claude-code', \
            nullIf(transform(toString(window), [{claude_code_window_names}], \
                [{claude_code_window_minutes}], 0), 0), \
            window_minutes)"
    );
    let samples = |bound: &str| {
        format!(
            "SELECT harness AS sample_harness, account, session_id, fetched_at, \
                if(countIf(window != 'extra_usage' AND used_basis_points IS NULL) = 0, \
                    maxIf(used_basis_points, window != 'extra_usage'), NULL) AS used_max, \
                maxIf(claude_code_extra_usage_used_cents, window = 'extra_usage') AS extra_cents, \
                maxIf(claude_code_extra_usage_is_enabled, window = 'extra_usage') \
                    AS is_extra_usage_enabled, \
                arraySort(groupArrayIf(CAST((toString(window), \
                    toUnixTimestamp64Milli(assumeNotNull(resets_at)), used_basis_points), \
                    '{WINDOW_TYPE}'), window != 'extra_usage' AND resets_at IS NOT NULL)) AS windows, \
                if(countIf(window != 'extra_usage' AND (resets_at IS NULL OR {length_minutes} IS NULL)) = 0, \
                    maxIf(resets_at - toIntervalMinute({length_minutes}), window != 'extra_usage'), NULL) \
                    AS period_start_max, \
                max(codex_is_ordinary_usage_allowed) AS is_ordinary_usage_allowed, \
                max(codex_has_credits) AS has_credits, any(codex_plan_type) AS plan_type \
            FROM core_quota_sample WHERE {tenant_condition} AND {bound} \
            GROUP BY sample_harness, account, session_id, fetched_at"
        )
    };
    // A sample decides a call only within the reach either side of it (`billing_kind_sql`), so
    // the reach either side of the calls' span holds every account sample that can decide one of
    // them.
    // A Codex turn's snapshot is its session's latest before it, and a call's first after it,
    // however far, so the session samples are read over the calls' sessions' whole history, kept
    // to Codex's through the table's key.
    let by_account = samples(&format!(
        "ts >= {start} - INTERVAL {SAMPLE_REACH_DAYS} DAY \
         AND ts < {end} + INTERVAL {SAMPLE_REACH_DAYS} DAY"
    ));
    let by_session = samples(&format!("harness = 'codex' AND session_id IN {sessions}"));
    // Each account sample also carries its account's next one's fetch time, counter and windows
    // (`next_*`), read in the same reach, for a Claude Code bracket a reset splits: one sample
    // past the bracket, as `PREVIOUS_BRACKETING_SAMPLE_COUNT` counts.
    format!(
        "by_account AS (SELECT * EXCEPT (account, session_id), assumeNotNull(account) AS account_key, \
            leadInFrame(fetched_at) OVER next AS next_fetched_at, \
            leadInFrame(extra_cents) OVER next AS next_extra_cents, \
            leadInFrame(windows) OVER next AS next_windows \
          FROM ({by_account}) WHERE account IS NOT NULL \
          WINDOW next AS (PARTITION BY sample_harness, account ORDER BY fetched_at \
            ROWS BETWEEN CURRENT ROW AND 1 FOLLOWING)), \
         by_session AS (SELECT * EXCEPT (account, session_id), assumeNotNull(session_id) AS session_key \
          FROM ({by_session}) WHERE account IS NULL AND session_id IS NOT NULL)"
    )
}

/// Each call of `attributed` that no kept line stands for (`kept`) with its lines, its own buckets
/// as `call_*`, whether its lines are iterations (`has_iterations`), its latency facts and its
/// billing kind.
fn billed_calls_sql() -> String {
    let call_buckets = "attributed.input_uncached, attributed.cache_read, \
        attributed.cache_write_5m, attributed.cache_write_1h";
    format!(
        "SELECT call.*, {billing_kind} AS billing_kind \
         FROM (SELECT attributed.* EXCEPT (model, input_uncached, cache_read, cache_write_5m, \
                    cache_write_1h, output), \
                attributed.event_id AS llm_call_id, attributed.model AS call_model, \
                billing.provider AS provider, billing.auth_mode AS auth_mode, \
                attributed.input_uncached AS call_input_uncached, \
                attributed.cache_read AS call_cache_read, \
                attributed.cache_write_5m AS call_cache_write_5m, \
                attributed.cache_write_1h AS call_cache_write_1h, \
                coalesce(attributed.output, call_end.output) AS call_output, \
                if({is_call}, ifNull(attributed.input_uncached, 0) + ifNull(attributed.cache_read, 0) \
                    + ifNull(attributed.cache_write_5m, 0) + ifNull(attributed.cache_write_1h, 0) \
                    + ifNull(attributed.cache_write_unspecified, 0), 0) \
                    AS call_prompt_tokens, \
                NOT empty(iterations.lines) AS has_iterations, \
                if(empty(iterations.lines), \
                   [CAST((0, NULL, {call_buckets}, coalesce(attributed.output, call_end.output)), \
                         '{LINE_TYPE}')], \
                   iterations.lines) AS lines, \
                coalesce(attributed.facet_duration_ms, sampling.duration_ms) AS duration_ms, \
                // A failed attempt links to the call it was retried as. A call that names no
                // attempt of its own has no known attempts, and an unmatched join's count reads as
                // 0.
                if(attributed.has_own_attempt, toNullable(1 + failed_attempts.failed_count), NULL) \
                    AS attempts \
               FROM attributed \
               LEFT JOIN call_end ON call_end.call_id = attributed.event_id \
               LEFT JOIN iterations ON iterations.call_id = attributed.event_id \
               LEFT JOIN sampling ON sampling.call_id = attributed.event_id \
               LEFT JOIN failed_attempts ON failed_attempts.call_id = attributed.event_id \
               LEFT JOIN billing ON billing.billing_session_id = attributed.session_id \
               LEFT ANTI JOIN kept ON kept.call_id = attributed.event_id) AS call \
         ASOF LEFT JOIN by_account AS before \
            ON before.sample_harness = call.harness AND before.account_key = call.account \
            AND call.ts >= before.fetched_at \
         ASOF LEFT JOIN by_account AS after \
            ON after.sample_harness = call.harness AND after.account_key = call.account \
            AND call.ts <= after.fetched_at \
         ASOF LEFT JOIN by_session AS snapshot \
            ON snapshot.session_key = call.session_id AND call.turn_start >= snapshot.fetched_at \
         ASOF LEFT JOIN by_session AS first_after \
            ON first_after.session_key = call.session_id AND call.ts <= first_after.fetched_at",
        billing_kind = billing_kind_sql(),
        is_call = is_call_sql("attributed.usage_source"),
    )
}

/// The most whole seconds between two polled Codex samples that bracket a call.
///
/// ClickHouse's `dateDiff('second', …)` counts second boundaries crossed, so the samples lie less
/// than one second more apart.
const CODEX_BRACKET_SECONDS: i64 = 900;

/// How many days either side of a call an account's quota sample can decide its billing kind.
///
/// A fast call's subscription is its account's sample in the day before it, each sample of a
/// Claude Code bracket lies within the day around the call, and so does the next sample a call
/// after a reset reads.
pub const SAMPLE_REACH_DAYS: i64 = 1;

/// How many of an account's quota samples before a new one can bracket a call the new one decides.
///
/// A Claude Code call after a reset reads its account's next sample past its bracket (`next_*` in
/// `samples_sql`), so a new sample decides calls back to the second sample before it.
pub const PREVIOUS_BRACKETING_SAMPLE_COUNT: u32 = 2;

/// How far a window's `resets_at` may move between two samples of one window period: Claude
/// Code's moves by under a second.
const RESET_JITTER_MS: i64 = 60_000;

/// How far a call must lie from a window's reset, or its period's start, to fall on one side of
/// it: a Claude Code reset moves by under a second. It is narrower than `RESET_JITTER_MS` because
/// a 60 s margin would leave calls in the last minute before a reset unknown.
const RESET_MARGIN_MS: i64 = 1_000;

/// Each Claude Code window whose name states its length, in minutes. Claude Code stores no
/// length, so a period of these begins this long before its reset; any other window's period
/// can't be placed. The lengths match `QuotaWindow`'s nominal ones (scry-schema).
const CLAUDE_CODE_WINDOW_MINUTES: [(&str, i64); 2] = [("five_hour", 300), ("seven_day", 10_080)];

/// How a call bills: a priced line's `billing_kind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BillingKind {
    /// Plan usage, its cost an API-price estimate.
    Included,
    /// Past a plan's limit: Claude extra usage, Codex credits.
    Overflow,
    /// Billed per token.
    Metered,
    /// No evidence of how it bills.
    Unknown,
}

impl BillingKind {
    /// Every kind.
    pub const ALL: [Self; 4] = [Self::Included, Self::Overflow, Self::Metered, Self::Unknown];

    /// The kind's name in a priced line's `billing_kind`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Included => "included",
            Self::Overflow => "overflow",
            Self::Metered => "metered",
            Self::Unknown => "unknown",
        }
    }
}

/// Which money a figure, ranking or sort counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SpendBasis {
    /// Every call at API prices: every billing kind added.
    #[default]
    Total,
    /// Money spent: `metered` plus `overflow`.
    Spent,
    /// Plan value: `included`, an API-price estimate.
    PlanValue,
}

impl SpendBasis {
    /// The billing kinds the basis adds.
    pub const fn kinds(self) -> &'static [BillingKind] {
        match self {
            Self::Total => &BillingKind::ALL,
            Self::Spent => &[BillingKind::Metered, BillingKind::Overflow],
            Self::PlanValue => &[BillingKind::Included],
        }
    }

    /// The basis's name, as the API's `basis` and `rank_by` parameters spell it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Total => "total",
            Self::Spent => "spent",
            Self::PlanValue => "plan_value",
        }
    }
}

/// The `<prefix><kind><suffix>` cost column of each of `kinds`, as SQL added up.
pub fn kinds_sum_sql(kinds: &[BillingKind], prefix: &str, suffix: &str) -> String {
    kinds
        .iter()
        .map(|kind| format!("{prefix}{}{suffix}", kind.as_str()))
        .collect::<Vec<_>>()
        .join(" + ")
}

/// What a call's `account` is: a stored call line's `account_kind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountKind {
    /// An account a harness login names, such as a `claude.ai` or `ChatGPT` account.
    Login,
    /// A harness install's id, for a call that ran on no login: an API key or a cloud provider.
    /// Behind a gateway login, Claude Code sends the login's subject in its place.
    Install,
}

impl AccountKind {
    /// What an `account_kind` metric dimension holds, as every metric over calls describes it.
    pub const DIMENSION_DESCRIPTION: &str = "What `account` is: `login` for an account a harness \
        login names, `install` for a harness install's id when the call ran on no login (an API \
        key or a cloud provider); null when the account is unknown.";

    /// The kind's name in a stored call line's `account_kind`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Login => "login",
            Self::Install => "install",
        }
    }
}

/// A call's `billing_kind` from evidence only, `unknown` without it, over the aliases `call`,
/// `before` and `after` (its own account's samples around it), `snapshot` (its Codex session's
/// latest rollout sample before its turn) and `first_after` (its session's first rollout sample at
/// or after it).
fn billing_kind_sql() -> String {
    let [included, overflow, metered, unknown] =
        BillingKind::ALL.map(|kind| format!("'{}'", kind.as_str()));
    let install = AccountKind::Install.as_str();
    // An unmatched ASOF row keeps its columns' defaults, so a match shows as a fetch time after
    // the epoch.
    let found = |sample: &str| format!("toUnixTimestamp64Nano({sample}.fetched_at) > 0");
    let (before, after, snapshot, first_after) = (
        found("before"),
        found("after"),
        found("snapshot"),
        found("first_after"),
    );
    // Every read of samples reaches a day either side of its calls, so a sample within the day
    // is always read and the kind doesn't depend on how far the read reaches.
    let before_in_reach =
        format!("before.fetched_at >= call.ts - INTERVAL {SAMPLE_REACH_DAYS} DAY");
    let after_in_reach = format!("after.fetched_at < call.ts + INTERVAL {SAMPLE_REACH_DAYS} DAY");
    // A fast call bills extra usage on a subscription, which its account's sample in the day
    // before it shows.
    let subscribed = &before_in_reach;
    let codex_bracketed = format!(
        "{before} AND {after} \
         AND dateDiff('second', before.fetched_at, after.fetched_at) <= {CODEX_BRACKET_SECONDS}"
    );
    // Claude Code: a sample within reach on each side of the call.
    let claude_in_reach =
        format!("{before} AND {after} AND {before_in_reach} AND {after_in_reach}");
    // Every window open at the `earlier` windows keeps its reset in the `later` ones, so the two
    // lie in one period of each.
    let in_one_period = |earlier: &str, later: &str| {
        format!(
            "arrayAll(open -> arrayExists(kept -> kept.name = open.name \
                AND abs(kept.reset_ms - open.reset_ms) <= {RESET_JITTER_MS}, {later}), {earlier})"
        )
    };
    // Both samples also hold the extra-usage counter and lie in one period of every window.
    // Within a period a window's used share never falls, so the bracket needs no distance limit.
    let claude_counted_in_one_period = format!(
        "{claude_in_reach} AND before.extra_cents IS NOT NULL AND after.extra_cents IS NOT NULL \
         AND {}",
        in_one_period("before.windows", "after.windows")
    );
    let call_ms = "toUnixTimestamp64Milli(call.ts)";
    // A window the earlier sample shows at 100% stays there until its reset, so a call before
    // that reset ran past the limit, and the counter's rise shows it billed extra usage, whatever
    // reset falls between the call and the later sample.
    let claude_overflow = format!(
        "{claude_in_reach} AND ifNull(after.extra_cents > before.extra_cents, 0) \
         AND arrayExists(quota_window -> ifNull(quota_window.used_basis_points >= 10000, 0) \
            AND {call_ms} < quota_window.reset_ms - {RESET_MARGIN_MS}, before.windows)"
    );
    // A call more than `RESET_MARGIN_MS` after a reset the earlier sample names and after the
    // start of the later sample's period of every window, each below 100%, is plan usage, but
    // the counter's rise across the bracket may be the calls before the reset. So the counter must
    // stay still from the later sample to the account's next one, in one period of every window
    // with it and within reach of the call.
    let claude_included_after_reset = format!(
        "{claude_in_reach} \
         AND arrayExists(quota_window -> quota_window.reset_ms + {RESET_MARGIN_MS} < {call_ms}, \
            before.windows) \
         AND ifNull(after.period_start_max + toIntervalMillisecond({RESET_MARGIN_MS}) < call.ts \
            AND after.used_max < 10000, 0) \
         AND toUnixTimestamp64Nano(after.next_fetched_at) > 0 \
         AND after.next_fetched_at < call.ts + INTERVAL {SAMPLE_REACH_DAYS} DAY \
         AND ifNull(after.next_extra_cents = after.extra_cents, 0) \
         AND {}",
        in_one_period("after.windows", "after.next_windows")
    );
    // Extra usage off at both samples bills no call to it: past a limit the server refuses the
    // call, so any window state, in any period, means plan usage, unless a counter they hold rose.
    // A sample with no flag, as before the quota normalizer's version 3, isn't off.
    let claude_extra_usage_off = format!(
        "{claude_in_reach} \
         AND ifNull(NOT before.is_extra_usage_enabled AND NOT after.is_extra_usage_enabled, 0) \
         AND NOT ifNull(after.extra_cents > before.extra_cents, 0)"
    );
    // Credit-billed from the first token (Codex `protocol/src/account.rs` plan types).
    let usage_based_plan = |sample: &str| {
        format!(
            "{sample}.plan_type IN ('self_serve_business_usage_based', 'enterprise_cbp_usage_based')"
        )
    };
    let snapshot_usage_based = usage_based_plan("snapshot");
    // Codex writes a session's first snapshot only after its first model response, so a call
    // with none before its turn reads the first after it, when that one lies in the same period of
    // every window: within a period a share never falls, so below 100% there means below 100% at
    // the call.
    let codex_first_after_included = format!(
        "NOT {snapshot} AND {first_after} AND first_after.plan_type IS NOT NULL \
         AND NOT ifNull({}, 0) AND ifNull(first_after.period_start_max <= call.ts, 0) \
         AND ifNull(first_after.used_max < 10000, 0) \
         AND ifNull(first_after.is_ordinary_usage_allowed, 1)",
        usage_based_plan("first_after")
    );
    format!(
        "multiIf( \
            call.harness = 'claude-code' AND {is_cloud_model}, {metered}, \
            call.harness = 'codex' AND (ifNull(call.auth_mode = 'ApiKey', 0) \
                OR ifNull(lower(call.provider) != 'openai', 0) OR ifNull({snapshot_usage_based}, 0)), {metered}, \
            call.account_kind = '{install}', {metered}, \
            call.harness = 'claude-code' AND call.account = '', {unknown}, \
            call.harness = 'claude-code' AND call.speed = 'fast' AND {subscribed}, {overflow}, \
            call.harness = 'claude-code' AND {claude_overflow}, {overflow}, \
            call.harness = 'claude-code' AND {claude_counted_in_one_period} \
                AND ifNull(before.used_max < 10000 AND after.used_max < 10000, 0) \
                AND after.extra_cents = before.extra_cents, {included}, \
            call.harness = 'claude-code' AND {claude_extra_usage_off}, {included}, \
            call.harness = 'claude-code' AND {claude_included_after_reset}, {included}, \
            call.harness = 'codex' AND {codex_bracketed} \
                AND ifNull(NOT before.is_ordinary_usage_allowed AND before.has_credits \
                    AND NOT after.is_ordinary_usage_allowed AND after.has_credits, 0), {overflow}, \
            call.harness = 'codex' AND {snapshot} AND snapshot.plan_type IS NOT NULL \
                AND ifNull(snapshot.used_max < 10000, 0), {included}, \
            call.harness = 'codex' AND {codex_first_after_included}, {included}, \
            {unknown})",
        is_cloud_model = is_cloud_model_sql("call.requested_model"),
    )
}

/// Whether the SQL expression `model`, a Claude Code call's, is one as Amazon Bedrock or Vertex AI names
/// it, which bill each token.
fn is_cloud_model_sql(model: &str) -> String {
    format!(r"match({model}, '(^|\\.)anthropic\\.|@')")
}

/// The price in force for one bucket of the current line, nano-dollars per million tokens, or
/// null: the exact service tier and region first, then a price that names neither.
fn price_sql(bucket: &str) -> String {
    let lookup = |tier: &str, region: &str| {
        format!(
            "dictGetOrNull('dict_prices', 'nano_usd_per_mtok', \
             (priced_model, '{bucket}', {tier}, if(speed = '', 'standard', speed), {region}, prompt_tier), \
             toDate(ts))"
        )
    };
    format!(
        "coalesce({}, {}, {}, {})",
        lookup("service_tier", "region"),
        lookup("''", "region"),
        lookup("service_tier", "''"),
        lookup("''", "''"),
    )
}

#[cfg(test)]
mod tests {
    use super::{AccountKind, SpendBasis, TokenBucket, kinds_sum_sql, spelled_model_sql};

    #[test]
    fn stored_account_kinds_distinguish_logins_from_installs() {
        assert_eq!(AccountKind::Login.as_str(), "login");
        assert_eq!(AccountKind::Install.as_str(), "install");
    }

    #[test]
    fn the_spelled_models_sql_binds_no_value() {
        let sql = spelled_model_sql("model");
        assert!(!sql.contains('?'), "{sql}");
    }

    #[test]
    fn each_bucket_names_its_price_column_in_llm_usage_lines() {
        assert_eq!(
            TokenBucket::ALL.map(TokenBucket::price_column),
            [
                "price_input_uncached_nano_usd_per_mtok",
                "price_cache_read_nano_usd_per_mtok",
                "price_cache_write_5m_nano_usd_per_mtok",
                "price_cache_write_1h_nano_usd_per_mtok",
                "price_output_nano_usd_per_mtok",
            ]
        );
    }

    #[test]
    fn each_basis_adds_only_its_own_billing_kinds() {
        assert_eq!(
            [SpendBasis::Total, SpendBasis::Spent, SpendBasis::PlanValue]
                .map(|basis| kinds_sum_sql(basis.kinds(), "", "_nano_usd")),
            [
                "included_nano_usd + overflow_nano_usd + metered_nano_usd + unknown_nano_usd",
                "metered_nano_usd + overflow_nano_usd",
                "included_nano_usd",
            ]
        );
    }
}
