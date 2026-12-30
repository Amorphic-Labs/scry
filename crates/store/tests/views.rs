//! Tests of the records views and the readers' range settings against ClickHouse (`just test-int
//! scry-store`): every core view's contract, the readers' settings and dictionaries, and the
//! bounds and tenant of `links`, `errors` and `tool_calls`; `llm_calls` and `llm_usage_lines` are checked in
//! usage-cost's tests, which price their lines.

use chrono::{TimeZone as _, Utc};
use scry_query::{
    CompiledQuery, TENANT_SQL, TenantCondition, TimeRange, codex_tool_call_facets_sql,
    tenant_and_range_sql, tool_call_status_sql,
};
use scry_schema::TenantId;
use scry_store::core_migrations;
use scry_store::test_util::{
    Bound, DedicatedDatabase, HttpClickHouse, ViewPushdown, assert_view_reads_are_bounded,
    assert_views_keep_their_contract, assert_views_read_only_their_tenant, id_literal as id,
    site_tenant, test_database,
};

/// A day the views' tests read.
fn day() -> TimeRange {
    let at = |d| {
        Utc.with_ymd_and_hms(2026, 1, d, 0, 0, 0)
            .single()
            .expect("a valid time")
    };
    TimeRange::new(at(1), at(2)).expect("a valid range")
}

/// `sql` over [`day`], read as no particular row type.
fn over_day(sql: &str) -> CompiledQuery<()> {
    CompiledQuery::over(day(), sql, Vec::new())
}

/// `sql` with no range, read as no particular row type.
fn unranged(sql: &str) -> CompiledQuery<()> {
    CompiledQuery::new(sql, Vec::new())
}

#[test]
#[ignore = "needs the services"]
fn every_core_view_keeps_the_records_views_contract() {
    assert_views_keep_their_contract(&HttpClickHouse::connect());
}

// The readers set the range per query, from the URL or a `SETTINGS` clause, and nothing else.
#[test]
#[ignore = "needs the services"]
fn the_readers_set_the_range_and_no_other_setting() {
    let reader = HttpClickHouse::connect().as_feature_reader();
    let range = day();
    assert_eq!(
        reader.fetch(&over_day(
            "SELECT getSetting('SQL_scry_from'), getSetting('SQL_scry_to')"
        )),
        [format!("{}\t{}", range.start_ns(), range.end_ns())]
    );
    assert_eq!(
        reader.fetch(&unranged(
            "SELECT getSetting('SQL_scry_from'), getSetting('SQL_scry_to') \
             SETTINGS SQL_scry_from = '1', SQL_scry_to = '2'"
        )),
        ["1\t2"]
    );
    let other = TenantId::from_uuid(uuid::Uuid::from_u128(7));
    for setting in [
        format!("SQL_scry_tenant = '{other}'"),
        "max_execution_time = 1".to_owned(),
        "use_query_cache = 1".to_owned(),
    ] {
        let text = reader.refusal(&unranged(&format!("SELECT 1 SETTINGS {setting}")));
        assert!(
            text.contains("(READONLY)") || text.contains("(SETTING_CONSTRAINT_VIOLATION)"),
            "{setting}: {text}"
        );
    }
}

// A view the readers read looks prices up and reads the model rules whole, so both readers may
// read and call every dictionary, none of which holds a tenant's rows.
#[test]
#[ignore = "needs the services"]
fn both_readers_read_and_call_every_dictionary() {
    let ch = HttpClickHouse::connect();
    let database = test_database();
    let mut both = [database.reader_user(), database.feature_user()];
    both.sort_unstable();
    let dictionaries = ch.json_rows(
        "SELECT name FROM system.dictionaries WHERE database = currentDatabase()",
        &[],
    );
    assert!(
        !dictionaries.is_empty(),
        "the migrations create dictionaries"
    );
    for dictionary in dictionaries {
        let name = dictionary["name"].as_str().expect("a name");
        for access in ["SELECT", "dictGet"] {
            assert_eq!(ch.granted(name, access), both, "{name}: {access}");
        }
    }
}

// An install whose earlier runner gave `monitor_runs` a row policy loses it on its next migration.
#[test]
#[ignore = "needs the services"]
fn the_migrations_drop_a_row_policy_left_on_a_view() {
    let database = DedicatedDatabase::new("view-policy");
    let ch = HttpClickHouse::migrated((*database).clone(), &[core_migrations()], site_tenant());
    let policies = || {
        ch.run(
            "SELECT count() FROM system.row_policies \
             WHERE database = currentDatabase() AND table = 'monitor_runs'",
            &[],
        )
    };
    ch.run(
        &format!(
            "CREATE ROW POLICY {}_tenant ON {}.monitor_runs USING 1 TO {}",
            *database,
            *database,
            database.reader_user()
        ),
        &[],
    );
    assert_eq!(policies().trim(), "1");

    HttpClickHouse::migrated((*database).clone(), &[core_migrations()], site_tenant());
    assert_eq!(policies().trim(), "0");
}

