//! What Claude Code's running total of a session holds past the calls its transcripts list.

use scry_schema::{
    CLAUDE_CODE_SESSION_TOKENS_METRIC, CLAUDE_CODE_SOURCE_OFFSET_ATTRIBUTE, HarnessKind, Relation,
    SessionTokenType, UncountedReason, UsageSource,
};

use super::{
    BillingKind, LINE_TYPE, call_end_sql, calls_sql, current_lines_sql, is_cloud_model_sql,
    iterations_sql, spelled_model_sql,
};
use crate::metric::TenantCondition;

/// The `WITH` elements [`unlisted_lines_sql`] and its caller read: the sessions of each tree whose
/// root, one of `sessions`, has a running total (`total_members`), with each one's root at the same
/// place of `total_roots`, and the roots a deletion took calls from (`reduced_roots`).
///
/// They are arrays, found once: ClickHouse would plan a subquery again at every place that names it,
/// and a read goes by a table's key only for a list it can compute while it plans.
///
/// A root is reduced while a kept line stands for a call of its tree whose row isn't back, or a tool
/// call of its tree names a subagent the tree doesn't hold, whose session was deleted or never came.
/// Its total holds those calls and nothing says how many tokens they were, so they would pass for
/// unlisted ones.
// shortcut: no tool call names the agents of a Workflow run, so one deleted on its own, while its root
// stays, counts as unlisted calls of the root; upgrade once the run's own files name them.
pub(super) fn totals_sql(tenant_condition: TenantCondition, sessions: &str) -> String {
    let points = points_sql(tenant_condition, sessions);
    let tree = format!(
        "SELECT (groupArray(assumeNotNull(member)), groupArray(assumeNotNull(root))) \
         FROM (SELECT DISTINCT session_id AS member, session_id AS root FROM {points} \
            UNION ALL \
            SELECT DISTINCT event_id, root_session_id FROM core_session \
            WHERE {tenant_condition} AND relation = '{subagent}' \
                AND root_session_id IN (SELECT session_id FROM {points}))",
        subagent = Relation::Subagent.as_str(),
    );
    let kept = "session_id IN total_members AND is_kept";
    let reduced = format!(
        "SELECT groupUniqArray(root) FROM ({TREE}) AS tree \
         WHERE member IN (SELECT session_id FROM {kept_lines} \
                WHERE (session_id, llm_call_id) NOT IN (SELECT session_id, event_id \
                    FROM core_llm_call WHERE {tenant_condition} AND session_id IN total_members)) \
            OR member IN (SELECT session_id FROM core_tool_call_end \
                WHERE {tenant_condition} AND session_id IN total_members \
                AND spawned_session_id IS NOT NULL \
                AND assumeNotNull(spawned_session_id) NOT IN total_members)",
        kept_lines = current_lines_sql(tenant_condition, kept, "total_members"),
    );
    format!(
        "({tree}) AS total_tree, total_tree.1 AS total_members, total_tree.2 AS total_roots, \
         ({reduced}) AS reduced_roots"
    )
}

/// Each session of `total_members` with its root.
const TREE: &str =
    "SELECT member, root FROM (SELECT 1) ARRAY JOIN total_members AS member, total_roots AS root";

/// The points of the running totals of the sessions `sessions` names, after a `FROM`.
fn points_sql(tenant_condition: TenantCondition, sessions: &str) -> String {
    format!(
        "core_session_metric WHERE {tenant_condition} AND session_id IN {sessions} \
         AND metric = '{CLAUDE_CODE_SESSION_TOKENS_METRIC}'"
    )
}

