//! Link health: the records of the unlinked-rows, raw-line read fallback and unresolved tail hash
//! metrics, the units relinked that `/api/v0/pipeline/links` reports, and the current-link reads
//! other modules build on. Only this crate reads `core_link`.

use scry_schema::{
    CLAUDE_CODE_ATTACHMENT_TYPE, CLAUDE_CODE_RUN_HASH_LINKER, EdgeKind, HashKind, LinkerId,
    MarkKind, Relation, TenantId,
};

use crate::metric::{TENANT_SQL, tenant_and_range_sql};
use crate::{
    CompiledQuery, TenantCondition, stored_call_lines_without_person_sql, ts_in_range_sql,
};

/// The units of `tenant` relinked after late rows, per linker, compiled for `scry-store` to run.
///
/// It outputs `linker` and `units`. A unit counts when its batches at its newest `linker_version`
/// read different row counts (`unit_version`), so passes that all read the same rows (the
/// backfill's after a version bump or a recreated table, a normalizer replay's) don't count it,
/// and a unit the backfill linked while still open counts once more rows arrive.
pub fn relinked_units_query(tenant: TenantId) -> CompiledQuery<RelinkedCount> {
    CompiledQuery::new(
        RELINKED_SQL.to_owned(),
        vec![TenantCondition::param(tenant)],
    )
}

/// The records of a metric of rows that should be the child of a link and have none.
///
/// One row per row of the query's range that should be the child of an edge of some kind and has
/// no current link of that kind, as `tenant_id`, `ts` (the row's), `sample` (its `event_id`) and
/// `kind` (the edge kind, such as `attempt_of`). It reads the tenant and range from the settings
/// ([`tenant_and_range_sql`]); `delegate`, whose expected rows no core table tells, and
/// `run_start`, whose health [`unresolved_tail_hashes_sql`] reads, have none.
///
/// A current link is a row of the newest batch per (`linker`, `unit`): the highest
/// (`linker_version`, `generation`), ties broken by `_block_number`.
pub fn unlinked_rows_sql() -> String {
    let expected = EdgeKind::ALL
        .iter()
        .filter_map(|&kind| Some((kind, expected_children_sql(kind)?)))
        .map(|(kind, expected)| {
            format!("SELECT tenant_id, ts, event_id, '{kind}' AS edge_kind FROM ({expected})")
        })
        .collect::<Vec<_>>()
        .join(" UNION ALL ");
    // The join holds only the links of an expected row, found by child alone, whose fixed width
    // compares faster than a tuple with the kind; the join checks the kind. A join rather than
    // `NOT IN`, so the plan shows the links' read.
    // shortcut: it groups the newest batch of every unit of the tenant, 139 MiB of a reader's
    // 1 GB at 208,000 units; past about a million, filter that read by the expected rows' units.
    format!(
        "SELECT expected.tenant_id AS tenant_id, expected.ts AS ts, expected.event_id AS sample, \
            toNullable(expected.edge_kind) AS kind \
         FROM ({expected}) AS expected \
         LEFT ANTI JOIN (SELECT kind, child_event_id FROM ({links}) \
                WHERE child_event_id IN (SELECT event_id FROM ({expected}))) AS link \
            ON link.kind = expected.edge_kind AND link.child_event_id = expected.event_id",
        links = current_links_sql(TenantCondition::Setting, "1")
    )
}

/// The records of a metric of the raw-line reads the link loop took again without their read-time
/// window.
///
/// One row per current mark the loop left on a message of the query's range when the lines its
/// window read didn't stand for their range, as `tenant_id`, `ts` (the message's), `sample` (its
/// `event_id`) and `reason`: `not_contiguous` when they skipped a byte of the file, or lacked a
/// message's own record and failed the byte check too, `length_unknown` when a line's record
/// didn't tell its length, `record_mismatch` when the record kept at a message's offset wasn't its
/// own. It reads the tenant and range from the settings ([`tenant_and_range_sql`]); a raw-line
/// linker's unit is a turn, so the marks are read by the units of the range's messages' turns.
pub fn raw_line_read_fallbacks_sql() -> String {
    let in_range = tenant_and_range_sql();
    let (not_contiguous, length_unknown, record_mismatch) = (
        MarkKind::RawLinesNotContiguous,
        MarkKind::RawLinesLengthUnknown,
        MarkKind::RawLineRecordMismatch,
    );
    let turns = message_turns_sql(&in_range);
    let links = current_links_sql(TenantCondition::Setting, &format!("unit IN {turns}"));
    format!(
        "SELECT message.message_tenant AS tenant_id, message.message_ts AS ts, \
            message.event_id AS sample, \
            toNullable(multiIf(link.kind = '{not_contiguous}', 'not_contiguous', \
                link.kind = '{record_mismatch}', 'record_mismatch', 'length_unknown')) AS reason \
         FROM ({links}) AS link \
         INNER JOIN (SELECT event_id, any(tenant_id) AS message_tenant, min(ts) AS message_ts \
            FROM core_message WHERE {in_range} GROUP BY event_id) AS message \
            ON message.event_id = link.child_event_id \
         WHERE link.kind IN ('{not_contiguous}', '{length_unknown}', '{record_mismatch}')"
    )
}

