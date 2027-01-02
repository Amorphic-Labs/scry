//! Tests of the usage-cost metrics against ClickHouse (`just test-int scry-feature-usage-cost`).
//! Each test makes random tenants.

use std::sync::LazyLock;

use chrono::TimeDelta;
use scry_count::{MatchRule, PriceCatalog, price_catalog};
use scry_feature_usage_cost::{Figure, FigureAnswer, FiguresAnswer, FiguresQuery, QueryAnswer};
use scry_query::test_util::{column, metric_query, time_zone};
use scry_query::{CompiledQuery, MetricDef, MetricQuery, MetricRow, TimeRange};
use scry_schema::TenantId;
use scry_store::test_util::{
    Bound, DedicatedDatabase, Filter, HttpClickHouse as ClickHouse, MetricFixture, MetricPushdown,
    Pushdown, ReadCount, ViewPushdown, assert_additive, assert_column_types,
    assert_filters_reach_the_reads, assert_metrics_read_only_their_tenant,
    assert_view_reads_are_bounded, assert_views_keep_their_contract,
    assert_views_read_only_their_tenant, id_literal as id, id_literal_for, random,
};

#[path = "support/metric_defs.rs"]
mod metric_defs;
#[path = "../../../count/src/names.rs"]
mod names;

use metric_defs::{at, connect, lines, metric_def, seed_prices, sets};

/// The range the fixture's calls fall in, but for two just outside it.
fn range() -> TimeRange {
    TimeRange::new(at("2026-01-01T00:00:00Z"), at("2026-01-01T02:00:00Z")).expect("a valid range")
}

/// The calls [`write_calls`] writes: (`event_id`, `ts`, then `stream`, served and requested model, `speed`
/// and the five token buckets as SQL).
const CALLS: [(u32, &str, &str); 7] = [
    // At `from`, inside the half-open range.
    (
        10,
        "2026-01-01 00:00:00",
        "'synthetic.transcript', 'm-a', NULL, NULL, NULL, NULL, NULL, NULL, 10000",
    ),
    (
        1,
        "2026-01-01 00:10:00",
        "'claude-code.transcript', 'm-a', NULL, 'fast', 1, 2, 3, 4, 5",
    ),
    (
        2,
        "2026-01-01 00:20:00",
        "'claude-code.transcript', 'm-a', 'm-x', 'fast', NULL, NULL, NULL, NULL, 100",
    ),
    (
        3,
        "2026-01-01 01:30:00",
        "'codex.rollout', 'm-a', NULL, 'standard', 1000, 0, NULL, NULL, NULL",
    ),
    (
        4,
        "2026-01-01 01:40:00",
        "'codex.rollout', NULL, 'm-r', NULL, NULL, NULL, NULL, NULL, 7",
    ),
    // Outside the half-open range: at `to`, and just before `from`.
    (
        5,
        "2026-01-01 02:00:00",
        "'claude-code.transcript', 'm-a', NULL, 'fast', 1000000, 0, 0, 0, 0",
    ),
    (
        6,
        "2025-12-31 23:59:59.999999999",
        "'claude-code.transcript', 'm-a', NULL, 'fast', 1000000, 0, 0, 0, 0",
    ),
];

/// Writes [`CALLS`] as `tenant`'s.
fn write_calls(ch: &ClickHouse, tenant: TenantId) {
    let rows: Vec<_> = CALLS
        .iter()
        .map(|&(n, ts, rest)| format!("('{tenant}', {}, '{ts}', {rest})", id(n)))
        .collect();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, served_model, \
             requested_model, speed, input_uncached, cache_read, cache_write_5m, cache_write_1h, \
             output) VALUES {}",
            rows.join(", ")
        ),
        &[],
    );
    ch.store_call_lines(tenant);
}

#[test]
#[ignore = "needs the services"]
fn tokens_reads_its_range_with_unknown_values_as_null() {
    let ch = connect();
    let tenant = ch.new_tenant();
    write_calls(&ch, tenant);
    let tokens = metric_def("scry.tokens");
    let reader = ch.reading(tenant);
    let run =
        |query: MetricQuery| reader.fetch_rows(&tokens.compile(&query).expect("compiles").query);
    let row = |start: &str, dimensions: &[Option<&str>], samples, tokens| MetricRow {
        start: at(start),
        dimensions: dimensions.iter().map(|d| d.map(str::to_owned)).collect(),
        samples,
        values: Box::new([Some(tokens)]),
    };
    let start = "2026-01-01T00:00:00Z";
    let (cc, codex) = (Some("claude-code"), Some("codex"));
    let (fast, standard) = (Some("fast"), Some("standard"));

    // Every dimension: model, kind, harness and speed, then billing kind, account, account kind,
    // starter and person, which with no account, quota samples or billing facet are `unknown` and
    // null, and source.
    let line = |start: &str, dimensions: &[Option<&str>], samples, tokens| {
        let attributed = [Some("unknown"), None, None, None, None, Some("recorded")];
        let all: Vec<_> = dimensions.iter().chain(&attributed).copied().collect();
        row(start, &all, samples, tokens)
    };
    // A null token bucket adds no record; a null speed or model is its own group.
    assert_eq!(
        run(metric_query(range(), None, &[])),
        [
            line(start, &[Some("m-a"), Some("cache_read"), cc, fast], 1, 2.0),
            line(
                start,
                &[Some("m-a"), Some("cache_read"), codex, standard],
                1,
                0.0
            ),
            line(
                start,
                &[Some("m-a"), Some("cache_write_1h"), cc, fast],
                1,
                4.0
            ),
            line(
                start,
                &[Some("m-a"), Some("cache_write_5m"), cc, fast],
                1,
                3.0
            ),
            line(
                start,
                &[Some("m-a"), Some("input_uncached"), cc, fast],
                1,
                1.0
            ),
            line(
                start,
                &[Some("m-a"), Some("input_uncached"), codex, standard],
                1,
                1000.0
            ),
            line(start, &[Some("m-a"), Some("output"), cc, fast], 2, 105.0),
            line(
                start,
                &[Some("m-a"), Some("output"), Some("synthetic"), None],
                1,
                10000.0
            ),
            line(start, &[Some("m-r"), Some("output"), codex, None], 1, 7.0),
        ]
    );

    // Keeping only `harness` merges the rest, and a filter on a dropped `kind` still holds.
    let per_harness = MetricQuery {
        group_by: Some(Box::new([column("harness")])),
        ..metric_query(range(), None, &[("kind", "output")])
    };
    assert_eq!(
        run(per_harness),
        [
            row(start, &[cc], 2, 105.0),
            row(start, &[codex], 1, 7.0),
            row(start, &[Some("synthetic")], 1, 10000.0),
        ]
    );

    // Hourly with no dimension kept: the empty first hour is filled with 0.
    let hourly = MetricQuery {
        group_by: Some(Box::new([])),
        ..metric_query(range(), Some("1h"), &[("harness", "codex")])
    };
    assert_eq!(
        run(hourly),
        [
            row(start, &[], 0, 0.0),
            row("2026-01-01T01:00:00Z", &[], 2, 1007.0)
        ]
    );
}