/// What Claude Code's running total of each of the sessions `sessions` names holds past the calls
/// its transcripts list, as lines of the columns [`super::call_lines_insert_sql`] stores: the calls
/// Claude Code makes and lists nowhere, such as a compaction's or a web search helper's. One line per
/// model and reading of the total that holds more of them than the reading before, which names no turn,
/// speed or account.
///
/// A session's total counts its subagents' calls too, so the listed calls are its tree's, and a
/// session below a root has no total. An unlisted call that OTel reported is a listed one. Each
/// reading is compared with the calls listed before it, and nothing says when an unlisted one ran,
/// so its row's `ts` is that of the session's own last call before the reading: a session that goes
/// on leaves the rows of its past days as they are.
///
/// So that no token counts twice, a reading gives no row
/// - while it is behind the listed calls, as after a count that started again from zero unseen;
/// - once a reply is left out for a count its model can't have, which the total holds too;
/// - when the total falls short for one model or token type. Another may hold the same tokens
///   under a different name, so adding just the positive differences could count them twice;
/// - in a tree a deletion took calls from ([`totals_sql`]), which the total still holds;
/// - in a fork that counts on from its parent's total, which holds the parent's calls. One whose
///   copies name the session that asked for them stores no total at all.
///
/// And a later reading that holds fewer unlisted tokens takes the surplus off the ones before it,
/// which counted a call whose line came after them.
pub(super) fn unlisted_lines_sql(tenant_condition: TenantCondition, sessions: &str) -> String {
    let changes = format!(
        "SELECT session_id, place, name, type, sum(added) AS risen, sum(taken) AS listed, \
            max(is_refused) AS has_refused, max(own_at) AS own_call_at, any(total_model) AS model, \
            any(total_tenant) AS tenant_id, any(total_host) AS host, any(total_stream) AS stream \
         FROM (SELECT session_id, place, {name} AS name, type, tokens AS added, 0 AS taken, \
                0 AS is_refused, NULL AS own_at, toNullable(model) AS total_model, \
                toNullable(tenant_id) AS total_tenant, toNullable(host) AS total_host, \
                toNullable(stream) AS total_stream FROM ({rises}) \
            UNION ALL \
            SELECT session_id, place, {name}, type, 0, tokens, is_refused, \
                if(own_place IS NULL, NULL, at), NULL, NULL, NULL, NULL FROM ({placed})) \
         GROUP BY session_id, place, name, type",
        name = spelled_model_sql("model"),
        rises = rises_sql(tenant_condition, sessions),
        placed = placed_lines_sql(tenant_condition),
    );

    // What the total holds past the listed calls at each place, where a reading and all lines at one
    // place count together. The one-hour writes are part of all writes.
    // A clock can step back. Use the last call in file order, not the greatest timestamp.
    let compared = format!(
        "SELECT *, sum(risen - listed) OVER (PARTITION BY session_id, name, type ORDER BY place) AS rest, \
            sum(if(type = '{one_hour}', 0, risen - listed)) OVER so_far AS ahead, \
            maxIf(place, model IS NOT NULL) OVER (PARTITION BY session_id) AS last_read, \
            max(has_refused) OVER so_far AS is_refused, \
            argMax(own_call_at, place) OVER so_far AS last_call \
         FROM ({changes}) \
         WINDOW so_far AS (PARTITION BY session_id ORDER BY place)",
        one_hour = SessionTokenType::CacheWriteOneHour.as_str(),
    );
    // Each bucket contributes its change in shortfall. A reading needn't repeat every model.
    let checked = format!(
        "SELECT *, sum(if(type = '{one_hour}', 0, \
            least(rest, 0) - least(rest - risen + listed, 0))) \
            OVER (PARTITION BY session_id ORDER BY place) AS shortfall \
         FROM ({compared})",
        one_hour = SessionTokenType::CacheWriteOneHour.as_str(),
    );
    // A reply can be written after the total that already includes it. While we wait for
    // another reading, let such calls draw down the last remainder only as long as the
    // total still covers every bucket. Only a later reading can correct a previous UTC day.
    let held = format!(
        "SELECT *, if(ahead > 0, greatest(rest, 0), 0) AS balance, least( \
            minIf(balance, model IS NOT NULL) OVER (PARTITION BY session_id, name, type \
                ORDER BY place ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING), \
            min(balance) OVER (PARTITION BY session_id, name, type, toDate(last_call, 'UTC') \
                ORDER BY place ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING)) AS held \
         FROM ({checked}) \
         WHERE (model IS NOT NULL OR place > last_read) AND ahead >= 0 AND NOT is_refused \
            AND (shortfall = 0 OR (model IS NOT NULL AND ahead = 0)) AND last_call IS NOT NULL"
    );
    let unlisted = format!(
        "SELECT *, greatest(held - lagInFrame(held, 1, 0) OVER (PARTITION BY session_id, name, type \
                ORDER BY place ROWS BETWEEN 1 PRECEDING AND CURRENT ROW), 0) AS tokens \
         FROM ({held}) WHERE model IS NOT NULL"
    );
    let total =
        |kind: SessionTokenType| format!("toUInt64(sumIf(tokens, type = '{}'))", kind.as_str());
    // Claude Code counts the one-hour writes only since a later release than all writes, so those
    // it doesn't name are the cheaper five-minute ones.
    let lines = format!(
        "SELECT session_id, name, place, assumeNotNull(any(tenant_id)) AS total_tenant, \
            assumeNotNull(any(last_call)) AS ts, assumeNotNull(any(host)) AS total_host, \
            assumeNotNull(any(stream)) AS total_stream, toString(assumeNotNull(any(model))) AS line_model, \
            {input} AS input_uncached, {cache_read} AS cache_read, {cache_write} AS writes, \
            least(writes, {one_hour}) AS cache_write_1h, writes - cache_write_1h AS cache_write_5m, \
            {output} AS output \
         FROM ({unlisted}) GROUP BY session_id, name, place \
         HAVING sumIf(tokens, type != '{one_hour_type}') > 0",
        one_hour_type = SessionTokenType::CacheWriteOneHour.as_str(),
        input = total(SessionTokenType::Input),
        cache_read = total(SessionTokenType::CacheRead),
        cache_write = total(SessionTokenType::CacheWrite),
        one_hour = total(SessionTokenType::CacheWriteOneHour),
        output = total(SessionTokenType::Output),
    );
    format!(
        "SELECT total_tenant, session_id, sipHash128('{source}', session_id, name, place), toUInt32(1), \
            {{linker_version:UInt32}}, {{generation:UInt64}}, ts, NULL, total_host, total_stream, \
            '{harness}', line_model, line_model, '', '', '', '', '', '', '', '', ts, \
            if({is_cloud_model}, '{metered}', '{unknown}'), toUInt64(1), NULL, line_model, \
            input_uncached, cache_read, cache_write_5m, cache_write_1h, NULL, output, input_uncached, \
            cache_read, cache_write_5m, cache_write_1h, output, toUInt64(0), NULL, NULL, NULL, false, \
            '{source}' \
         FROM ({lines})",
        source = UsageSource::Unlisted.as_str(),
        harness = HarnessKind::ClaudeCode,
        is_cloud_model = is_cloud_model_sql("line_model"),
        metered = BillingKind::Metered.as_str(),
        unknown = BillingKind::Unknown.as_str(),
    )
}

