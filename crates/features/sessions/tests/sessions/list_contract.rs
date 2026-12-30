//! Global list ordering over authoritative synthetic stored facts.

use super::*;

fn clock() -> DateTime<Utc> {
    at("2026-11-01T01:10:00Z")
}

/// Five roots, including a background root, and an out-of-range child with large counters.
/// Deliberately seed the stored facts rather than introducing unrelated normalization inputs.
fn fixture(ch: &ClickHouse, tenant: TenantId) {
    ch.run(
        &format!(
            "INSERT INTO core_session_fact (tenant_id, session_id, root_session_id, harness, \
             start, title, models, git_repository_url, turn_count, tool_call_count, \
             output, included_nano_usd, unpriced_line_count, error_count, is_background, \
             llm_call_count, end_status, last_activity_at, end, cwd) VALUES \
             ('{tenant}', {one}, {one}, 'codex', '2026-11-01 01:00:00.000000001', \
              'Alpha', ['zeta'], 'https://GITHUB.com/Org/Repo.git/', 4, 1, 1, 0, 2, 1, \
              false, 1, NULL, '2026-11-01 01:09:00', NULL, '/work/one'), \
             ('{tenant}', {two}, {two}, 'claude-code', '2026-11-01 01:00:00.000000002', \
              'Beta', ['alpha'], NULL, 2, 5, 5, 1, 0, 5, false, 1, 'ok', \
              '2026-11-01 01:02:00', '2026-11-01 01:01:00', '/work/two'), \
             ('{tenant}', {three}, {three}, 'codex', '2026-11-01 01:00:00.000000003', \
              'Alpha', [], 'git@github.com:org/repo.git', 3, 3, 3, 100, 1, 3, false, \
              1, NULL, NULL, NULL, '/another/worktree'), \
             ('{tenant}', {four}, {four}, 'claude-code', '2026-11-01 01:00:00.000000003', \
              NULL, [], 'git://other.example/Org/Repo', 1, 0, 0, 0, 0, 0, false, 1, \
              NULL, '2026-11-01 01:04:00', NULL, '/work/four'), \
             ('{tenant}', {five}, {five}, 'codex', '2026-11-01 01:00:00.000000005', \
              '100%_ [x].', ['alpha'], 'ssh://git@zeta.example:2222/team/Repo.git', \
              0, 2, 2, 0, 1, 2, true, 1, NULL, '2026-11-01 01:11:00', NULL, NULL), \
             ('{tenant}', {child}, {one}, 'codex', '2026-10-31 23:50:00', NULL, \
              ['child-only-model'], 'https://child.example/ignored', 100, 10, 10, 90, \
              0, 10, false, 1, 'ok', '2026-11-01 01:30:00', '2026-11-01 01:20:00', NULL)",
            one = id(1),
            two = id(2),
            three = id(3),
            four = id(4),
            five = id(5),
            child = id(11),
        ),
        &[],
    );
    // Spread the child's totals across every bucket, and give a zero-error root many failed
    // and denied tools. Neither a one-bucket sum nor treating failed tools as errors is valid.
    ch.run(
        &format!(
            "INSERT INTO core_session_fact SELECT * REPLACE (toUInt64(2) AS generation, \
         toUInt64(2) AS input_uncached, toUInt64(2) AS cache_read, toUInt64(2) AS cache_write_5m, \
         toUInt64(2) AS cache_write_1h, toUInt64(2) AS output, toUInt64(10) AS included_nano_usd, \
         toUInt64(20) AS overflow_nano_usd, toUInt64(30) AS metered_nano_usd, \
         toUInt64(30) AS unknown_nano_usd) FROM core_session_fact FINAL \
         WHERE tenant_id = '{tenant}' AND session_id = {}",
            id(11)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_session_fact SELECT * REPLACE (toUInt64(2) AS generation, \
         toUInt64(99) AS failed_tool_call_count, toUInt64(99) AS denied_tool_call_count) \
         FROM core_session_fact FINAL WHERE tenant_id = '{tenant}' AND session_id = {}",
            id(4)
        ),
        &[],
    );
}

fn read(
    ch: &ClickHouse,
    tenant: TenantId,
    order: RootOrder,
    filter: RootFilter,
    after: Option<RootCursor>,
    limit: u32,
) -> Vec<scry_feature_sessions::RootRow> {
    let first = page(order, filter, limit);
    let page = match after {
        Some(cursor) => first
            .continued(cursor, tenant)
            .expect("a cursor of this list"),
        None => first,
    };
    ch.reading(tenant).fetch_rows(&ordered_root_page(page))
}

fn page(order: RootOrder, filter: RootFilter, limit: u32) -> RootPage {
    RootPage::first(day(), Origin::All, filter, order, clock(), limit)
}