/// A price catalog of `m-a` alone, so the cost metrics have samples.
const PRICE_OF_M_A: &str = r#"[[model]]
id = "m-a"
equals = ["m-a"]
source = "https://example.com"
read_on = "2026-01-01"
[[model.price]]
speed = "standard"
prompt_tier = "base"
input_uncached = "1"
output = "2"
"#;

/// Writes `tenant`'s rows in [`range`] to every table a usage metric reads: a Claude Code call
/// with its OTel record, attempt, turn, stop line, two iterations, session billing facet and
/// account sample, a Codex call with its session's row, six hours before [`range`], and a
/// `response.completed` facet linked to it by `tier_of`, a Codex turn's reported cost, and a
/// request aborted at an unknown cost. Its ids are the
/// tenant's own, but for the Codex session's, which every tenant shares so that the session-cost
/// fixture's filter can name it.
fn write_usage(ch: &ClickHouse, tenant: TenantId) {
    let codex_session = id(7);
    let id = |n| id_literal_for(tenant, n);
    seed_prices(
        ch,
        &PriceCatalog::parse(PRICE_OF_M_A, "[]").expect("parses"),
    );
    let (call, codex_call, facet, attempt, turn, session) =
        (id(1), id(2), id(3), id(4), id(5), id(6));
    let at = "'2026-01-01 00:10:00'";
    let inserts = [
        format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, stream, session_id, \
             turn_id, claude_code_api_request_id, served_model, input_uncached, cache_read, \
             output) VALUES \
             ('{tenant}', {call}, {at}, {at}, 'claude-code.transcript', {session}, {turn}, \
              {attempt}, 'm-a', 10, 20, 30), \
             ('{tenant}', {codex_call}, {at}, {at}, 'codex.rollout', {codex_session}, NULL, NULL, \
              'm-b', 40, 0, 50)"
        ),
        format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, account, \
             cost_reported_nano_usd) VALUES \
             ('{tenant}', {call}, {at}, 'claude-code.otel', {session}, 'acct', 1000), \
             ('{tenant}', {facet}, {at}, 'codex.otel', {codex_session}, 'acct', NULL)"
        ),
        format!(
            "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, \
             unit_version, unit_digest, kind, child_event_id, parent_event_id) VALUES \
             ('{tenant}', 'codex.tier', 1, {codex_session}, 1, 1, {codex_session}, 'batch', \
              {codex_session}, NULL), \
             ('{tenant}', 'codex.tier', 1, {codex_session}, 1, 1, {codex_session}, 'tier_of', {facet}, \
              {codex_call})"
        ),
        format!(
            "INSERT INTO core_claude_code_api_request (tenant_id, event_id, ts, stream, session_id, \
             requested_speed) VALUES ('{tenant}', {attempt}, {at}, 'claude-code.otel', {session}, \
             'standard')"
        ),
        format!(
            "INSERT INTO core_turn (tenant_id, event_id, ts, stream, session_id, start_time, \
             started_by) VALUES ('{tenant}', {turn}, {at}, 'claude-code.transcript', {session}, \
             {at}, 'person')"
        ),
        format!(
            "INSERT INTO core_claude_code_llm_call_end (tenant_id, event_id, ts, stream, session_id, \
             output) VALUES ('{tenant}', {call}, '2026-01-01 00:11:00', 'claude-code.transcript', \
             {session}, 30)"
        ),
        format!(
            "INSERT INTO core_claude_code_llm_call_iteration (tenant_id, event_id, ts, stream, \
             session_id, parent_event_id, iteration, model, input_uncached, output) VALUES \
             ('{tenant}', {}, {at}, 'claude-code.transcript', {session}, {call}, 1, 'm-a', 5, 10), \
             ('{tenant}', {}, {at}, 'claude-code.transcript', {session}, {call}, 2, 'm-c', 5, 20)",
            id(8),
            id(9)
        ),
        format!(
            "INSERT INTO core_session (tenant_id, event_id, ts, stream) VALUES ('{tenant}', \
             {codex_session}, '2025-12-31 18:00:00', 'codex.rollout')"
        ),
        format!(
            "INSERT INTO core_session_billing (tenant_id, event_id, ts, stream, provider, \
             auth_mode) VALUES ('{tenant}', {codex_session}, {at}, 'codex.rollout', 'openai', \
             'apikey')"
        ),
        format!(
            "INSERT INTO core_quota_sample (tenant_id, event_id, ts, stream, harness, account, \
             window, used_basis_points, fetched_at) VALUES ('{tenant}', {}, \
             '2026-01-01 00:05:00', 'claude-code.quota', 'claude-code', 'acct', 'five_hour', 100, \
             '2026-01-01 00:05:00')",
            id(10)
        ),
        format!(
            "INSERT INTO core_codex_turn_cost (tenant_id, event_id, ts, stream, session_id, \
             turn_id, cost_reported_nano_usd) VALUES ('{tenant}', {}, {at}, 'codex.rollout', \
             {codex_session}, {}, 999)",
            id(11),
            id(12)
        ),
        format!(
            "INSERT INTO core_error (tenant_id, event_id, ts, stream, session_id, is_cost_unknown) \
             VALUES ('{tenant}', {}, {at}, 'codex.rollout', {codex_session}, true)",
            id(13)
        ),
    ];
    for sql in inserts {
        ch.run(&sql, &[]);
    }
    // A call of another session a month earlier, in a part of its own, which a read by the range
    // skips. A read by `event_id_idx`, a bloom filter, keeps it by a false positive now and then.
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, stream, session_id, \
             output) VALUES ('{tenant}', {}, '2025-12-01 00:00:00', '2025-12-01 00:00:00', \
             'claude-code.transcript', {}, 1)",
            id(14),
            id(15)
        ),
        &[],
    );
    ch.store_call_lines(tenant);
}

/// A price catalog of `m-w` alone, whose cache writes have prices.
const PRICE_OF_M_W: &str = r#"[[model]]
id = "m-w"
equals = ["m-w"]
source = "https://example.com"
read_on = "2026-01-01"
[[model.price]]
speed = "standard"
prompt_tier = "base"
cache_write_5m = "5"
cache_write_1h = "8"
"#;