/// Writes `tenant`'s model call in [`day`] with its session and turn, the session's link batch
/// with a `tier_of` link, a link batch of a session with no call, and a call the day before and
/// one the day after, whose sessions and turns each have a link batch.
fn write_links(ch: &HttpClickHouse, tenant: TenantId) {
    let (call, session, turn, facet, quiet) = (id(1), id(2), id(3), id(4), id(5));
    let (earlier_call, earlier_session, earlier_turn) = (id(11), id(12), id(13));
    let (later_call, later_session, later_turn) = (id(7), id(8), id(9));
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, session_id, turn_id) VALUES \
             ('{tenant}', {call}, '2026-01-01 00:10:00', {session}, {turn}), \
             ('{tenant}', {earlier_call}, '2025-12-31 23:50:00', {earlier_session}, \
              {earlier_turn}), \
             ('{tenant}', {later_call}, '2026-01-02 00:10:00', {later_session}, {later_turn})"
        ),
        &[],
    );
    let batch = |unit: &str| {
        format!("('{tenant}', 'codex.tier', 1, {unit}, 1, 1, {unit}, 'batch', {unit}, NULL)")
    };
    ch.run(
        &format!(
            "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, \
             unit_version, unit_digest, kind, child_event_id, parent_event_id) VALUES \
             {}, ('{tenant}', 'codex.tier', 1, {session}, 1, 1, {session}, 'tier_of', {facet}, \
             {call}), {}, {}, {}, {}, {}",
            batch(&session),
            batch(&quiet),
            batch(&earlier_session),
            batch(&earlier_turn),
            batch(&later_session),
            batch(&later_turn)
        ),
        &[],
    );
}

/// Writes `tenant`'s failed request in [`day`] and one the day after.
fn write_errors(ch: &HttpClickHouse, tenant: TenantId) {
    ch.run(
        &format!(
            "INSERT INTO core_error (tenant_id, event_id, ts, stream, session_id, is_cost_unknown) \
             VALUES ('{tenant}', {}, '2026-01-01 00:10:00', 'codex.rollout', {}, true), \
             ('{tenant}', {}, '2026-01-02 00:10:00', 'codex.rollout', {}, false)",
            id(1),
            id(2),
            id(3),
            id(2)
        ),
        &[],
    );
}

/// Writes `tenant`'s tool call in [`day`], whose end, saying `unknown` as a Codex model-level
/// call's does, lands the day after with its item saying `error`, a code-mode `exec` call in it
/// whose end says `unknown` and whose cell says `error`, and one the day after.
fn write_tool_calls(ch: &HttpClickHouse, tenant: TenantId) {
    ch.run(
        &format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, start_time, \
             name, kind, arguments_digest) VALUES \
             ('{tenant}', {}, '2026-01-01 00:10:00', 'codex.rollout', {}, '2026-01-01 00:10:00', \
             'exec_command', 'builtin', 7), \
             ('{tenant}', {}, '2026-01-02 00:10:00', 'codex.rollout', {}, '2026-01-02 00:10:00', \
             'exec_command', 'builtin', NULL), \
             ('{tenant}', {}, '2026-01-01 00:30:00', 'codex.rollout', {}, '2026-01-01 00:30:00', \
             'exec', 'builtin', NULL)",
            id(1),
            id(2),
            id(3),
            id(2),
            id(4),
            id(2)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, \
             end_time, status) VALUES ('{tenant}', {}, '2026-01-02 00:20:00', 'codex.rollout', \
             {}, '2026-01-02 00:20:00', 'unknown'), ('{tenant}', {}, '2026-01-01 00:40:00', \
             'codex.rollout', {}, '2026-01-01 00:40:00', 'unknown')",
            id(1),
            id(2),
            id(4),
            id(2)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_codex_tool_call_item (tenant_id, event_id, ts, stream, session_id, \
             end_time, status) VALUES ('{tenant}', {}, '2026-01-02 00:20:00', 'codex.rollout', \
             {}, '2026-01-02 00:20:00', 'error')",
            id(1),
            id(2)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_codex_tool_call_cell (tenant_id, event_id, ts, stream, session_id, \
             cell_id, role, status) VALUES ('{tenant}', {}, '2026-01-01 00:40:00', 'codex.otel', \
             {}, '1', 'exec', 'error')",
            id(4),
            id(2)
        ),
        &[],
    );
}

