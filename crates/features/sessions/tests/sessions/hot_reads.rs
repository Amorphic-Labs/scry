//! Plan guards for the Session pages' hot reads: every read a query's `EXPLAIN` shows keeps to the
//! tenant and to the key that bounds it. A plan doesn't change with fixture volume, where a row
//! count on a small fixture can't tell a bounded read from a scan: one granule holds everything.
//!
//! ClickHouse runs a subquery whose set feeds a read's index, and a `WITH` scalar, while it plans
//! the query, and the plan then shows neither one's read, so only the reads the plan shows are
//! checked.

use scry_feature_sessions::{
    CostSessionRow, EdgeSessions, session_billing, session_exists, sessions_named, slow_tags,
    stored_tree, tool_call_parent, tool_content, turn_cost_associations, turn_cost_coverage,
    turn_cost_edge_sessions, turn_cost_launches, turn_cost_sessions, turn_costs,
};
use scry_query::CompiledQuery;
use scry_store::test_util::{assert_reads_apply_skip_index, assert_reads_are_keyed};

use super::*;

/// Writes rows of `tenant` to every table the hot reads' plans show: the list's roots, a child's
/// tool steps and their stored facts, session 31's steps of every kind, stored, with a hook
/// facet, a model call's iteration, a tool call's content and a message with its content, and a
/// stored slow threshold of each kind.
fn insert_hot_read_fixture(ch: &ClickHouse, tenant: TenantId) {
    insert_tool_filter_fixture(ch, tenant, ch.new_tenant());
    insert_session(
        ch,
        tenant,
        31,
        "2026-11-01 01:00:00",
        "codex.rollout",
        None,
        None,
    );
    insert_hook(ch, tenant, 31, "2026-11-01 01:00:00", "/work/hook");
    insert_steps(ch, tenant);
    insert_message(
        ch,
        tenant,
        31,
        3150,
        (Some(0), 5),
        None,
        "codex.rollout",
        Some(r#"[{"type":"text","text":"hi"}]"#),
    );
    store_steps(ch, tenant, session(31));
    store_sessions(ch, tenant, 400);
    let (s, call) = (id(31), id(3103));
    for insert in [
        format!(
            "INSERT INTO core_claude_code_llm_call_iteration (tenant_id, event_id, ts, stream, \
             session_id, parent_event_id, iteration, model, output) VALUES \
             ('{tenant}', {}, '2026-11-01 01:00:10', 'claude-code.transcript', {s}, {}, 1, \
              'unpriced-b', 1)",
            id(3190),
            id(3102)
        ),
        format!(
            "INSERT INTO core_content_tool_io (tenant_id, event_id, session_id, ts, stream, \
             normalizer_version, arguments, secrets) VALUES \
             ('{tenant}', {call}, {s}, '2026-11-01 01:00:00', 'codex.rollout', 1, 'ls', [])"
        ),
        format!(
            "INSERT INTO core_content_tool_results (tenant_id, event_id, session_id, ts, stream, \
             result) VALUES ('{tenant}', {call}, {s}, '2026-11-01 01:00:00', 'codex.rollout', 'ok')"
        ),
        // A plan reads a table with no parts as nothing, so the thresholds need rows, whatever
        // their values.
        format!(
            "INSERT INTO core_slow_threshold (tenant_id, day, linker_version, generation, kind, \
             harness, name, p95_ms, samples) VALUES \
             ('{tenant}', '2026-11-01', 1, 1, 'model', '', 'unpriced-b', 100, 20), \
             ('{tenant}', '2026-11-01', 1, 1, 'tool', 'codex', 'exec_command', 100, 20)"
        ),
    ] {
        ch.run(&insert, &[]);
    }
}

/// The list's page in `day()`, of a person's roots that `filter` keeps, sorted by `sort`.
fn list_page(filter: RootFilter, sort: RootSort) -> CompiledQuery<scry_feature_sessions::RootRow> {
    let order = RootOrder {
        sort,
        ..RootOrder::default()
    };
    ordered_root_page(RootPage::first(
        day(),
        Origin::Person,
        filter,
        order,
        day().end(),
        50,
    ))
}

#[test]
#[ignore = "needs the services"]
fn the_lists_reads_keep_to_the_tenant_and_a_tool_filters_roots() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_hot_read_fixture(&ch, tenant);
    let bash = RootFilter {
        tool: Some("builtin:Bash".parse().expect("a tool selector")),
        ..RootFilter::default()
    };
    // Unkeyed: the list reads every stored session of the tenant, with no `start` key range, once
    // for the page and twice more for a tree sort's roots and rollups.
    let page = list_page(RootFilter::default(), RootSort::Started);
    assert_reads_are_keyed(
        &ch,
        tenant,
        &page,
        &[("core_session_fact", "session_id", 1)],
    );
    let page = list_page(RootFilter::default(), RootSort::Cost);
    assert_reads_are_keyed(
        &ch,
        tenant,
        &page,
        &[("core_session_fact", "session_id", 3)],
    );
    // Unkeyed: a tool filter keys the page and the roots by the roots it keeps, but the tree
    // rollup still reads every stored session of the tenant.
    let page = list_page(bash.clone(), RootSort::Cost);
    assert_reads_are_keyed(
        &ch,
        tenant,
        &page,
        &[("core_session_fact", "session_id", 1)],
    );
    let facets = root_facets(day(), Origin::Person, &bash);
    assert_reads_are_keyed(
        &ch,
        tenant,
        &facets,
        &[("core_session_fact", "session_id", 0)],
    );
}