/// [`write_usage`]'s rows, and a Claude Code call on `m-w` in its Claude Code session 29 minutes
/// after the previous call's stop line, past the five-minute cache, with priced cache writes.
fn write_rebuild(ch: &ClickHouse, tenant: TenantId) {
    write_usage(ch, tenant);
    seed_prices(
        ch,
        &PriceCatalog::parse(PRICE_OF_M_W, "[]").expect("parses"),
    );
    let id = |n| id_literal_for(tenant, n);
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, stream, session_id, \
             served_model, cache_write_5m, cache_write_1h) VALUES ('{tenant}', {}, \
             '2026-01-01 00:40:00', '2026-01-01 00:40:00', 'claude-code.transcript', {}, 'm-w', \
             1000, 2000)",
            id(16),
            id(6)
        ),
        &[],
    );
    ch.store_call_lines(tenant);
}

/// What the contract's tests need of one metric: a fixture over [`range`], and what its plan
/// must show: its records' tables, each with the bound that limits its read (the first the
/// samples' table), the tables read with only the tenant bound, and a filter that reaches the
/// samples' read.
struct Fixture {
    id: &'static str,
    write: fn(&ClickHouse, TenantId),
    pushdown: Pushdown,
}

/// `llm_calls` reads the calls in range, call rows and the facets counted as calls, then each
/// fact of those calls by its key: a facet or attempt by the call, a turn or tier link by the
/// call's session.
/// `llm_calls` and `llm_usage_lines` read the stored call lines by the range; their sessions'
/// newest batch headers, read by the session at any time, form an `IN` set, which a plan doesn't
/// show as a read.
const CALL_READS: &[(&str, Bound)] = &[("core_llm_call_line", Bound::Range)];

/// `usage.coverage` reads the priced lines, and the aborted requests (`core_error`) in a branch
/// of its own.
static COVERAGE_READS: LazyLock<Vec<(&str, Bound)>> =
    LazyLock::new(|| [CALL_READS, &[("core_error", Bound::Range)]].concat());

/// `reported_costs` reads Claude Code's reported cost by the range; its call by event id alone,
/// since the call row's time and session can differ from its OTel record's, and a side request's
/// facet, its own call, by event id too; and Codex's turn costs by the range.
const REPORTED_READS: &[(&str, Bound)] = &[
    ("core_llm_call_otel", Bound::Range),
    ("core_llm_call_otel", Bound::Key("event_id")),
    ("core_llm_call", Bound::SkipIndex("event_id_idx")),
    ("core_codex_turn_cost", Bound::Range),
];

/// `llm_call_idle_gaps` reads the calls in range, the previous calls of their sessions before the
/// range's end, and those sessions' stop lines at any time.
const IDLE_READS: &[(&str, Bound)] = &[
    ("core_llm_call", Bound::Range),
    ("core_llm_call", Bound::Key("session_id")),
    ("core_llm_call_otel", Bound::Range),
    ("core_claude_code_llm_call_end", Bound::Key("session_id")),
];

/// A facet counted as a call has no key or index on its session, so `llm_call_idle_gaps` reads
/// its sessions' previous facets by the tenant alone.
const IDLE_TENANT_ONLY: &[&str] = &["core_llm_call_otel"];

/// A metric over priced lines: a `harness` filter reaches the stored lines' read.
fn priced(id: &'static str) -> Fixture {
    priced_filtered(
        id,
        Filter {
            dimension: "harness",
            value: "codex",
            column: "harness",
        },
    )
}

/// A metric over priced lines whose `filter` reaches its calls' read.
fn priced_filtered(id: &'static str, filter: Filter) -> Fixture {
    Fixture {
        id,
        write: write_usage,
        pushdown: Pushdown {
            reads: CALL_READS,
            tenant_only: &[],
            filter: Some(filter),
        },
    }
}

/// A fixture for every metric the feature defines.
static FIXTURES: LazyLock<[Fixture; 13]> = LazyLock::new(|| {
    [
        priced("scry.tokens"),
        priced("usage.calls"),
        priced("usage.sessions"),
        priced("usage.cost_estimated"),
        // No `harness` dimension: a session filter reaches the calls' read as their session's hex,
        // here the Codex session's.
        priced_filtered(
            "usage.session_cost_estimated",
            Filter {
                dimension: "session_id",
                value: "00000000000000000000000000000007",
                column: "session_id",
            },
        ),
        Fixture {
            id: "usage.cost_reported",
            write: write_usage,
            pushdown: Pushdown {
                reads: REPORTED_READS,
                tenant_only: &[],
                filter: Some(Filter {
                    dimension: "harness",
                    value: "claude-code",
                    column: "stream",
                }),
            },
        },
        // Coverage rolls each call's lines up into one record. Its `harness` is the rolled-up
        // call's, so a filter on it applies after the grouping and never reaches a read.
        Fixture {
            id: "usage.coverage",
            write: write_usage,
            pushdown: Pushdown {
                reads: &COVERAGE_READS,
                tenant_only: &[],
                filter: None,
            },
        },
        priced("usage.unpriced_tokens"),
        priced("usage.cache_read_share"),
        Fixture {
            id: "usage.cache_misses_after_idle",
            write: write_usage,
            pushdown: Pushdown {
                reads: IDLE_READS,
                tenant_only: IDLE_TENANT_ONLY,
                filter: Some(Filter {
                    dimension: "harness",
                    value: "codex",
                    column: "stream",
                }),
            },
        },
        // Its idle gaps are an `IN` set, which ClickHouse reads while it plans, so the plan shows
        // only the lines' read; the view's own fixture bounds the gaps' reads.
        Fixture {
            id: "usage.cache_rebuild_cost",
            write: write_rebuild,
            pushdown: Pushdown {
                reads: CALL_READS,
                tenant_only: &[],
                filter: Some(Filter {
                    dimension: "harness",
                    value: "claude-code",
                    column: "harness",
                }),
            },
        },
        priced("usage.context_growth"),
        priced("usage.context_window_share"),
    ]
});

/// Each metric the feature defines with its fixture.
fn fixtures() -> Vec<(MetricDef, &'static Fixture)> {
    scry_feature_usage_cost::metrics()
        .map(metric_defs::sql_metric)
        .map(|def| {
            let fixture = FIXTURES
                .iter()
                .find(|fixture| def.id.to_string() == fixture.id)
                .unwrap_or_else(|| panic!("{} has no fixture", def.id));
            (def, fixture)
        })
        .collect()
}

// A metric the feature defines without a fixture fails here, before any test that needs one.
#[test]
fn every_metric_has_one_fixture_and_every_fixture_a_metric() {
    let mut defined: Vec<String> = fixtures()
        .iter()
        .map(|(def, _)| def.id.to_string())
        .collect();
    defined.sort_unstable();
    let mut fixed: Vec<&str> = FIXTURES.iter().map(|fixture| fixture.id).collect();
    fixed.sort_unstable();
    assert_eq!(defined, fixed);
}