/// The records of a metric of the tail hashes of Claude Code's request records that no stored row
/// resolves.
///
/// A hash resolves as the request reader resolves it: to a blob of the request's session, read
/// from its `core_claude_code_request_part` row so a reader without the content permission runs
/// the metric, or to a transcript line of its session, before the request's own, with that run hash whose
/// run is whole up to it ([`run_lines_sql`]'s `is_whole`). One row per such hash of a request attempt of the query's range, as `tenant_id`, `ts` (the
/// attempt's), `sample` (its `event_id`) and `reason`: `pending` while a turn of its session before
/// it has no run-hash batch yet, `over_bound` when a line before it was marked over the read
/// bound, else `not_found`. It reads the tenant and range from the settings
/// ([`tenant_and_range_sql`]).
pub fn unresolved_tail_hashes_sql() -> String {
    let in_range = tenant_and_range_sql();
    let bound = MarkKind::RunHashBound;
    // Every read goes by the attempts' sessions, which lead the keys, and the run-hash links by
    // the units of those sessions' turns.
    let sessions =
        format!("(SELECT session_id FROM core_claude_code_api_request WHERE {in_range})");
    let turns = message_turns_sql(&format!("{TENANT_SQL} AND session_id IN {sessions}"));
    let links = current_links_with_hash_sql(
        TenantCondition::Setting,
        &format!("linker = '{CLAUDE_CODE_RUN_HASH_LINKER}' AND unit IN {turns}"),
    );
    let messages = format!(
        "(SELECT event_id, any(session_id) AS message_session, \
            min(source_offset) AS message_offset, any(turn_id) AS message_turn \
         FROM core_message WHERE {TENANT_SQL} AND session_id IN {sessions} GROUP BY event_id)"
    );
    let lines = run_lines_sql(
        TenantCondition::Setting,
        &format!("session_id IN {sessions}"),
        &format!("unit IN {turns}"),
    );
    // Where in each session's file a line first waits for its turn's batch, or was marked over
    // the read bound.
    let pending = pending_from_sql(
        TenantCondition::Setting,
        &format!("session_id IN {sessions}"),
    );
    let over_bound = format!(
        "(SELECT message.message_session AS session_id, min(message.message_offset) AS from_offset \
         FROM ({links}) AS link INNER JOIN {messages} AS message \
            ON message.event_id = link.child_event_id \
         WHERE link.kind = '{bound}' GROUP BY session_id)"
    );
    // Each hash's earliest line whose run is whole up to it: a request resolves the hash to a run
    // only from a line before its own, as the request reader does.
    let whole = format!(
        "(SELECT session_id, hash, min(line_offset) AS from_offset FROM ({lines}) \
         WHERE is_whole GROUP BY session_id, hash)"
    );
    format!(
        "SELECT attempt.attempt_tenant AS tenant_id, attempt.attempt_ts AS ts, \
            attempt.attempt_id AS sample, \
            toNullable(multiIf(\
                attempt.attempt_offset > ifNull(pending.from_offset, 18446744073709551615), \
                'pending', \
                attempt.attempt_offset > ifNull(over_bound.from_offset, 18446744073709551615), \
                'over_bound', 'not_found')) AS reason \
         FROM (SELECT any(tenant_id) AS attempt_tenant, min(ts) AS attempt_ts, \
                event_id AS attempt_id, any(session_id) AS attempt_session, \
                argMax(tail, normalizer_version) AS attempt_tail, \
                argMax(source_offset, normalizer_version) AS attempt_offset \
            FROM core_claude_code_api_request WHERE {in_range} GROUP BY event_id) AS attempt \
         ARRAY JOIN attempt.attempt_tail AS tail_hash \
         LEFT JOIN ({pending}) AS pending ON pending.session_id = attempt.attempt_session \
         LEFT JOIN {over_bound} AS over_bound ON over_bound.session_id = attempt.attempt_session \
         LEFT JOIN {whole} AS whole \
            ON whole.session_id = attempt.attempt_session AND whole.hash = tail_hash \
         WHERE (attempt.attempt_session, tail_hash) NOT IN (\
                SELECT session_id, hash FROM core_claude_code_request_part \
                WHERE {TENANT_SQL} AND session_id IN {sessions} AND kind = 'blob') \
            AND ifNull(whole.from_offset, 18446744073709551615) >= attempt.attempt_offset"
    )
}