#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
fn a_session_exists_for_a_session_row_or_a_codex_billing_facet_alone() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let ts = "2026-11-01 01:00:00";
    insert_session(&ch, tenant, 1, ts, "codex.rollout", None, None);
    insert_billing(&ch, tenant, 2, ts);
    insert_hook(&ch, tenant, 3, ts, "/work/hook");
    insert_billing(&ch, ch.new_tenant(), 4, ts);
    ch.run(
        "INSERT INTO core_session_billing (tenant_id, event_id, ts, stream) \
         SELECT {tenant_id:UUID}, unhex({session:String}), \
             fromUnixTimestamp64Nano({ts_ns:Int64}, 'UTC'), 'claude-code.otel'",
        &[
            ("tenant_id", tenant.to_string()),
            ("session", session(5).to_string()),
            ("ts_ns", instant_ns(0)),
        ],
    );
    let rows = |n| ch.fetch_rows(&session_exists(tenant, session(n))).len();
    assert_eq!([1, 2, 3, 4, 5, 6].map(rows), [1, 1, 0, 0, 0, 0]);
    insert_billing(&ch, tenant, 1, ts);
    assert_eq!(rows(1), 1);
}

#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
fn a_start_finds_the_sessions_whose_id_or_own_id_begins_with_it() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let other = ch.new_tenant();
    for (owner, n, own_id) in [
        (tenant, 0xa1, "0197c0de-aaaa"),
        // Each of a session's rows repeats its own id.
        (tenant, 0xa1, "0197c0de-aaaa"),
        (tenant, 0xa2, "0197c0de-bbbb"),
        (tenant, 0xa3, "0197c0de"),
        (tenant, 0xa4, "50%_off"),
        (other, 0xa5, "0197c0de-cccc"),
    ] {
        ch.run(
            "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness, native_id) \
             SELECT {tenant_id:UUID}, unhex({session:String}), \
                fromUnixTimestamp64Nano({ts_ns:Int64}, 'UTC'), 'codex.rollout', 'codex', \
                {own_id:String}",
            &[
                ("tenant_id", owner.to_string()),
                ("session", session(n).to_string()),
                ("ts_ns", instant_ns(0)),
                ("own_id", own_id.to_owned()),
            ],
        );
    }
    let named = |start: &str| -> Vec<SessionId> {
        ch.fetch_rows(&sessions_named(tenant, start))
            .into_iter()
            .map(|row| row.id)
            .collect()
    };
    // The one whose whole own id it is comes first.
    assert_eq!(named("0197c0de"), [0xa3, 0xa1, 0xa2].map(session));
    assert_eq!(named("0197c0de-a"), [session(0xa1)]);
    let hex = session(0xa2).to_string();
    assert_eq!(named(&hex), [session(0xa2)]);
    assert_eq!(named(&hex.to_uppercase()), [session(0xa2)]);
    // A start is text, never a pattern.
    assert_eq!(named("50%_"), [session(0xa4)]);
    assert_eq!(named("%"), []);
}

#[test]
#[ignore = "needs the services"]
fn the_timelines_first_screen_reads_keep_to_its_session() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_hot_read_fixture(&ch, tenant);
    assert_reads_are_keyed(
        &ch,
        tenant,
        &session_exists(tenant, session(31)),
        &[
            ("core_session", "event_id", 0),
            ("core_session_billing", "event_id", 0),
        ],
    );
    let roots = session_roots(tenant, &[session(31)]);
    assert_reads_are_keyed(
        &ch,
        tenant,
        &roots,
        &[
            ("core_session", "event_id", 0),
            ("core_session_billing", "event_id", 0),
            ("core_session_hook", "event_id", 0),
            ("core_link", "unit", 0),
        ],
    );
    let steps = step_page(tenant, session(31), None, 100);
    assert_reads_are_keyed(
        &ch,
        tenant,
        &steps,
        &[("core_session_step", "session_id", 0)],
    );
    let costs = call_costs(tenant, session(31));
    assert_reads_are_keyed(
        &ch,
        tenant,
        &costs,
        &[("core_llm_call_line", "session_id", 0)],
    );
    let tags = slow_tags(tenant, session(31));
    assert_reads_are_keyed(
        &ch,
        tenant,
        &tags,
        &[
            ("core_llm_call_line", "session_id", 0),
            ("core_session_step", "session_id", 0),
            ("core_slow_threshold", "day", 0),
        ],
    );
}