#[test]
#[ignore = "needs the services"]
fn every_metric_outputs_the_types_its_definition_declares() {
    let ch = connect();
    for def in scry_feature_usage_cost::metrics().map(metric_defs::sql_metric) {
        assert_column_types(&ch, &def);
    }
}

#[test]
#[ignore = "needs the services"]
fn every_metric_adds_up_across_dimensions_and_buckets() {
    let ch = connect();
    for (def, fixture) in fixtures() {
        let tenant = ch.new_tenant();
        (fixture.write)(&ch, tenant);
        assert_additive(&ch, &def, tenant, range());
    }
}

#[test]
#[ignore = "needs the services"]
fn every_metric_limits_each_read_and_filters_its_samples_read() {
    let fixtures = fixtures();
    let metrics: Vec<_> = fixtures
        .iter()
        .map(|(def, fixture)| MetricPushdown {
            def,
            write: fixture.write,
            pushdown: &fixture.pushdown,
            read_count: ReadCount::Any,
        })
        .collect();
    assert_filters_reach_the_reads(&sets(), &metrics);
}

// ClickHouse 26.3 pushed a guard of `metric.bucket = 0` alone into this read's `PREWHERE`, ahead
// of the tenant and range, where it met the out-of-range rows of the one part and failed with
// code 395: `core_codex_turn_cost`'s sort key lacks `ts`.
#[test]
#[ignore = "needs the services"]
fn a_series_never_meets_the_out_of_range_rows_of_a_table_keyed_without_ts() {
    let tenant: TenantId = format!("{:032x}", random()).parse().expect("a UUID");
    let database = DedicatedDatabase::new("series-guard");
    let ch = ClickHouse::migrated((*database).clone(), &sets(), tenant);
    let other = ch.new_tenant();
    ch.run(
        &format!(
            "INSERT INTO core_codex_turn_cost (tenant_id, event_id, ts, stream, session_id, \
             turn_id, cost_reported_nano_usd) VALUES \
             ('{tenant}', {}, '2026-01-01 01:30:00', 'codex.rollout', {}, {}, 999), \
             ('{tenant}', {}, '2026-01-20 00:00:00', 'codex.rollout', {}, {}, 1), \
             ('{other}', {}, '2026-01-25 00:00:00', 'codex.rollout', {}, {}, 1)",
            id(1),
            id(2),
            id(3),
            id(4),
            id(5),
            id(6),
            id(7),
            id(8),
            id(9)
        ),
        &[],
    );
    let range = TimeRange::new(at("2026-01-01T00:00:00Z"), at("2026-01-01T03:00:00Z"))
        .expect("a valid range");
    let def = metric_def("usage.cost_reported");
    let rows = ch.as_feature_reader().fetch_rows(
        &def.compile(&metric_query(range, Some("1h"), &[]))
            .expect("compiles")
            .query,
    );
    let row = |start: &str, samples, cost| MetricRow {
        start: at(start),
        dimensions: Box::new([Some("codex".to_owned()), None]),
        samples,
        values: Box::new([Some(cost)]),
    };
    assert_eq!(
        rows,
        [
            row("2026-01-01T00:00:00Z", 0, 0.0),
            row("2026-01-01T01:00:00Z", 1, 999.0),
            row("2026-01-01T02:00:00Z", 0, 0.0),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn every_metric_reads_only_its_tenant() {
    let fixtures = fixtures();
    let metrics: Vec<_> = fixtures
        .iter()
        .map(|(def, fixture)| MetricFixture {
            def,
            write: fixture.write,
        })
        .collect();
    assert_metrics_read_only_their_tenant(&sets(), range(), &metrics);
}

#[test]
#[ignore = "needs the services"]
fn every_view_keeps_the_records_views_contract() {
    assert_views_keep_their_contract(&connect());
}

#[test]
#[ignore = "needs the services"]
fn both_call_views_count_cache_writes_without_a_lifetime_once() {
    let ch = connect();
    let tenant = ch.new_tenant();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, \
             input_uncached, cache_read, attributes) VALUES \
             ('{tenant}', {}, '2026-01-01 00:10:00', 'grok-build.otel', {}, \
              45, 50, map('grok-build.cache_creation_tokens', '5'))",
            id_literal_for(tenant, 1),
            id_literal_for(tenant, 2),
        ),
        &[],
    );
    ch.store_call_lines(tenant);
    let rows = ch.reading(tenant).fetch(&CompiledQuery::<()>::over(
        range(),
        "SELECT c.cache_write_unspecified, \
            c.input_uncached + c.cache_read + ifNull(c.cache_write_5m, 0) \
                + ifNull(c.cache_write_1h, 0) + c.cache_write_unspecified, \
            l.cache_write_unspecified, l.call_prompt_tokens, l.prompt_tokens \
         FROM llm_calls AS c INNER JOIN llm_usage_lines AS l USING (tenant_id, llm_call_id) \
         ORDER BY c.llm_call_id, l.iteration"
            .to_owned(),
        Vec::new(),
    ));
    assert_eq!(rows, ["5\t100\t5\t100\t100"]);
}

// Each view bounds every read itself and reads only its tenant, with or without a metric over it.
#[test]
#[ignore = "needs the services"]
fn every_view_limits_each_read_and_reads_only_its_tenant() {
    let view_pushdown = |view, reads, tenant_only| ViewPushdown {
        view,
        write: write_usage,
        reads,
        tenant_only,
    };
    let view_pushdowns = [
        view_pushdown("llm_calls", CALL_READS, &[][..]),
        view_pushdown("llm_usage_lines", CALL_READS, &[]),
        view_pushdown("reported_costs", REPORTED_READS, &[]),
        view_pushdown("llm_call_idle_gaps", IDLE_READS, IDLE_TENANT_ONLY),
    ];
    assert_view_reads_are_bounded(&sets(), &view_pushdowns);
    let view_fixtures: Vec<_> = view_pushdowns
        .iter()
        .map(|&ViewPushdown { view, write, .. }| (view, write))
        .collect();
    assert_views_read_only_their_tenant(&sets(), &view_fixtures);
}