/// The turns of the `core_message` rows `row_condition` keeps, as a subquery.
///
/// A run-hash link's unit is its message's turn. `row_condition` is a SQL condition on
/// `core_message`'s columns, pasted in as written, holding only columns, subqueries, settings and
/// placeholders.
pub fn message_turns_sql(row_condition: &str) -> String {
    format!(
        "(SELECT DISTINCT assumeNotNull(turn_id) FROM core_message \
            WHERE {row_condition} AND turn_id IS NOT NULL)"
    )
}

/// Where in each session's file a line first waits for its turn's run-hash batch.
///
/// One row per session of the sessions `session_condition` keeps, of the tenant
/// `tenant_condition` keeps, that has a message whose turn has no run-hash batch yet, as
/// (`session_id`, `from_offset`), the least such message's offset. A request after it reads a
/// hash no stored line holds as `pending`, since that turn's lines may hold it once it settles.
/// `session_condition` is a SQL condition on `session_id`, pasted in as [`run_lines_sql`] takes
/// its own.
pub fn pending_from_sql(tenant_condition: TenantCondition, session_condition: &str) -> String {
    let turns = message_turns_sql(&format!("{tenant_condition} AND {session_condition}"));
    format!(
        "SELECT message_session AS session_id, min(message_offset) AS from_offset \
         FROM (SELECT any(session_id) AS message_session, \
                min(source_offset) AS message_offset, any(turn_id) AS message_turn \
            FROM core_message WHERE {tenant_condition} AND {session_condition} GROUP BY event_id) \
         WHERE message_turn IS NOT NULL AND assumeNotNull(message_turn) NOT IN (\
            SELECT unit FROM core_link WHERE {tenant_condition} \
                AND linker = '{CLAUDE_CODE_RUN_HASH_LINKER}' AND kind = 'batch' AND unit IN {turns}) \
         GROUP BY session_id"
    )
}

/// Each transcript line the run-hash linker linked, with whether its run is whole up to it.
///
/// One row per such line of the sessions `session_condition` keeps, in the units
/// `unit_condition` keeps, of the tenant `tenant_condition` keeps, as (`session_id`, `line`,
/// `line_offset`, `start`, `hash`, `is_whole`): its byte offset in its file, its run hash and its
/// run's first line.
///
/// A run is whole up to a line when each of its session's transcript lines of the run's role from
/// the run's first line through it, the first included, has its run-hash link to that first line:
/// so none between waits for its turn's batch or is linked to another run, and the request reader
/// shows every line Claude Code sent as that message. A transcript line here is a message row
/// with a file offset in the `user` or `assistant` role but an attachment's, the lines the linker
/// hashes. `session_condition` and `unit_condition` are SQL conditions on `session_id` and
/// `unit`, pasted in as written, holding only columns, subqueries, settings and placeholders.
pub fn run_lines_sql(
    tenant_condition: TenantCondition,
    session_condition: &str,
    unit_condition: &str,
) -> String {
    let (hash, start) = (HashKind::RunHash, EdgeKind::RunStart);
    let links = current_links_with_hash_sql(
        tenant_condition,
        &format!("linker = '{CLAUDE_CODE_RUN_HASH_LINKER}' AND {unit_condition}"),
    );
    // Each transcript line's place among its session's lines of its role, in file order.
    let positions = format!(
        "SELECT event_id, line_session AS session_id, line_offset, row_number() OVER (\
            PARTITION BY line_session, line_role ORDER BY line_offset, event_id) AS position \
         FROM (SELECT event_id, any(session_id) AS line_session, any(role) AS line_role, \
                min(source_offset) AS line_offset \
            FROM core_message WHERE {tenant_condition} AND {session_condition} \
                AND source_offset IS NOT NULL AND role IN ('user', 'assistant') \
                AND NOT mapContains(attributes, '{CLAUDE_CODE_ATTACHMENT_TYPE}') \
            GROUP BY event_id)"
    );
    // A run's lines in file order are whole up to a line when the first is its start and they
    // hold every place from the start's through the line's.
    format!(
        "SELECT session_id, line, message.line_offset AS line_offset, start, hash, \
            toBool(first_value(line) OVER run = start \
                AND position - first_value(position) OVER run + 1 = row_number() OVER run) \
                AS is_whole \
         FROM (SELECT child_event_id AS line, \
                assumeNotNull(anyIf(hash, kind = '{hash}')) AS hash, \
                assumeNotNull(anyIf(parent_event_id, kind = '{start}')) AS start \
            FROM ({links}) WHERE kind IN ('{hash}', '{start}') GROUP BY line \
            HAVING countIf(kind = '{hash}') > 0 AND countIf(kind = '{start}') > 0) AS linked \
         INNER JOIN ({positions}) AS message ON message.event_id = linked.line \
         WINDOW run AS (PARTITION BY session_id, start ORDER BY position)"
    )
}