#[test]
#[ignore = "needs the services"]
fn the_tool_calls_view_reads_the_days_calls_with_their_ends_items_and_cells_whenever_they_landed() {
    assert_view_reads_are_bounded(
        &[core_migrations()],
        &[ViewPushdown {
            view: "tool_calls",
            write: write_tool_calls,
            reads: &[
                ("core_tool_call", Bound::Range),
                ("core_tool_call_end", Bound::Key("event_id")),
                ("core_codex_tool_call_item", Bound::Key("event_id")),
                ("core_codex_tool_call_cell", Bound::Key("event_id")),
            ],
            tenant_only: &[],
        }],
    );
    assert_views_read_only_their_tenant(&[core_migrations()], &[("tool_calls", write_tool_calls)]);
    let ch = HttpClickHouse::connect();
    let tenant = ch.new_tenant();
    write_tool_calls(&ch, tenant);
    let reader = ch.reading(tenant);
    let calls = reader.fetch(&over_day(
        "SELECT lower(hex(tool_call_id)), arguments_digest, end_time, status FROM tool_calls \
         ORDER BY tool_call_id",
    ));
    assert_eq!(
        calls,
        [
            format!(
                "{:032x}\t0000000000000007\t2026-01-02 00:20:00.000000000\terror",
                1
            ),
            format!("{:032x}\t\\N\t2026-01-01 00:40:00.000000000\terror", 4),
        ]
    );
    // The view writes the status rule out in its own SQL, so it must read what the shared one does.
    let shared = reader.fetch(&over_day(&format!(
        "SELECT lower(hex(call.event_id)), {status} FROM core_tool_call AS call \
         LEFT JOIN (SELECT event_id AS ended_call, toNullable(any(status)) AS status \
            FROM core_tool_call_end WHERE {TENANT_SQL} GROUP BY ended_call) AS ending \
            ON ending.ended_call = call.event_id \
         LEFT JOIN {facets} AS facets ON facets.facet_call = call.event_id \
         WHERE {calls} \
         ORDER BY call.event_id",
        calls = tenant_and_range_sql(),
        status = tool_call_status_sql("facets", "ending.status", "call.status"),
        facets = codex_tool_call_facets_sql(TenantCondition::Setting, "true"),
    )));
    assert_eq!(
        shared,
        calls
            .iter()
            .map(|call| {
                let fields: Vec<_> = call.split('\t').collect();
                format!("{}\t{}", fields[0], fields[3])
            })
            .collect::<Vec<_>>()
    );
}

#[test]
#[ignore = "needs the services"]
fn the_links_view_reads_the_links_of_the_days_calls_units_only() {
    assert_view_reads_are_bounded(
        &[core_migrations()],
        &[ViewPushdown {
            view: "links",
            write: write_links,
            // The calls whose units bound the read build a set, whose own read the plan doesn't
            // show.
            reads: &[("core_link", Bound::Key("unit"))],
            tenant_only: &[],
        }],
    );
    assert_views_read_only_their_tenant(&[core_migrations()], &[("links", write_links)]);
}

#[test]
#[ignore = "needs the services"]
fn the_errors_view_reads_the_days_errors_only() {
    assert_view_reads_are_bounded(
        &[core_migrations()],
        &[ViewPushdown {
            view: "errors",
            write: write_errors,
            reads: &[("core_error", Bound::Range)],
            tenant_only: &[],
        }],
    );
    assert_views_read_only_their_tenant(&[core_migrations()], &[("errors", write_errors)]);
}

// A unit's current links are its newest batch, and a unit with no call in the range has none,
// whether its calls fall before the range or after it. Read as the test user, past every row
// policy, so the view's own conditions keep another tenant's batches out: one that shares the
// unit and the insert's block, and a newer one that would otherwise be the unit's newest.
#[test]
#[ignore = "needs the services"]
fn the_links_view_holds_the_newest_batch_of_each_unit_of_the_days_calls() {
    let ch = HttpClickHouse::connect();
    let (tenant, other) = (ch.new_tenant(), ch.new_tenant());
    write_links(&ch, tenant);
    // A later generation of the session's batch, whose link replaces the first one's.
    ch.run(
        &format!(
            "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, \
             unit_version, unit_digest, kind, child_event_id, parent_event_id) VALUES \
             ('{tenant}', 'codex.tier', 1, {session}, 2, 1, {session}, 'batch', {session}, NULL), \
             ('{tenant}', 'codex.tier', 1, {session}, 2, 1, {session}, 'tier_of', {}, {}), \
             ('{other}', 'codex.tier', 1, {session}, 2, 1, {session}, 'batch', {session}, NULL), \
             ('{other}', 'codex.tier', 1, {session}, 2, 1, {session}, 'tier_of', {}, {})",
            id(6),
            id(1),
            id(10),
            id(1),
            session = id(2),
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, \
             unit_version, unit_digest, kind, child_event_id, parent_event_id) VALUES \
             ('{other}', 'codex.tier', 1, {session}, 3, 1, {session}, 'batch', {session}, NULL)",
            session = id(2),
        ),
        &[],
    );
    let links = ch.reading(tenant).fetch(&over_day(
        "SELECT kind, lower(hex(child_event_id)) FROM links ORDER BY ALL",
    ));
    assert_eq!(
        links,
        [format!("batch\t{:032x}", 2), format!("tier_of\t{:032x}", 6)]
    );
}