// A view whose reads reach past the range names how far in its comment, which `describe_schema`
// shows: ClickHouse drops a view's `--` comments when it stores the view.
#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "a ClickHouse placeholder, not a format argument"
)]
fn a_views_comment_names_each_bound_past_the_range() {
    let ch = connect();
    for (view, bound) in [
        (
            "llm_usage_lines",
            "its sessions' newest batch headers at any time",
        ),
        ("llm_call_idle_gaps", "whole history before the range's end"),
        (
            "llm_call_idle_gaps",
            "its stop line from its session at any time",
        ),
        ("llm_call_idle_gaps", "by the tenant and that end alone"),
        ("reported_costs", "looked up by its event id at any time"),
    ] {
        let comment = ch.run(
            "SELECT comment FROM system.tables WHERE database = currentDatabase() \
             AND name = {view:String} FORMAT TSVRaw",
            &[("view", view.to_owned())],
        );
        assert!(comment.contains(bound), "{view}: {comment}");
    }
}

// `llm_call_idle_gaps` counts calls with its own copy of `llm_calls`' rule, since it needs each
// call's start and its sessions' calls before the range, which `llm_calls` lacks: both answer the
// same calls, the facets counted as calls included.
#[test]
#[ignore = "needs the services"]
fn the_idle_gaps_view_counts_the_calls_llm_calls_counts() {
    let ch = connect();
    let tenant = ch.new_tenant();
    write_usage(&ch, tenant);
    // A Claude Code side request, a facet with no call of its event_id, and a Codex facet of a
    // model its session's rollout calls never asked for.
    let id = |n| id_literal_for(tenant, n);
    ch.run(
        &format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
             requested_model) VALUES \
             ('{tenant}', {}, '2026-01-01 00:20:00', 'claude-code.otel', {}, 'm-side'), \
             ('{tenant}', {}, '2026-01-01 00:30:00', 'codex.otel', {}, 'm-other')",
            id(20),
            id(6),
            id(21),
            id(7)
        ),
        &[],
    );
    let calls = |view: &str| {
        ch.reading(tenant).fetch(&CompiledQuery::<()>::over(
            range(),
            format!("SELECT lower(hex(llm_call_id)) FROM {view} ORDER BY ALL"),
            Vec::new(),
        ))
    };
    ch.store_call_lines(tenant);
    let counted = calls("llm_calls");
    assert_eq!(
        counted.len(),
        4,
        "two calls and two facets counted as calls"
    );
    assert_eq!(calls("llm_call_idle_gaps"), counted);
}

/// An id that holds two models' names: it starts with the supplement's `claude-opus-5-5`, and holds
/// genai-prices' `moderation`. Only a day may follow a name, so it is neither model.
const OVERLAP: &str = "claude-opus-5-5-moderation";

// The seeded rules resolve a model id as the price catalog does: each catalog model's own id, the
// name each of its rules gives, a name as a provider spells it, and an id none names. A catalog
// model's own id is priced as itself, since prices hold its rows.
#[test]
#[ignore = "needs the services"]
fn the_seeded_rules_price_a_model_as_the_catalog_resolves_it() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let catalog = price_catalog();
    seed_prices(&ch, catalog);
    let mut ids: Vec<String> = catalog
        .models()
        .iter()
        .flat_map(|model| {
            model.rules().iter().map(|rule| match rule {
                MatchRule::Equals(pattern) => pattern.to_string(),
                MatchRule::StartsWith(pattern) => format!("{pattern}-x"),
                MatchRule::Contains(pattern) => format!("x-{pattern}-x"),
            })
        })
        .chain(
            [
                "claude-opus-5-5",
                "claude-sonnet-4-5-20250929",
                "claude-opus-4-5-20251101",
                "claude-haiku-4-5-20251001",
                "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
                "claude-opus-4-6@default",
                "claude-opus-5-5-20261001[1m]",
                "ft:gpt-4o-2024-08-06:org:task:id",
                "ft:gpt-4o-mini-2024-07-18:org::id",
                "ft:gpt-3.5-turbo-0125:org:task:id",
                "gpt-4o-mini-2024-07-18.ft-example",
                "anthropic.gpt-4o",
                "gpt-4o@latest",
                // A name genai-prices gives `claude-haiku-4-5`, whose own id it isn't.
                "claude-4.5-haiku-20251001",
                // It extends `claude-opus-5`'s `equals` pattern, which mustn't match it.
                "claude-opus-5-x",
                OVERLAP,
                "not-a-model",
            ]
            .map(str::to_owned),
        )
        .collect();
    ids.extend(names::cases().map(|(name, _)| name.to_owned()));
    ids.sort_unstable();
    ids.dedup();
    let rows: Vec<String> = ids
        .iter()
        .zip(1..)
        .map(|(model, n)| {
            format!(
                "('{tenant}', {}, '2026-01-01 00:10:00', 'claude-code.transcript', '{model}', 1)",
                id(n)
            )
        })
        .collect();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, served_model, output) \
             VALUES {}",
            rows.join(", ")
        ),
        &[],
    );
    let expected: Vec<String> = ids
        .iter()
        .map(|model| {
            let is_catalog_model = catalog.models().iter().any(|m| m.id() == model);
            let priced = if is_catalog_model {
                model.as_str()
            } else {
                catalog.resolve(model).map_or(model.as_str(), |m| m.id())
            };
            format!("{model}\t{priced}")
        })
        .collect();
    let priced = lines(
        &ch,
        tenant,
        "line_model, priced_model",
        "2026-01-01T00:00:00Z",
        "2026-01-01T02:00:00Z",
    );
    assert_eq!(priced, expected);

    for (model, priced_model) in [
        (
            "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
            "claude-sonnet-4-5",
        ),
        ("claude-opus-4-6@default", "claude-opus-4-6"),
        ("claude-opus-5-5-20261001[1m]", "claude-opus-5-5"),
        ("claude-4.5-haiku-20251001", "claude-haiku-4-5"),
        (OVERLAP, OVERLAP),
    ] {
        assert!(priced.contains(&format!("{model}\t{priced_model}")));
    }
}