/// The current link rows of the units `unit_condition` keeps, of the tenant `tenant_condition`
/// keeps, as (`kind`, `child_event_id`, `parent_event_id`).
///
/// The rows are the newest batch per (`linker`, `unit`). `unit_condition` is a SQL condition on
/// `unit`, such as `unit IN (…)`, or `1` for every unit, pasted into the SQL as written: it holds
/// only columns, subqueries, settings and placeholders, never a formatted value. A batch is one
/// insert, so its rows share one `_block_number`, which breaks ties between two batches of a
/// generation.
// The `links` view (`20261228105809_records_views.sql` in `scry-store`) copies this newest-batch
// rule, and an applied migration can't change, so a change to the rule adds a migration that
// replaces it.
pub fn current_links_sql(tenant_condition: TenantCondition, unit_condition: &str) -> String {
    current_link_rows_sql(
        "kind, child_event_id, parent_event_id",
        tenant_condition,
        unit_condition,
    )
}

/// [`current_links_sql`] with each row's `hash` too, as (`kind`, `child_event_id`,
/// `parent_event_id`, `hash`): set on a hash row, such as a [`HashKind::RunHash`](scry_schema::HashKind),
/// and null on every other one.
fn current_links_with_hash_sql(tenant_condition: TenantCondition, unit_condition: &str) -> String {
    current_link_rows_sql(
        "kind, child_event_id, parent_event_id, hash",
        tenant_condition,
        unit_condition,
    )
}

/// The `columns` of [`current_links_sql`]'s rows.
fn current_link_rows_sql(
    columns: &str,
    tenant_condition: TenantCondition,
    unit_condition: &str,
) -> String {
    format!(
        "SELECT {columns} FROM core_link \
         WHERE {tenant_condition} AND {unit_condition} \
         AND (linker, unit, linker_version, generation, _block_number) IN (\
         SELECT linker, unit, newest.1, newest.2, newest.3 FROM (\
         SELECT linker, unit, max((linker_version, generation, _block_number)) AS newest \
         FROM core_link WHERE {tenant_condition} AND {unit_condition} \
         AND kind = 'batch' GROUP BY linker, unit))"
    )
}

/// The `WITH` clause's scalar `name`, holding the links `links` selects, with
/// [`current_links_sql`]'s columns; [`links_from_scalar_sql`] reads it back.
///
/// A query that names a set of links more than once makes it a scalar, because ClickHouse inlines
/// a subquery at every place that names it.
pub fn links_scalar_sql(links: &str, name: &str) -> String {
    format!("(SELECT groupArray((kind, child_event_id, parent_event_id)) FROM ({links})) AS {name}")
}

/// The links the `WITH` clause's scalar `name` ([`links_scalar_sql`]) holds, with
/// [`current_links_sql`]'s columns.
pub fn links_from_scalar_sql(name: &str) -> String {
    format!(
        "SELECT link.1 AS kind, link.2 AS child_event_id, link.3 AS parent_event_id \
         FROM (SELECT arrayJoin({name}) AS link)"
    )
}

/// Per linker, the units whose batches at their newest `linker_version` read different row
/// counts (`unit_version`): a late row or late ancestor adds one, a backfill pass over the same
/// rows or a normalizer replay that rewrites them doesn't. A replay that yields fewer or more
/// rows than before still counts, and so does a unit the backfill linked while still open.
const RELINKED_SQL: &str = "SELECT linker, count() AS units FROM (\
    SELECT linker, unit, uniqExact(unit_version) AS reads FROM core_link \
    WHERE tenant_id = {tenant_id:UUID} AND kind = 'batch' \
    GROUP BY linker, unit, linker_version \
    ORDER BY linker_version DESC LIMIT 1 BY linker, unit) \
    WHERE reads > 1 GROUP BY linker ORDER BY linker";