/// What each reading of the totals of the sessions `sessions` names adds to the one before, by model
/// and type (`tokens`). `place` is its line's offset in the session's file.
///
/// A count that started again has a new `series_start`. A fork's session row is a copied line's, so a
/// count that started before that line is the parent's, and is left out.
// shortcut: a fork that `--fork-session` made in 2.1.302 to 2.1.325 is told by nothing when a person
// ran it, so its total counts the parent's calls again; upgrade with the first mark of it that turns up.
fn rises_sql(tenant_condition: TenantCondition, sessions: &str) -> String {
    format!(
        "SELECT session_id, toUInt64OrZero(attributes['{CLAUDE_CODE_SOURCE_OFFSET_ATTRIBUTE}']) AS place, \
            metric_attributes['model'] AS model, metric_attributes['type'] AS type, tenant_id, host, \
            stream, toInt64(value) AS total, \
            greatest(total - max(total) OVER (PARTITION BY session_id, series_start, model, type \
                ORDER BY place ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING), 0) AS tokens \
         FROM (SELECT * FROM {points}) AS point \
         LEFT JOIN (SELECT event_id AS fork_id, any(ts) AS copied_at FROM core_session \
                WHERE {tenant_condition} AND event_id IN {sessions} AND relation = '{fork}' \
                GROUP BY fork_id) AS fork ON fork.fork_id = point.session_id \
         WHERE series_start > copied_at AND session_id NOT IN reduced_roots",
        points = points_sql(tenant_condition, sessions),
        fork = Relation::Fork.as_str(),
    )
}