/// The calls [`write_figure_calls`] writes: (`event_id`, `ts`, `stream`, session, then served and
/// requested model, `speed` and the five token buckets as SQL), across both periods of
/// [`figures_query`], one at each edge and one just outside each.
const FIGURE_CALLS: [(u32, &str, &str, u32, &str); 11] = [
    (
        1,
        "2025-12-31 22:59:59.999999999",
        "claude-code.transcript",
        21,
        "'m-a', NULL, NULL, 1, NULL, NULL, NULL, 1",
    ),
    (
        2,
        "2025-12-31 23:00:00",
        "claude-code.transcript",
        21,
        "'m-a', NULL, 'fast', 10, 20, NULL, NULL, 30",
    ),
    (
        3,
        "2025-12-31 23:50:00",
        "codex.rollout",
        22,
        "'m-b', NULL, NULL, 40, 0, NULL, NULL, 50",
    ),
    (
        4,
        "2026-01-01 00:20:00",
        "claude-code.transcript",
        21,
        "'m-a', NULL, NULL, NULL, NULL, NULL, NULL, 5",
    ),
    (
        5,
        "2026-01-01 01:05:00",
        "claude-code.transcript",
        23,
        "NULL, NULL, 'standard', 0, 0, 0, 0, 0",
    ),
    (
        6,
        "2026-01-01 01:20:00",
        "claude-code.transcript",
        21,
        "'m-a', NULL, 'fast', 100, 200, 300, 400, 500",
    ),
    (
        7,
        "2026-01-01 01:40:00",
        "codex.rollout",
        22,
        "NULL, 'm-r', NULL, 1000, 0, NULL, NULL, 7",
    ),
    (
        8,
        "2026-01-01 02:30:00",
        "claude-code.transcript",
        24,
        "'m-a', NULL, NULL, 1, NULL, NULL, NULL, 5",
    ),
    (
        9,
        "2026-01-01 02:30:00",
        "claude-code.transcript",
        24,
        "'m-a', NULL, NULL, 2, NULL, NULL, NULL, 6",
    ),
    (
        10,
        "2026-01-01 02:59:59.999999999",
        "claude-code.transcript",
        24,
        "'m-b', NULL, 'fast', 3, 4, 5, 6, 7",
    ),
    (
        11,
        "2026-01-01 03:00:00",
        "claude-code.transcript",
        24,
        "'m-a', NULL, NULL, 9, NULL, NULL, NULL, 9",
    ),
];

/// Writes [`FIGURE_CALLS`] as `tenant`'s, three iterations of call 6, two on `m-a` and one on
/// `m-c`, and stores their lines as the link loop does. Both `m-a` iterations report output
/// and only one reports cache reads, so each of those token kinds has one sample for the call.
/// Claude Code's running total of session 24 holds more than its calls, which is a line that counts
/// as tokens and no call.
fn write_figure_calls(ch: &ClickHouse, tenant: TenantId) {
    seed_prices(
        ch,
        &PriceCatalog::parse(PRICE_OF_M_A, "[]").expect("parses"),
    );
    let id = |n| id_literal_for(tenant, n);
    let rows: Vec<_> = FIGURE_CALLS
        .iter()
        .map(|&(n, ts, stream, session, rest)| {
            format!(
                "('{tenant}', {}, '{ts}', '{ts}', '{stream}', {}, {n}0, {rest})",
                id(n),
                id(session)
            )
        })
        .collect();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, stream, session_id, \
             source_offset, served_model, requested_model, speed, input_uncached, cache_read, cache_write_5m, \
             cache_write_1h, output) VALUES {}",
            rows.join(", ")
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_claude_code_llm_call_iteration (tenant_id, event_id, ts, stream, \
             session_id, parent_event_id, iteration, model, input_uncached, cache_read, output) VALUES \
             ('{tenant}', {}, '2026-01-01 01:20:00', 'claude-code.transcript', {}, {}, 1, 'm-a', \
              5, NULL, 10), \
             ('{tenant}', {}, '2026-01-01 01:20:00', 'claude-code.transcript', {}, {}, 2, 'm-c', \
              5, NULL, 20), \
             ('{tenant}', {}, '2026-01-01 01:20:00', 'claude-code.transcript', {}, {}, 3, 'm-a', \
              7, 0, 30)",
            id(31),
            id(21),
            id(6),
            id(32),
            id(21),
            id(6),
            id(33),
            id(21),
            id(6)
        ),
        &[],
    );
    // The reading follows call 10 and precedes call 11, which is outside the range.
    for (n, (model, kind, count)) in (41..).zip([
        ("m-a", "input", 1000),
        ("m-a", "output", 11),
        ("m-b", "input", 3),
        ("m-b", "cache_read", 4),
        ("m-b", "cache_write", 11),
        ("m-b", "output", 7),
    ]) {
        ch.run(
            &format!(
                "INSERT INTO core_session_metric (tenant_id, event_id, ts, stream, session_id, metric, \
                 temporality, is_monotonic, series_start, value, metric_attributes, attributes) VALUES \
                 ('{tenant}', {}, '2026-01-01 03:00:00', 'claude-code.transcript', {}, \
                  'cost-state.modelUsage', 'cumulative', true, '2026-01-01 00:00:00', {count}, \
                  map('model', '{model}', 'type', '{kind}'), map('claude-code.source_offset', '105'))",
                id(n),
                id(24)
            ),
            &[],
        );
    }
    ch.store_call_lines(tenant);
}

/// The range from `start` to `end`, each RFC 3339.
fn span(start: &str, end: &str) -> TimeRange {
    TimeRange::new(at(start), at(end)).expect("a valid range")
}

/// The figures over 01:00 to 03:00 by the hour in Kathmandu, whose hours start at a quarter
/// past, so each period's first and last buckets are cut, compared with `compared`.
fn figures_query(compared: Option<TimeRange>) -> FiguresQuery {
    FiguresQuery {
        range: span("2026-01-01T01:00:00Z", "2026-01-01T03:00:00Z"),
        compared,
        bucket: "1h".parse().expect("a calendar bucket"),
        time_zone: time_zone("Asia/Kathmandu"),
    }
}

// Feed the same fixtures to the count and the independent SQL queries.
// No copies here, so each group of stored lines describes one winner.
#[derive(serde::Deserialize)]
struct FixtureRequest {
    session: scry_schema::SessionId,
    call: String,
    ts: chrono::DateTime<chrono::Utc>,
    harness: String,
    billing_kind: String,
    source: scry_schema::UsageSource,
    speed: Option<scry_schema::Speed>,
    model: Option<scry_schema::ModelId>,
    lines: Vec<(Option<scry_schema::ModelId>, [Option<u64>; 6])>,
}