/// `row`'s position on an unfiltered page in `order`.
fn cursor(row: &scry_feature_sessions::RootRow, order: RootOrder, tenant: TenantId) -> RootCursor {
    row.cursor(&page(order, RootFilter::default(), 1), tenant)
}

#[test]
#[ignore = "needs the services"]
fn all_twelve_root_sorts_page_globally_in_both_directions() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    fixture(&ch, tenant);
    // Expected orders are independent of query implementation, including null-last keys,
    // nanosecond starts, descending id ties, own turns and whole-life child aggregates.
    let cases = [
        (RootSort::Status, [2, 5, 4, 3, 1], [5, 4, 3, 1, 2]),
        (RootSort::Title, [5, 3, 1, 2, 4], [2, 3, 1, 5, 4]),
        (RootSort::Harness, [4, 2, 5, 3, 1], [5, 3, 1, 4, 2]),
        (RootSort::Model, [5, 2, 1, 4, 3], [1, 5, 2, 4, 3]),
        (RootSort::Project, [3, 1, 4, 5, 2], [5, 4, 3, 1, 2]),
        (RootSort::Started, [1, 2, 4, 3, 5], [5, 4, 3, 2, 1]),
        (RootSort::Duration, [3, 2, 4, 5, 1], [1, 5, 4, 2, 3]),
        (RootSort::Turns, [5, 4, 2, 3, 1], [1, 3, 2, 4, 5]),
        (RootSort::Tools, [4, 5, 3, 2, 1], [1, 2, 3, 5, 4]),
        (RootSort::Tokens, [4, 5, 3, 2, 1], [1, 2, 3, 5, 4]),
        (RootSort::Cost, [4, 2, 1, 3, 5], [3, 1, 2, 4, 5]),
        (RootSort::Errors, [4, 5, 3, 2, 1], [1, 2, 3, 5, 4]),
    ];
    for (sort, ascending, descending) in cases {
        for (direction, expected) in [
            (SortDirection::Asc, ascending),
            (SortDirection::Desc, descending),
        ] {
            let order = RootOrder {
                sort,
                direction,
                ..RootOrder::default()
            };
            let mut after = None;
            let mut actual = Vec::new();
            // A page of one exercises every strict continuation boundary, including equal
            // nullable models and a wholly unpriced cost after a known zero.
            for _ in 0..6 {
                let rows = read(&ch, tenant, order, RootFilter::default(), after, 1);
                let Some(row) = rows.first() else { break };
                actual.push(row.id);
                after = Some(cursor(row, order, tenant));
            }
            assert_eq!(actual, expected.map(session), "{sort:?} {direction:?}");
        }
    }
    let trees = ch.fetch_rows(&stored_sessions(tenant, &[session(1)]));
    let by_id = trees.iter().cloned().map(|row| (row.id, row)).collect();
    let rollup =
        scry_feature_sessions::SessionTrees::from_stored(&trees).rollup(session(1), &by_id);
    let duration = read(
        &ch,
        tenant,
        RootOrder {
            sort: RootSort::Duration,
            ..RootOrder::default()
        },
        RootFilter::default(),
        None,
        1,
    );
    assert_eq!(duration[0].sort_number, rollup.duration_ms);
    assert_eq!(duration[0].sort_number, 100 * 60_000);
}

#[test]
#[ignore = "needs the services"]
fn a_cost_sort_orders_by_its_basis_and_dashes_only_a_tree_with_no_priced_line() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    fixture(&ch, tenant);
    // Root 3 keeps its total of 100 but holds plan value 5 beside billing unknown 95, so it ranks
    // below root 1 by plan value and above it by the total.
    ch.run(
        &format!(
            "INSERT INTO core_session_fact SELECT * REPLACE (toUInt64(2) AS generation, \
             toUInt64(5) AS included_nano_usd, toUInt64(95) AS unknown_nano_usd) \
             FROM core_session_fact FINAL WHERE tenant_id = '{tenant}' AND session_id = {}",
            id(3)
        ),
        &[],
    );
    // Root 1's child adds every kind (money spent 50, plan value 10), root 3 holds no money spent
    // beside an unpriced line, and root 5 holds no priced line. Under Spent roots 2 to 4 tie at
    // zero, so they keep the descending start and id order in both directions.
    for (basis, ascending, descending) in [
        (SpendBasis::Total, [4, 2, 1, 3, 5], [3, 1, 2, 4, 5]),
        (SpendBasis::Spent, [4, 3, 2, 1, 5], [1, 4, 3, 2, 5]),
        (SpendBasis::PlanValue, [4, 2, 3, 1, 5], [1, 3, 2, 4, 5]),
    ] {
        for (direction, expected) in [
            (SortDirection::Asc, ascending),
            (SortDirection::Desc, descending),
        ] {
            let order = RootOrder {
                sort: RootSort::Cost,
                direction,
                cost_basis: basis,
                ..RootOrder::default()
            };
            let mut after = None;
            let mut actual = Vec::new();
            for _ in 0..6 {
                let rows = read(&ch, tenant, order, RootFilter::default(), after, 1);
                let Some(row) = rows.first() else { break };
                actual.push(row.id);
                after = Some(cursor(row, order, tenant));
            }
            assert_eq!(actual, expected.map(session), "{basis:?} {direction:?}");
        }
    }
}