#[test]
#[ignore = "needs the services"]
fn the_cost_tabs_reads_keep_to_their_sessions() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_hot_read_fixture(&ch, tenant);
    let sessions = [session(31)];
    // Unkeyed: the tree's members are read by `session_id` or `root_session_id`, and the `OR`
    // leaves one read of every stored session of the tenant.
    let members = turn_cost_sessions(tenant, &sessions);
    assert_reads_are_keyed(
        &ch,
        tenant,
        &members,
        &[("core_session_fact", "session_id", 1)],
    );
    // The sessions that launched or were delegated by the selected ones are found by the child
    // they name, which neither table's key holds, so each read applies its column's index.
    let edge_sessions = turn_cost_edge_sessions(tenant, &sessions);
    assert_reads_are_keyed(
        &ch,
        tenant,
        &edge_sessions,
        &[
            ("core_session_step", "session_id", 1),
            ("core_link", "unit", 1),
        ],
    );
    let plan = ch.reading(tenant).explain(&edge_sessions);
    assert_reads_apply_skip_index(&plan, "core_session_step", "spawned_session_id_idx");
    assert_reads_apply_skip_index(&plan, "core_link", "parent_event_id_idx");
    let associations = turn_cost_associations(tenant, &EdgeSessions::new(&sessions, &[]));
    assert_reads_are_keyed(
        &ch,
        tenant,
        &associations,
        &[
            ("core_session_step", "session_id", 0),
            ("core_codex_tool_call_item", "session_id", 0),
            ("core_link", "unit", 0),
        ],
    );
    let agent = CostSessionRow {
        id: session(32),
        root_id: session(31),
        parent_id: Some(session(31)),
        spawned_by: Some(message(3103)),
    };
    let launches = turn_cost_launches(tenant, &[agent]);
    assert_reads_are_keyed(
        &ch,
        tenant,
        &launches,
        &[("core_session_step", "session_id", 0)],
    );
    let costs = turn_costs(tenant, &sessions);
    assert_reads_are_keyed(
        &ch,
        tenant,
        &costs,
        &[
            ("core_llm_call_line", "session_id", 0),
            ("core_claude_code_llm_call_iteration", "session_id", 0),
        ],
    );
    let coverage = turn_cost_coverage(tenant, &sessions);
    assert_reads_are_keyed(
        &ch,
        tenant,
        &coverage,
        &[
            ("core_session_fact", "session_id", 0),
            ("core_link", "unit", 0),
        ],
    );
}

#[test]
#[ignore = "needs the services"]
fn tool_contents_reads_keep_to_its_session() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_hot_read_fixture(&ch, tenant);
    let parent = tool_call_parent(tenant, session(31), message(3103));
    assert_reads_are_keyed(&ch, tenant, &parent, &[("core_link", "unit", 0)]);
    let content = tool_content(tenant, session(31), message(3103), Some(message(3102)));
    assert_reads_are_keyed(
        &ch,
        tenant,
        &content,
        &[
            ("core_tool_call", "session_id", 0),
            ("core_content_tool_io", "session_id", 0),
            ("core_content_tool_results", "session_id", 0),
            ("core_tool_call_shell", "session_id", 0),
        ],
    );
}

#[test]
#[ignore = "needs the services"]
fn the_headers_reads_keep_to_its_session() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_hot_read_fixture(&ch, tenant);
    // Unkeyed: the tree's facts and their people each read every stored session of the tenant by
    // `root_session_id`, which the table's key doesn't hold. The tenant's host names are a scalar
    // subquery, which runs while the query is planned, so the plan shows no read of `core_host`.
    let tree = stored_tree(tenant, session(31));
    assert_reads_are_keyed(
        &ch,
        tenant,
        &tree,
        &[("core_session_fact", "session_id", 2)],
    );
    let versions = normalizer_versions(tenant, session(31));
    assert_reads_are_keyed(
        &ch,
        tenant,
        &versions,
        &[
            ("core_session", "event_id", 0),
            ("core_session_billing", "event_id", 0),
            ("core_turn", "session_id", 0),
            ("core_llm_call", "session_id", 0),
            ("core_llm_call_otel", "session_id", 0),
            ("core_tool_call", "session_id", 0),
            ("core_message", "session_id", 0),
        ],
    );
    let billing = session_billing(tenant, session(31));
    assert_reads_are_keyed(
        &ch,
        tenant,
        &billing,
        &[("core_session_billing", "event_id", 0)],
    );
}

#[test]
#[ignore = "needs the services"]
fn the_messages_pages_reads_keep_to_its_session() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_hot_read_fixture(&ch, tenant);
    let page = TranscriptPage {
        tenant,
        session: session(31),
        after: None,
        skip: 0,
        limit: 101,
    };
    assert_reads_are_keyed(
        &ch,
        tenant,
        &page.messages(),
        &[("core_content_messages", "session_id", 0)],
    );
    assert_reads_are_keyed(
        &ch,
        tenant,
        &page.results(),
        &[("core_content_tool_results", "session_id", 0)],
    );
    let calls = tool_call_ids(tenant, session(31));
    assert_reads_are_keyed(&ch, tenant, &calls, &[("core_tool_call", "session_id", 0)]);
}