/// The one read's answer to `query`, as `tenant`'s reader reads it.
fn read_figures(ch: &ClickHouse, tenant: TenantId, query: &FiguresQuery) -> FiguresAnswer {
    use scry_count::{
        CallKey, CallLine, CallList, Held, LineOrigin, ModelCallLine, PriceBook, Tokens,
    };
    use scry_feature_usage_cost::{Attribution, Usage, calendar};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    query.compile().expect("compiles");
    let reader = ch.reading(tenant);
    let requests = reader.fetch_rows(&CompiledQuery::<FixtureRequest>::over(
        span("2025-01-01T00:00:00Z","2027-01-01T00:00:00Z"),
        "SELECT lower(hex(session_id)) AS session, lower(hex(llm_call_id)) AS call, ts, \
         harness, billing_kind, source, nullIf(speed, '') AS speed, nullIf(model, '') AS model, \
         groupArray(tuple(nullIf(line_model, ''), [input_uncached, cache_read, cache_write_5m, \
         cache_write_1h, output, cache_write_unspecified])) AS lines FROM llm_usage_lines GROUP BY ALL",
        vec![],
    ));
    let mut lists = BTreeMap::new();
    let mut classes = BTreeMap::new();
    for request in &requests {
        let session = request.session;
        classes.insert(
            session,
            Attribution {
                harness: &request.harness,
                billing_kind: &request.billing_kind,
                ..Attribution::default()
            },
        );
        let mut parts = request
            .lines
            .iter()
            .map(|(model, counts)| {
                (
                    model.clone(),
                    Tokens::from_readings(*counts)
                        .expect("small counts")
                        .expect("tokens"),
                )
            })
            .collect::<Vec<_>>();
        let (model, tokens) = if parts.len() == 1 {
            let (model, tokens) = parts.pop().expect("one line");
            (model, Some(tokens))
        } else {
            (request.model.clone(), None)
        };
        lists
            .entry(session)
            .or_insert_with(|| CallList::new(session))
            .join([CallLine {
                session,
                at: request.ts,
                holds: Held::Model(ModelCallLine {
                    position: None,
                    id: CallKey::Request {
                        call: request.call.parse().expect("call id"),
                        message: 0,
                    },
                    model,
                    tokens,
                    parts: parts.into(),
                    reasoning: 0,
                    is_finished: true,
                    origin: LineOrigin::Own,
                    source: request.source,
                    speed: request.speed,
                    service_tier: None,
                    region: None,
                }),
            }])
            .expect("a call");
    }
    let catalog = PriceCatalog::parse(PRICE_OF_M_A, "[]").expect("prices");
    let table = scry_count::count(
        &lists.into_values().map(Arc::new).collect::<Vec<_>>(),
        &PriceBook::from(&catalog),
    );
    let read = |range| {
        let series = query.series_query(range);
        let grid = reader
            .fetch_rows(&calendar(&series).expect("series"))
            .into_iter()
            .map(|row| row.start)
            .collect();
        Usage::read(&table, &series, grid, &[], |cell| classes[&cell.session])
    };
    query.answer(
        &read(query.range),
        query.compared.map(read).as_ref(),
        table.first_line_at(),
    )
}

/// Each answer of `figure` over each period read, its groupings' included, with its period and
/// part for a failure's message.
fn query_answers(figure: &FigureAnswer) -> Vec<(String, &QueryAnswer)> {
    let periods = [
        ("current", Some(&figure.current)),
        ("compared", figure.compared.as_ref()),
    ];
    periods
        .into_iter()
        .filter_map(|(period, answer)| answer.map(|answer| (period, answer)))
        .flat_map(|(period, answer)| {
            let mut parts = vec![
                ("total", &answer.total),
                ("buckets", &answer.buckets),
                ("headline", &answer.headline),
            ];
            if let Some(groupings) = &answer.groupings {
                parts.extend([
                    ("overall", &groupings.overall),
                    ("harness total", &groupings.harness.total),
                    ("harness buckets", &groupings.harness.buckets),
                    ("model total", &groupings.model.total),
                    ("model buckets", &groupings.model.buckets),
                ]);
            }
            parts
                .into_iter()
                .map(move |(part, answer)| (format!("{period} {part}"), answer))
        })
        .collect()
}

/// Every row of `query`'s answer to `def`, page after page, as `reader` reads them.
fn every_page(reader: &ClickHouse, def: &MetricDef, query: &MetricQuery) -> Vec<MetricRow> {
    let mut query = query.clone();
    let mut rows = Vec::new();
    loop {
        let compiled = def.compile(&query).expect("compiles");
        let page = compiled.page(reader.fetch_rows(&compiled.query));
        rows.extend(page.rows);
        let Some(next) = page.next else {
            return rows;
        };
        query.page = next;
    }
}

/// These histories contain recorded calls and unlisted balances. The old
/// query supplies all the groups and their order, even groups with no dated
/// readings. Read the two parts independently to check every value.
fn figure_rows(reader: &ClickHouse, def: &MetricDef, answer: &QueryAnswer) -> Vec<MetricRow> {
    use scry_query::{EmptyBucket, MetricSource, QueryShape};
    let mut rows = every_page(reader, def, &answer.query);
    if !matches!(answer.query.shape, QueryShape::Series { .. }) {
        assert_eq!(answer.undated, Vec::<MetricRow>::new());
        return rows;
    }
    let by_source = |source: &str| {
        let mut filtered = def.clone();
        let MetricSource::Sql(sql) = &mut filtered.source else {
            unreachable!("SQL reference")
        };
        *sql = sql
            .replace(
                "FROM llm_usage_lines",
                &format!("FROM (SELECT * FROM llm_usage_lines WHERE source = '{source}')"),
            )
            .into();
        filtered
    };
    let mut totals = answer.query.clone();
    totals.shape = QueryShape::Totals;
    assert_eq!(
        answer.undated,
        every_page(reader, &by_source("unlisted"), &totals)
    );
    let dated = every_page(reader, &by_source("recorded"), &answer.query);
    let mut dated = dated.into_iter().peekable();
    for row in &mut rows {
        if let Some(point) =
            dated.next_if(|r| r.dimensions == row.dimensions && r.start == row.start)
        {
            *row = point;
        } else {
            row.samples = 0;
            row.values[0] = (def.values[0].empty_bucket == EmptyBucket::Zero).then_some(0.0);
        }
    }
    assert_eq!(dated.next(), None);
    rows
}

/// Asserts each answer holds exactly the rows of every page its figure's own metric query
/// returns.
fn assert_each_answer_is_its_metrics(ch: &ClickHouse, tenant: TenantId, figures: &[FigureAnswer]) {
    let reader = ch.reading(tenant);
    for figure in figures {
        let def = metric_defs::sql_metric(figure.figure.def());
        for (part, answer) in query_answers(figure) {
            assert_eq!(
                answer.rows,
                figure_rows(&reader, &def, answer),
                "{:?} {part}",
                figure.figure
            );
        }
    }
}

#[test]
#[ignore = "needs the services"]
fn the_figures_answer_as_their_metrics_over_both_periods() {
    let ch = connect();
    let tenant = ch.new_tenant();
    write_figure_calls(&ch, tenant);
    let figures = read_figures(
        &ch,
        tenant,
        &figures_query(Some(span("2025-12-31T23:00:00Z", "2026-01-01T01:00:00Z"))),
    )
    .figures;

    // Six figures, each a total, a series and a headline over each period, and for Calls,
    // Sessions and Cache hit an overall series and a total and series per harness and per model,
    // every one with rows.
    assert_eq!(
        figures
            .iter()
            .map(|figure| figure.figure)
            .collect::<Vec<_>>(),
        Figure::ALL
    );
    for figure in &figures {
        let answers = query_answers(figure);
        let parts = match figure.figure {
            Figure::Spend | Figure::Tokens | Figure::Unpriced => 3,
            Figure::Calls | Figure::Sessions | Figure::CacheHit => 8,
        };
        assert_eq!(answers.len(), 2 * parts, "{:?}", figure.figure);
        for (part, answer) in answers {
            assert!(!answer.rows.is_empty(), "{:?} {part}", figure.figure);
        }
    }
    assert_each_answer_is_its_metrics(&ch, tenant, &figures);
}