#[test]
#[ignore = "needs the services"]
fn running_first_uses_the_effective_clock_before_limit_and_preserves_chronology() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    fixture(&ch, tenant);
    let order = RootOrder {
        running_first: true,
        ..RootOrder::default()
    };
    let first = read(&ch, tenant, order, RootFilter::default(), None, 2);
    assert_eq!(
        first.iter().map(|row| row.id).collect::<Vec<_>>(),
        [session(5), session(1)]
    );
    assert!(first.iter().all(|row| row.is_running));
    let second = read(
        &ch,
        tenant,
        order,
        RootFilter::default(),
        Some(cursor(&first[1], order, tenant)),
        10,
    );
    assert_eq!(
        second.iter().map(|row| row.id).collect::<Vec<_>>(),
        [session(4), session(3), session(2)]
    );
    assert!(second.iter().all(|row| !row.is_running));
    for (direction, expected) in [
        (SortDirection::Asc, [1, 5, 4, 2, 3]),
        (SortDirection::Desc, [1, 5, 3, 2, 4]),
    ] {
        let order = RootOrder {
            sort: RootSort::Cost,
            direction,
            running_first: true,
            ..RootOrder::default()
        };
        let mut after = None;
        let mut ids = Vec::new();
        for _ in 0..6 {
            let rows = read(&ch, tenant, order, RootFilter::default(), after, 1);
            let Some(row) = rows.first() else { break };
            ids.push(row.id);
            after = Some(cursor(row, order, tenant));
        }
        assert_eq!(ids, expected.map(session), "pinned cost {direction:?}");
    }
    let chronological = read(
        &ch,
        tenant,
        RootOrder::default(),
        RootFilter::default(),
        None,
        10,
    );
    assert_eq!(
        chronological.iter().map(|row| row.id).collect::<Vec<_>>(),
        [session(5), session(4), session(3), session(2), session(1)]
    );
    assert_eq!(
        ch.reading(tenant)
            .fetch_rows(&root_facets(day(), Origin::All, &RootFilter::default()))
            .iter()
            .map(|row| row.session_count)
            .sum::<u64>(),
        5
    );
}

// Keyset paging is not a snapshot: a root whose running state changes between two page reads
// moves across the cursor.
#[test]
#[ignore = "needs the services"]
fn running_first_paging_skips_a_root_that_starts_running_and_repeats_one_that_stops() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    fixture(&ch, tenant);
    let order = RootOrder {
        running_first: true,
        ..RootOrder::default()
    };
    let first = read(&ch, tenant, order, RootFilter::default(), None, 2);
    assert_eq!(
        first.iter().map(|row| row.id).collect::<Vec<_>>(),
        [session(5), session(1)]
    );
    // Before the next page, root 4 resumes and root 1 ends, each through a newer facts row.
    ch.run(
        &format!(
            "INSERT INTO core_session_fact SELECT * REPLACE (toUInt64(3) AS generation, \
             if(session_id = {four}, toDateTime64('2026-11-01 01:08:00', 9, 'UTC'), last_activity_at) \
                AS last_activity_at, \
             if(session_id = {one}, 'ok', end_status) AS end_status) \
             FROM core_session_fact FINAL \
             WHERE tenant_id = '{tenant}' AND session_id IN ({one}, {four})",
            one = id(1),
            four = id(4),
        ),
        &[],
    );
    let second = read(
        &ch,
        tenant,
        order,
        RootFilter::default(),
        Some(cursor(&first[1], order, tenant)),
        10,
    );
    // Root 4 now runs, so it sorts before the cursor and no page holds it; root 1 no longer
    // runs, so it sorts after the cursor and the second page holds it again.
    assert_eq!(
        second.iter().map(|row| row.id).collect::<Vec<_>>(),
        [session(3), session(2), session(1)]
    );
}