/// The rows of the query's range that should be the child of an edge of `kind`, as `tenant_id`,
/// `ts` and `event_id`, reading the tenant and range from the settings; `None` when no core
/// table tells which rows should be.
fn expected_children_sql(kind: EdgeKind) -> Option<String> {
    let columns = "tenant_id, ts, event_id";
    let in_range = tenant_and_range_sql();
    let expected = match kind {
        // A session whose record didn't carry its root, below a parent. A fork is its own root.
        EdgeKind::RootSession => format!(
            "SELECT {columns} FROM core_session WHERE {in_range} \
             AND parent_session_id IS NOT NULL AND root_session_id IS NULL \
             AND ifNull(relation, '') != '{fork}'",
            fork = Relation::Fork.as_str()
        ),
        // A Claude Code attempt that no call names as its own: a failed attempt. An attempt and its
        // call are lines of one transcript, so calls are read by session.
        EdgeKind::AttemptOf => format!(
            "SELECT {columns} FROM core_claude_code_api_request AS attempt \
             LEFT ANTI JOIN (SELECT assumeNotNull(claude_code_api_request_id) AS attempt_id \
                    FROM core_llm_call WHERE {TENANT_SQL} \
                    AND claude_code_api_request_id IS NOT NULL AND session_id IN (\
                        SELECT session_id FROM core_claude_code_api_request WHERE {in_range})) \
                AS call ON call.attempt_id = attempt.event_id \
             WHERE {in_range}"
        ),
        // Every stored span of a Codex try; a flagged one stays unlinked.
        EdgeKind::SpanOf => {
            format!("SELECT {columns} FROM core_codex_llm_call_span WHERE {in_range}")
        }
        // A side model's facet, or one with no rollout, can itself be the published call. It needs
        // no link to another call.
        EdgeKind::TierOf => format!(
            "SELECT {columns} FROM core_llm_call_otel WHERE {in_range} \
             AND startsWith(stream, 'codex.') AND (session_id, event_id) NOT IN (\
                 SELECT session_id, llm_call_id FROM {lines} WHERE stream = 'codex.otel')",
            lines =
                stored_call_lines_without_person_sql(TenantCondition::Setting, &ts_in_range_sql())
        ),
        // A Codex inner command or a wait whose record didn't name its tool call.
        EdgeKind::ParentToolCall => format!(
            "SELECT {columns} FROM core_tool_call WHERE {in_range} \
             AND parent_event_id IS NULL AND startsWith(native_id, 'exec-') \
             UNION ALL SELECT {columns} FROM core_wait WHERE {in_range} \
             AND parent_event_id IS NULL"
        ),
        // A wait's end keyed on its own record, so under no wait's id. A wait can start any time
        // before its end, so waits are looked up by the ends' ids.
        EdgeKind::EndOf => format!(
            "SELECT {columns} FROM core_wait_end AS wait_end \
             LEFT ANTI JOIN (SELECT event_id AS wait_id FROM core_wait WHERE {TENANT_SQL} \
                    AND event_id IN (SELECT event_id FROM core_wait_end WHERE {in_range})) \
                AS wait ON wait.wait_id = wait_end.event_id \
             WHERE {in_range}"
        ),
        // Claude Code's OTel calls: only a compaction's summary request is one, and a try that
        // failed or was cancelled wrote no summary.
        EdgeKind::SummaryOf => format!(
            "SELECT {columns} FROM core_llm_call WHERE {in_range} \
             AND stream = 'claude-code.otel' AND status NOT IN ('error', 'cancelled')"
        ),
        // Only the orchestrator's own store knows which sessions it delegated. A line no rule can
        // hash needs no run start, so a run's health is the count of the tail hashes no stored row
        // resolves (`unresolved_tail_hashes_sql`).
        EdgeKind::Delegate | EdgeKind::RunStart => return None,
    };
    Some(expected)
}

/// Units one linker linked again after late rows, at one version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelinkedCount {
    /// The linker.
    pub linker: LinkerId,
    /// How many of its units it relinked after late rows.
    pub units: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "a ClickHouse placeholder, not a format argument"
    )]
    fn the_relinked_units_query_is_parameterized_by_tenant() {
        let tenant: TenantId = "00000000000000000000000000000001".parse().expect("a UUID");
        let query = relinked_units_query(tenant);
        let sql = query.sql();
        assert!(sql.contains("tenant_id = {tenant_id:UUID}"), "{sql}");
        assert!(!sql.contains(&tenant.to_string()), "{sql}");
        insta::assert_debug_snapshot!(query);
    }
}