// Session 21's call 6 ran on `m-a` and `m-c`, and session 24 called `m-a` and `m-b`, so the
// per-model totals of calls and sessions add up to more than there are: only the headline is the
// figure's one number.
#[test]
#[ignore = "needs the services"]
fn a_headline_counts_a_call_or_session_on_several_models_once() {
    let ch = connect();
    let tenant = ch.new_tenant();
    write_figure_calls(&ch, tenant);
    let usage = lines(
        &ch,
        tenant,
        "source, input_uncached",
        "2026-01-01T01:00:00Z",
        "2026-01-01T03:00:00Z",
    );
    assert!(
        usage.iter().any(|line| line == "unlisted\t997"),
        "{usage:?}"
    );
    let figures = read_figures(&ch, tenant, &figures_query(None)).figures;
    let value = |row: &MetricRow| row.values[0].expect("a value");
    for (figure, count) in [(Figure::Calls, 6.0), (Figure::Sessions, 4.0)] {
        let answer = &figures
            .iter()
            .find(|answer| answer.figure == figure)
            .expect("every figure")
            .current;
        let headline: Vec<f64> = answer.headline.rows.iter().map(value).collect();
        assert_eq!(headline, [count], "{figure:?}");
        let per_series: f64 = answer.total.rows.iter().map(value).sum();
        assert!(per_series > count, "{figure:?} {per_series}");
    }
}

#[test]
#[ignore = "needs the services"]
fn a_line_in_both_overlapping_periods_counts_in_each() {
    let ch = connect();
    let tenant = ch.new_tenant();
    write_figure_calls(&ch, tenant);
    let figures = read_figures(
        &ch,
        tenant,
        &figures_query(Some(span("2026-01-01T00:00:00Z", "2026-01-01T02:00:00Z"))),
    )
    .figures;
    assert!(figures.iter().any(|figure| {
        figure
            .compared
            .as_ref()
            .is_some_and(|compared| !compared.total.rows.is_empty())
    }));
    assert_each_answer_is_its_metrics(&ch, tenant, &figures);
}

// A hundred weeks by the week, the page's widest bucket over a long typed range, and 1,997
// minutes by the minute, as many buckets as a metric answers, each filled as the metrics fill it.
#[test]
#[ignore = "needs the services"]
fn the_figures_answer_as_many_buckets_as_their_metrics_do() {
    let ch = connect();
    let tenant = ch.new_tenant();
    write_figure_calls(&ch, tenant);
    let minutes_start = at("2025-12-31T22:00:00Z");
    let weeks_start = at("2024-03-03T00:00:00Z");
    for (bucket, range) in [
        (
            "1w",
            TimeRange::new(weeks_start, weeks_start + TimeDelta::weeks(100)),
        ),
        (
            "1m",
            TimeRange::new(minutes_start, minutes_start + TimeDelta::minutes(1997)),
        ),
    ] {
        let query = FiguresQuery {
            range: range.expect("a valid range"),
            compared: None,
            bucket: bucket.parse().expect("a calendar bucket"),
            time_zone: time_zone("Asia/Kathmandu"),
        };
        let figures = read_figures(&ch, tenant, &query).figures;
        assert!(
            figures
                .iter()
                .all(|figure| !figure.current.buckets.rows.is_empty()),
            "{bucket}"
        );
        assert_each_answer_is_its_metrics(&ch, tenant, &figures);
    }
}

#[test]
#[ignore = "needs the services"]
fn without_a_compared_period_the_figures_answer_the_current_one() {
    let ch = connect();
    let tenant = ch.new_tenant();
    write_figure_calls(&ch, tenant);
    let figures = read_figures(&ch, tenant, &figures_query(None)).figures;
    assert_eq!(figures.len(), Figure::ALL.len());
    assert!(figures.iter().all(|figure| figure.compared.is_none()));
    assert_each_answer_is_its_metrics(&ch, tenant, &figures);
}

// Call 1, the tenant's first, falls before the range, which the figures' own lines never reach.
// Another tenant's line falls earlier still, and the test user reads every tenant's rows, so only
// the statement's own tenant condition keeps it out.
#[test]
#[ignore = "needs the services"]
fn the_figures_name_the_tenants_first_line_before_their_periods() {
    let ch = connect();
    let tenant = ch.new_tenant();
    write_figure_calls(&ch, tenant);
    let other = ch.new_tenant();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, stream, session_id, \
             output) VALUES ('{other}', {}, '2025-06-01 00:00:00', '2025-06-01 00:00:00', \
             'claude-code.transcript', {}, 1)",
            id_literal_for(other, 1),
            id_literal_for(other, 21)
        ),
        &[],
    );
    ch.store_call_lines(other);
    assert_eq!(
        read_figures(&ch, tenant, &figures_query(None)).first_line_at,
        Some(at("2025-12-31T22:59:59.999999999Z"))
    );
}

// The metric answers a series that keeps no dimension, an overall one, as one group of empty
// buckets over a range with no records, and every other answer with no rows.
#[test]
#[ignore = "needs the services"]
fn with_no_lines_only_the_overall_series_answer_and_none_names_a_first_line() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let FiguresAnswer {
        figures,
        first_line_at,
    } = read_figures(&ch, tenant, &figures_query(None));
    assert_eq!(first_line_at, None);
    for figure in &figures {
        for (part, answer) in query_answers(figure) {
            assert_eq!(
                answer.rows.is_empty(),
                !part.ends_with("overall"),
                "{:?} {part}",
                figure.figure
            );
            assert!(answer.rows.iter().all(|row| row.samples == 0));
        }
    }
    assert_each_answer_is_its_metrics(&ch, tenant, &figures);
}

#[test]
#[ignore = "needs the services"]
fn a_compared_period_with_no_calls_answers_as_the_metrics_do() {
    let ch = connect();
    let tenant = ch.new_tenant();
    write_figure_calls(&ch, tenant);
    let figures = read_figures(
        &ch,
        tenant,
        &figures_query(Some(span("2025-06-01T01:00:00Z", "2025-06-01T03:00:00Z"))),
    )
    .figures;
    assert_each_answer_is_its_metrics(&ch, tenant, &figures);
}