#[test]
#[ignore = "needs the services"]
fn metadata_search_is_literal_and_facets_count_the_full_searched_population() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    fixture(&ch, tenant);
    for (search, expected) in [
        ("aLpHa", vec![3, 1]),
        ("github.com/org/repo", vec![3, 1]),
        ("%_ [x].", vec![5]),
        ("00000000000000000000000000000002", vec![2]),
        ("child-only-model", vec![]),
    ] {
        let filter = RootFilter {
            search: Some(search.to_owned()),
            ..RootFilter::default()
        };
        let rows = read(&ch, tenant, RootOrder::default(), filter.clone(), None, 1);
        assert_eq!(
            rows.iter().map(|row| row.id).collect::<Vec<_>>(),
            expected
                .iter()
                .copied()
                .take(1)
                .map(session)
                .collect::<Vec<_>>(),
            "{search}"
        );
        let facets = ch
            .reading(tenant)
            .fetch_rows(&root_facets(day(), Origin::All, &filter));
        assert_eq!(
            count_facets(&facets, &filter).session_count,
            expected.len() as u64,
            "{search}"
        );
    }
    let filter = RootFilter {
        projects: vec!["github.com/org/repo".to_owned()],
        ..RootFilter::default()
    };
    let rows = read(&ch, tenant, RootOrder::default(), filter.clone(), None, 10);
    assert_eq!(
        rows.iter().map(|row| row.id).collect::<Vec<_>>(),
        [session(3), session(1)]
    );
    let facets = count_facets(
        &ch.reading(tenant)
            .fetch_rows(&root_facets(day(), Origin::All, &filter)),
        &filter,
    );
    assert_eq!(facets.session_count, 2);
    assert_eq!(
        facets
            .project
            .iter()
            .map(|facet| facet.session_count)
            .sum::<u64>(),
        5
    );
    // The two roots' remotes differ in letter case: one project, not two.
    let repo = facets
        .project
        .iter()
        .find(|facet| facet.value == "github.com/org/repo")
        .expect("the shared repository is a facet");
    assert_eq!(repo.session_count, 2);
    let stored = ch.fetch_rows(&stored_sessions(tenant, &[session(1), session(3)]));
    for row in stored.iter().filter(|row| row.id != session(11)) {
        assert_eq!(row.project.as_deref(), Some("github.com/org/repo"));
    }
}

#[test]
#[ignore = "needs the services"]
fn canonical_projects_preserve_repository_identity_and_exclude_local_or_helper_remotes() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let cases = [
        (
            "https://user:password@EXAMPLE.com:443/Org/Repo.git/",
            Some("example.com/org/repo"),
        ),
        (
            "http://example.com:80/Org/Repo",
            Some("example.com/org/repo"),
        ),
        (
            "git://example.com:9418/Org/Repo.git",
            Some("example.com/org/repo"),
        ),
        (
            "ssh://git@example.com:22/Org/Repo.git",
            Some("example.com/org/repo"),
        ),
        ("git@EXAMPLE.com:Org/Repo.git", Some("example.com/org/repo")),
        (
            "ssh://example.com:2222/Org/Repo.git",
            Some("example.com:2222/org/repo"),
        ),
        (
            "https://example.com:0443/Org/Repo.git",
            Some("example.com/org/repo"),
        ),
        (
            "ssh://example.com:02222/Org/Repo.git",
            Some("example.com:2222/org/repo"),
        ),
        (
            "https://other.example/Org/Repo",
            Some("other.example/org/repo"),
        ),
        (
            "https://example.com/Other/Repo",
            Some("example.com/other/repo"),
        ),
        (
            "https://example.com/Org%2FRepo.git",
            Some("example.com/org%2frepo"),
        ),
        (
            "https://example.com/org/repo.git",
            Some("example.com/org/repo"),
        ),
        // Claude Code's `vcs.repository.url.full`, including its Bitbucket Server form.
        (
            "https://github.com/Acme-Labs/notes",
            Some("github.com/acme-labs/notes"),
        ),
        (
            "https://bitbucket.example/projects/ACME/repos/notes",
            Some("bitbucket.example/projects/acme/repos/notes"),
        ),
        ("/work/Org/Repo", None),
        ("../Repo.git", None),
        ("file:///work/Repo", None),
        ("ext::helper command", None),
        ("ext::helper", None),
        ("https://", None),
        ("https://example.com", None),
        ("C:\\work\\Repo", None),
        ("ssh://example.com:99999/Org/Repo", None),
        ("ssh://example.com:00000/Org/Repo", None),
        ("ssh://example.com:4294967318/Org/Repo", None),
    ];
    for (index, (remote, expected)) in cases.into_iter().enumerate() {
        let n = u32::try_from(index + 1).expect("small fixture");
        ch.run(&format!("INSERT INTO core_session_fact (tenant_id, session_id, root_session_id, harness, start, git_repository_url) VALUES ('{tenant}', {session}, {session}, 'codex', '2026-11-01 01:00:00', {{remote:String}})", session = id(n)), &[("remote", remote.to_owned())]);
        let rows = ch.fetch_rows(&stored_sessions(tenant, &[session(n)]));
        assert_eq!(rows[0].project.as_deref(), expected, "{remote}");
    }
}