/// The tokens of each line of each listed call of the sessions in `total_members`, by model and type,
/// and each reply left out (`is_refused`), each at its `place` in the file of its root's session, the
/// one at the same place of `total_roots`.
fn placed_lines_sql(tenant_condition: TenantCondition) -> String {
    let counts = SessionTokenType::ALL
        .iter()
        .map(|&kind| {
            let tokens = match kind {
                SessionTokenType::Input => "entry.input_uncached",
                SessionTokenType::CacheRead => "entry.cache_read",
                SessionTokenType::CacheWrite => {
                    "ifNull(entry.cache_write_5m, 0) + ifNull(entry.cache_write_1h, 0)"
                }
                SessionTokenType::CacheWriteOneHour => "entry.cache_write_1h",
                SessionTokenType::Output => "entry.output",
            };
            format!("('{}', toInt64(ifNull({tokens}, 0)))", kind.as_str())
        })
        .collect::<Vec<_>>()
        .join(", ");
    let own_place =
        |line: &str| format!("if({line}.session_id = tree.root, {line}.source_offset, NULL)");
    let listed = format!(
        "SELECT tree.root AS session_id, call.ts AS at, {call_place} AS own_place, \
            ifNull(entry.model, ifNull(call.served_model, ifNull(call.requested_model, ''))) AS model, \
            count.1 AS type, count.2 AS tokens, 0 AS is_refused \
         FROM ({calls}) AS call \
         INNER JOIN ({TREE}) AS tree ON tree.member = call.session_id \
         LEFT JOIN ({call_end}) AS call_end ON call_end.call_id = call.event_id \
         LEFT JOIN ({iterations}) AS iterations ON iterations.call_id = call.event_id \
         ARRAY JOIN if(empty(iterations.lines), \
            [CAST((0, NULL, call.input_uncached, call.cache_read, call.cache_write_5m, \
                call.cache_write_1h, coalesce(call.output, call_end.output)), '{LINE_TYPE}')], \
            iterations.lines) AS entry \
         ARRAY JOIN [{counts}] AS count \
         UNION ALL \
         SELECT tree.root, record.ts, {record_place}, '', '', 0, 1 \
         FROM core_uncounted_record AS record \
         INNER JOIN ({TREE}) AS tree ON tree.member = record.session_id \
         WHERE {tenant_condition} AND record.session_id IN total_members AND reason = '{implausible}'",
        call_place = own_place("call"),
        record_place = own_place("record"),
        calls = calls_sql(tenant_condition, "session_id IN total_members"),
        call_end = call_end_sql(tenant_condition, "total_members"),
        iterations = iterations_sql(tenant_condition, "total_members"),
        implausible = UncountedReason::ImplausibleTokens.as_str(),
    );
    // A line of another file, a subagent's, has the place of the session's own call before it.
    format!(
        "SELECT listed_line.*, coalesce(own_place, own.source_offset, 0) AS place \
         FROM ({listed}) AS listed_line \
         ASOF LEFT JOIN (SELECT session_id, ts, source_offset FROM core_llm_call \
                WHERE {tenant_condition} AND session_id IN total_roots \
                AND source_offset IS NOT NULL) AS own \
            ON own.session_id = listed_line.session_id AND listed_line.at >= own.ts"
    )
}
