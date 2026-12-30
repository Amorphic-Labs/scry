//! Tests of the latency views and metrics against ClickHouse (`just test-int scry-feature-latency`).
//! Each test makes random tenants.

use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use scry_query::test_util::{column, metric_query};
use scry_query::{
    CompiledQuery, MetricDef, MetricQuery, MetricRow, SlowTag, SlowTagSql, TenantCondition,
    TimeRange, claude_code_turn_spans_sql,
};
use scry_schema::{MigrationSet, TenantId};
use scry_store::core_migrations;
use scry_store::test_util::{
    Bound, Filter, HttpClickHouse as ClickHouse, Link, MetricFixture, MetricPushdown, Pushdown,
    ReadCount, ViewPushdown, WriteFixture, assert_additive, assert_column_types,
    assert_filters_reach_the_reads, assert_metrics_read_only_their_tenant,
    assert_view_reads_are_bounded, assert_views_keep_their_contract,
    assert_views_read_only_their_tenant, id_literal_for, links_insert_sql,
};

/// The ClickHouse migration sets the feature's tests apply: core's, then the feature's.
fn sets() -> [MigrationSet; 2] {
    [core_migrations(), scry_feature_latency::migrations()]
}

/// This worktree's test database of [`sets`], as the test user.
fn connect() -> ClickHouse {
    ClickHouse::migrated_for(&sets())
}

/// `text`, an RFC 3339 time.
fn at(text: &str) -> DateTime<Utc> {
    text.parse().expect("an RFC 3339 time")
}

/// The day [`write_latency`]'s rows fall in, the one the pushdown checks plan over.
fn range() -> TimeRange {
    TimeRange::new(at("2026-01-01T00:00:00Z"), at("2026-01-02T00:00:00Z")).expect("a valid range")
}

/// The latency metric `id`, as the registry holds it.
fn metric_def(id: &str) -> MetricDef {
    let id = id.parse().expect("a valid metric id");
    scry_feature_latency::metrics()
        .find(|def| def.id == id)
        .expect("latency defines it")
}

/// Runs `sql`, one insert per statement, as `ch`'s test user.
fn insert(ch: &ClickHouse, statements: &[String]) {
    for sql in statements {
        ch.run(sql, &[]);
    }
}

/// Writes `tenant`'s rows on 2026-01-01 to every table a latency view reads.
///
/// - Claude Code call 10 (model `m-a`) took 5 s with its first token at 1 s, by its OTel
///   facet; its output, 40 tokens, is only on its end fact, and one failed attempt was retried
///   as it. Call 11, of the same turn, has no facet, so no duration.
/// - Codex call 20 (model `m-b`, 520 tokens) took 3 s by its `codex.sampling` span (`span_of`),
///   with its first token at 400 ms by its `response.completed` facet (`tier_of`), which isn't a
///   call of its own: its session has a rollout call of its model.
/// - Claude Code turn 3 ran 00:09 to its latest end report, 00:11:30, under interaction span
///   40, which reaches it through call 10's `llm_request` span; interaction 42, in the same
///   trace, is no call span's parent. Codex turn 4 ran 00:19 to 00:21, its first token at
///   450 ms. Claude Code turn 5, from 00:40, has no end report yet.
/// - Error 50, a 429 `rate_limit`, names call 10; Codex error 51 names no call.
/// - Tool call 60 (`Bash`) ran 2 s.
fn write_latency(ch: &ClickHouse, tenant: TenantId) {
    write_calls(ch, tenant);
    write_turns(ch, tenant);
    write_errors(ch, tenant);
    write_tool_call(ch, tenant);
    ch.store_call_lines(tenant);
}

/// The sessions, turns and calls of [`write_latency`]'s rows, of `tenant`.
struct Ids {
    cc_session: String,
    codex_session: String,
    cc_turn: String,
    codex_turn: String,
    call: String,
}

impl Ids {
    fn of(tenant: TenantId) -> Self {
        let id = |n| id_literal_for(tenant, n);
        Self {
            cc_session: id(1),
            codex_session: id(2),
            cc_turn: id(3),
            codex_turn: id(4),
            call: id(10),
        }
    }
}

/// The day [`write_latency`] writes.
const DAY: &str = "2026-01-01";

/// [`write_latency`]'s calls, their timing facts and their links.
fn write_calls(ch: &ClickHouse, tenant: TenantId) {
    let id = |n| id_literal_for(tenant, n);
    let Ids {
        cc_session,
        codex_session,
        cc_turn,
        codex_turn,
        call,
    } = Ids::of(tenant);
    let (untimed_call, attempt) = (id(11), id(12));
    let (codex_call, sampling, tier_facet) = (id(20), id(21), id(22));
    let day = DAY;
    insert(
        ch,
        &[
            format!(
                "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, stream, \
                 session_id, turn_id, claude_code_api_request_id, served_model, requested_model, \
                 output) VALUES \
                 ('{tenant}', {call}, '{day} 00:10:00', '{day} 00:10:00', \
                  'claude-code.transcript', {cc_session}, {cc_turn}, {attempt}, 'm-a', NULL, NULL), \
                 ('{tenant}', {untimed_call}, '{day} 00:12:00', '{day} 00:12:00', \
                  'claude-code.transcript', {cc_session}, {cc_turn}, NULL, 'm-a', NULL, 7), \
                 ('{tenant}', {codex_call}, '{day} 00:20:00', '{day} 00:20:00', 'codex.rollout', \
                  {codex_session}, {codex_turn}, NULL, 'm-b', 'm-b', 520)"
            ),
            format!(
                "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
                 account, duration_ms, ttft_ms, requested_model) VALUES \
                 ('{tenant}', {call}, '{day} 00:10:05', 'claude-code.otel', {cc_session}, 'acct', \
                  5000, 1000, NULL), \
                 ('{tenant}', {tier_facet}, '{day} 00:20:03', 'codex.otel', {codex_session}, NULL, \
                  NULL, 400, 'm-b')"
            ),
            format!(
                "INSERT INTO core_claude_code_api_request (tenant_id, event_id, ts, stream, \
                 session_id, requested_speed) VALUES ('{tenant}', {attempt}, '{day} 00:10:00', \
                 'claude-code.otel', {cc_session}, 'standard')"
            ),
            format!(
                "INSERT INTO core_claude_code_llm_call_end (tenant_id, event_id, ts, stream, \
                 session_id, output) VALUES ('{tenant}', {call}, '{day} 00:10:05', \
                 'claude-code.transcript', {cc_session}, 40)"
            ),
            format!(
                "INSERT INTO core_codex_llm_call_span (tenant_id, event_id, ts, stream, session_id, \
                 kind, trace_id, span_id, start_time, end_time) VALUES ('{tenant}', {sampling}, \
                 '{day} 00:20:00', 'codex.otel', {codex_session}, 'codex.sampling', 'trace-x', \
                 'span-x', '{day} 00:20:00', '{day} 00:20:03')"
            ),
            links_insert_sql(
                tenant,
                &[
                    Link {
                        linker: "claude-code.retry",
                        unit: &cc_session,
                        kind: "attempt_of",
                        child: &id(13),
                        parent: &call,
                    },
                    Link {
                        linker: "codex.span",
                        unit: &codex_turn,
                        kind: "span_of",
                        child: &sampling,
                        parent: &codex_call,
                    },
                    Link {
                        linker: "codex.tier",
                        unit: &codex_session,
                        kind: "tier_of",
                        child: &tier_facet,
                        parent: &codex_call,
                    },
                ],
            ),
        ],
    );
}

/// [`write_latency`]'s turns with their ends and interaction spans.
fn write_turns(ch: &ClickHouse, tenant: TenantId) {
    let id = |n| id_literal_for(tenant, n);
    let Ids {
        cc_session,
        codex_session,
        cc_turn,
        codex_turn,
        call,
    } = Ids::of(tenant);
    let day = DAY;
    insert(
        ch,
        &[
            format!(
                "INSERT INTO core_turn (tenant_id, event_id, ts, start_time, stream, session_id, \
                 host, started_by) VALUES \
                 ('{tenant}', {cc_turn}, '{day} 00:09:00', '{day} 00:09:00', \
                  'claude-code.transcript', {cc_session}, 'host-a', 'person'), \
                 ('{tenant}', {codex_turn}, '{day} 00:19:00', '{day} 00:19:00', 'codex.rollout', \
                  {codex_session}, 'host-a', 'harness'), \
                 ('{tenant}', {}, '{day} 00:40:00', '{day} 00:40:00', 'claude-code.transcript', \
                  {cc_session}, 'host-a', 'person')",
                id(5)
            ),
            format!(
                "INSERT INTO core_turn_end (tenant_id, event_id, ts, stream, session_id, turn_id, \
                 end_time, status, codex_ttft_ms) VALUES \
                 ('{tenant}', {}, '{day} 00:11:00', 'claude-code.transcript', {cc_session}, \
                  {cc_turn}, '{day} 00:11:00', 'ok', NULL), \
                 ('{tenant}', {}, '{day} 00:11:30', 'claude-code.hooks', {cc_session}, \
                  {cc_turn}, '{day} 00:11:30', 'ok', NULL), \
                 ('{tenant}', {codex_turn}, '{day} 00:21:00', 'codex.rollout', {codex_session}, \
                  NULL, '{day} 00:21:00', 'ok', 450)",
                id(30),
                id(31)
            ),
            // Interaction 42 sorts first in turn 3's trace, so a join that reached the trace's
            // interactions without the parent span would take it.
            format!(
                "INSERT INTO core_claude_code_span (tenant_id, event_id, ts, session_id, kind, \
                 trace_id, span_id, parent_span_id, start_time, end_time, step_event_id) VALUES \
                 ('{tenant}', {}, '{day} 00:09:00', {cc_session}, 'claude_code.interaction', \
                  'trace-c', 'a1', NULL, '{day} 00:09:00', '{day} 00:11:33', NULL), \
                 ('{tenant}', {}, '{day} 00:10:00', {cc_session}, 'claude_code.llm_request', \
                  'trace-c', 'b1', 'a1', '{day} 00:10:00', '{day} 00:10:05', {call}), \
                 ('{tenant}', {}, '{day} 00:12:00', {cc_session}, 'claude_code.interaction', \
                  'trace-c', 'a0', NULL, '{day} 00:12:00', '{day} 00:13:00', NULL)",
                id(40),
                id(41),
                id(42)
            ),
        ],
    );
}

/// [`write_latency`]'s errors.
fn write_errors(ch: &ClickHouse, tenant: TenantId) {
    let Ids {
        cc_session,
        codex_session,
        cc_turn,
        codex_turn,
        call,
    } = Ids::of(tenant);
    let (rate_limit, codex_error) = (id_literal_for(tenant, 50), id_literal_for(tenant, 51));
    let day = DAY;
    insert(
        ch,
        &[format!(
            "INSERT INTO core_error (tenant_id, event_id, ts, stream, session_id, turn_id, \
             llm_call_id, class, http_status, is_retryable) VALUES \
             ('{tenant}', {rate_limit}, '{day} 00:10:01', 'claude-code.otel', {cc_session}, \
              {cc_turn}, {call}, 'rate_limit', 429, true), \
             ('{tenant}', {codex_error}, '{day} 00:20:01', 'codex.rollout', {codex_session}, \
              {codex_turn}, NULL, NULL, NULL, NULL)"
        )],
    );
}

/// [`write_latency`]'s tool call and its end.
fn write_tool_call(ch: &ClickHouse, tenant: TenantId) {
    let Ids { cc_session, .. } = Ids::of(tenant);
    let tool_call = id_literal_for(tenant, 60);
    let day = DAY;
    insert(
        ch,
        &[
            format!(
                "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, name, \
                 kind, start_time) VALUES ('{tenant}', {tool_call}, '{day} 00:30:00', \
                 'claude-code.transcript', {cc_session}, 'Bash', 'builtin', '{day} 00:30:00')"
            ),
            format!(
                "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, \
                 end_time, status) VALUES ('{tenant}', {tool_call}, '{day} 00:30:02', \
                 'claude-code.transcript', {cc_session}, '{day} 00:30:02', 'ok')"
            ),
        ],
    );
}

/// `llm_calls` reads the stored call lines in range, which carry each call's timing; their
/// sessions' newest batch headers form an `IN` set, which a plan doesn't show as a read.
const CALL_READS: &[(&str, Bound)] = &[("core_llm_call_line", Bound::Range)];

/// Each threshold view reads the stored thresholds of the days in range, by key, its days' newest
/// headers forming an `IN` set, which a plan doesn't show as a read.
const THRESHOLD_READS: &[(&str, Bound)] = &[("core_slow_threshold", Bound::Key("day"))];

/// `latency.slow_calls` reads the calls and their thresholds.
static SLOW_READS: LazyLock<Vec<(&str, Bound)>> =
    LazyLock::new(|| [CALL_READS, THRESHOLD_READS].concat());

/// `latency.errors` reads the errors in range, and `llm_calls` for their calls' attribution.
static ERROR_READS: LazyLock<Vec<(&str, Bound)>> =
    LazyLock::new(|| [&[("core_error", Bound::Range)], CALL_READS].concat());

/// `turn_latencies` reads the turns in range, then their ends, interaction spans, the spans of
/// the interactions' calls and the calls, by the turns' sessions.
const TURN_READS: &[(&str, Bound)] = &[
    ("core_turn", Bound::Range),
    ("core_turn_end", Bound::Key("session_id")),
    ("core_claude_code_span", Bound::Key("session_id")),
    ("core_claude_code_span", Bound::Key("session_id")),
    ("core_llm_call", Bound::Key("session_id")),
];

/// What a metric's plan must show: each table its records read with the bound that limits it
/// (the first the samples' table), and a `harness` filter on the samples' read, over `column`.
fn pushdown(reads: &'static [(&'static str, Bound)], column: &'static str) -> Pushdown {
    Pushdown {
        reads,
        tenant_only: &[],
        filter: Some(Filter {
            dimension: "harness",
            value: "codex",
            column,
        }),
    }
}

/// Each metric id with what its plan must show.
fn pushdowns() -> [(&'static str, Pushdown); 9] {
    [
        ("latency.request_ms", pushdown(CALL_READS, "harness")),
        ("latency.ttft_ms", pushdown(CALL_READS, "harness")),
        (
            "latency.output_tokens_per_s",
            pushdown(CALL_READS, "harness"),
        ),
        ("latency.attempts_per_call", pushdown(CALL_READS, "harness")),
        ("latency.coverage", pushdown(CALL_READS, "harness")),
        ("latency.slow_calls", pushdown(&SLOW_READS, "harness")),
        // The plan names the `errors` view's `harness`, computed from `stream` in the same read.
        ("latency.errors", pushdown(&ERROR_READS, "harness")),
        ("latency.turn_ms", pushdown(TURN_READS, "stream")),
        ("latency.turn_ttft_ms", pushdown(TURN_READS, "stream")),
    ]
}

// A metric the feature defines without a pushdown fails here, before any test that needs one.
#[test]
fn every_metric_has_one_pushdown_and_every_pushdown_a_metric() {
    let mut defined: Vec<String> = scry_feature_latency::metrics()
        .map(|def| def.id.to_string())
        .collect();
    defined.sort_unstable();
    let mut declared: Vec<&str> = pushdowns().map(|(id, _)| id).to_vec();
    declared.sort_unstable();
    assert_eq!(defined, declared);
}

#[test]
#[ignore = "needs the services"]
fn every_metric_outputs_the_types_its_definition_declares() {
    let ch = connect();
    for def in scry_feature_latency::metrics() {
        assert_column_types(&ch, &def);
    }
}

#[test]
#[ignore = "needs the services"]
fn every_metric_adds_up_across_dimensions_and_buckets() {
    let ch = connect();
    for def in scry_feature_latency::metrics() {
        let tenant = ch.new_tenant();
        write_latency(&ch, tenant);
        write_new_years_eve(&ch, tenant);
        write_retried_call(&ch, tenant);
        assert_additive(&ch, &def, tenant, range());
    }
}

#[test]
#[ignore = "needs the services"]
fn every_metric_limits_each_read_and_filters_its_samples_read() {
    let pushdowns: Vec<_> = pushdowns()
        .into_iter()
        .map(|(id, pushdown)| (metric_def(id), pushdown))
        .collect();
    let metrics: Vec<_> = pushdowns
        .iter()
        .map(|(def, pushdown)| MetricPushdown {
            def,
            write: write_latency_beside_thresholds,
            pushdown,
            read_count: ReadCount::PerEntry,
        })
        .collect();
    assert_filters_reach_the_reads(&sets(), &metrics);
}

#[test]
#[ignore = "needs the services"]
fn every_metric_reads_only_its_tenant() {
    let defs: Vec<_> = scry_feature_latency::metrics().collect();
    let metrics: Vec<_> = defs
        .iter()
        .map(|def| MetricFixture {
            def,
            write: write_latency,
        })
        .collect();
    assert_metrics_read_only_their_tenant(&sets(), range(), &metrics);
}

#[test]
#[ignore = "needs the services"]
fn every_view_keeps_the_records_views_contract() {
    assert_views_keep_their_contract(&connect());
}

// Each view bounds every read itself and reads only its tenant, with or without a metric over it.
#[test]
#[ignore = "needs the services"]
fn every_view_limits_each_read_and_reads_only_its_tenant() {
    let views: [(_, _, WriteFixture); 3] = [
        ("turn_latencies", TURN_READS, write_latency),
        (
            "model_slow_thresholds",
            THRESHOLD_READS,
            write_new_years_eve,
        ),
        ("tool_slow_thresholds", THRESHOLD_READS, write_new_years_eve),
    ];
    let view_pushdowns = views.map(|(view, reads, write)| ViewPushdown {
        view,
        write,
        reads,
        tenant_only: &[],
    });
    assert_view_reads_are_bounded(&sets(), &view_pushdowns);
    let view_fixtures: Vec<_> = views
        .iter()
        .map(|&(view, _, write)| (view, write))
        .collect();
    assert_views_read_only_their_tenant(&sets(), &view_fixtures);
}

/// [`write_latency`] beside [`write_new_years_eve`], so a plan reads the calls and a threshold of
/// each kind.
fn write_latency_beside_thresholds(ch: &ClickHouse, tenant: TenantId) {
    write_latency(ch, tenant);
    write_new_years_eve(ch, tenant);
}

/// Writes `tenant`'s 20 timed Claude Code calls of `m-a` and 20 timed `Bash` calls on 2025-12-31,
/// and stores the thresholds they count toward, so [`range`]'s day has a threshold of each.
fn write_new_years_eve(ch: &ClickHouse, tenant: TenantId) {
    let id = |n| id_literal_for(tenant, n);
    let session = id(1);
    let rows = |row: &dyn Fn(String, u32) -> String| -> String {
        (0..20)
            .map(|k| row(id(100 + k), k))
            .collect::<Vec<_>>()
            .join(", ")
    };
    insert(
        ch,
        &[
            format!(
                "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, \
                 served_model) VALUES {}",
                rows(&|call, k| format!(
                    "('{tenant}', {call}, '2025-12-31 00:{k:02}:00', 'claude-code.transcript', \
                     {session}, 'm-a')"
                ))
            ),
            format!(
                "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
                 duration_ms) VALUES {}",
                rows(&|call, k| format!(
                    "('{tenant}', {call}, '2025-12-31 00:{k:02}:00', 'claude-code.otel', \
                     {session}, {})",
                    (k + 1) * 10
                ))
            ),
            format!(
                "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, name, \
                 kind, start_time, end_time) VALUES {}",
                rows(&|call, k| format!(
                    "('{tenant}', {call}, '2025-12-31 01:{k:02}:00', 'claude-code.transcript', \
                     {session}, 'Bash', 'builtin', '2025-12-31 01:{k:02}:00', \
                     '2025-12-31 01:{k:02}:01')"
                ))
            ),
        ],
    );
    ch.store_call_lines(tenant);
    ch.store_session_steps(tenant);
    ch.store_slow_thresholds(tenant);
}

/// Writes `tenant`'s Claude Code call 70 of `m-a` at 01:10 on [`DAY`], in a session of its own:
/// 3 s by its facet, with one failed attempt retried as it. Over [`write_new_years_eve`]'s
/// threshold it is slow, as [`write_latency`]'s call 10 is, an hour later.
fn write_retried_call(ch: &ClickHouse, tenant: TenantId) {
    let id = |n| id_literal_for(tenant, n);
    let (session, call, attempt) = (id(6), id(70), id(71));
    let day = DAY;
    insert(
        ch,
        &[
            format!(
                "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, stream, \
                 session_id, claude_code_api_request_id, served_model) VALUES ('{tenant}', \
                 {call}, '{day} 01:10:00', '{day} 01:10:00', 'claude-code.transcript', \
                 {session}, {attempt}, 'm-a')"
            ),
            format!(
                "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
                 account, duration_ms, ttft_ms) VALUES ('{tenant}', {call}, '{day} 01:10:03', \
                 'claude-code.otel', {session}, 'acct', 3000, 500)"
            ),
            format!(
                "INSERT INTO core_claude_code_api_request (tenant_id, event_id, ts, stream, \
                 session_id, requested_speed) VALUES ('{tenant}', {attempt}, '{day} 01:10:00', \
                 'claude-code.otel', {session}, 'standard')"
            ),
            links_insert_sql(
                tenant,
                &[Link {
                    linker: "claude-code.retry",
                    unit: &session,
                    kind: "attempt_of",
                    child: &id(72),
                    parent: &call,
                }],
            ),
        ],
    );
    ch.store_call_lines(tenant);
}

/// A row of a total over [`range`] with `dimensions`, `samples` and `values`.
fn total(dimensions: &[Option<&str>], samples: u64, values: &[Option<f64>]) -> MetricRow {
    MetricRow {
        start: range().start(),
        dimensions: dimensions.iter().map(|d| d.map(str::to_owned)).collect(),
        samples,
        values: values.into(),
    }
}

/// Every value of the totals of `id` over [`write_latency`]'s day, keeping `group_by` and
/// filtering on `filters`.
fn totals(
    ch: &ClickHouse,
    tenant: TenantId,
    id: &str,
    group_by: &[&str],
    filters: &[(&str, &str)],
) -> Vec<MetricRow> {
    totals_over(&ch.reading(tenant), id, range(), group_by, filters)
}

#[test]
#[ignore = "needs the services"]
fn the_metrics_answer_each_calls_timing_each_turns_and_each_error() {
    let ch = connect();
    let tenant = ch.new_tenant();
    write_latency(&ch, tenant);
    let answer = |id, group_by: &[&str], filters| totals(&ch, tenant, id, group_by, filters);
    let (cc, codex) = (Some("claude-code"), Some("codex"));
    let one = |v: f64| [Some(v); 3];

    // Claude Code's from its facet, Codex's from its span and its tier facet.
    assert_eq!(
        answer("latency.request_ms", &["harness"], &[]),
        [
            total(&[cc], 1, &one(5000.0)),
            total(&[codex], 1, &one(3000.0))
        ]
    );
    assert_eq!(
        answer("latency.ttft_ms", &["harness"], &[]),
        [
            total(&[cc], 1, &one(1000.0)),
            total(&[codex], 1, &one(400.0))
        ]
    );
    // 40 tokens, from call 10's end fact, over 4 s; 520 over 2.6 s.
    assert_eq!(
        answer("latency.output_tokens_per_s", &["harness"], &[]),
        [
            total(&[cc], 1, &[Some(10.0)]),
            total(&[codex], 1, &[Some(200.0)])
        ]
    );
    // Each call's starter is its turn's.
    assert_eq!(
        answer("latency.request_ms", &["started_by"], &[]),
        [
            total(&[Some("harness")], 1, &one(3000.0)),
            total(&[Some("person")], 1, &one(5000.0))
        ]
    );
    // Only call 10 names its own attempt.
    assert_eq!(
        answer("latency.attempts_per_call", &[], &[]),
        [total(&[], 1, &[Some(2.0), Some(1.0)])]
    );
    assert_eq!(
        answer("latency.coverage", &[], &[]),
        [total(
            &[],
            3,
            &[Some(3.0), Some(2.0), Some(2.0), Some(1.0 / 3.0)]
        )]
    );
    // No model has a threshold, so no call is slow.
    assert_eq!(
        answer("latency.slow_calls", &[], &[]),
        [total(&[], 2, &[Some(0.0), Some(0.0)])]
    );

    // The seeded "Rate-limit burst" monitor's read, and the errors by their call's model.
    assert_eq!(
        answer("latency.errors", &["harness"], &[("class", "rate_limit")]),
        [total(&[cc], 1, &[Some(1.0)])]
    );
    assert_eq!(
        answer("latency.errors", &["http_status", "model"], &[]),
        [
            total(&[Some("429"), Some("m-a")], 1, &[Some(1.0)]),
            total(&[None, None], 1, &[Some(1.0)])
        ]
    );

    // Turn 3 ends at its latest report.
    assert_eq!(
        answer("latency.turn_ms", &["harness"], &[]),
        [
            total(&[cc], 1, &one(150_000.0)),
            total(&[codex], 1, &one(120_000.0))
        ]
    );
    assert_eq!(
        answer("latency.turn_ttft_ms", &["harness"], &[]),
        [total(&[codex], 1, &one(450.0))]
    );
}

// A timing fact that lands after its session's lines were stored shows once the link loop stores
// the session again: a facet queues its call's session, a span's turn batch and a failed
// attempt's session batch queue theirs (scry-server's `core.call_lines` consumer).
#[test]
#[ignore = "needs the services"]
fn a_late_timing_fact_shows_once_its_session_is_stored_again() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let id = |n| id_literal_for(tenant, n);
    let Ids {
        cc_session,
        codex_session,
        cc_turn,
        codex_turn,
        call,
    } = Ids::of(tenant);
    let (attempt, codex_call, sampling) = (id(12), id(20), id(21));
    let day = DAY;
    insert(
        &ch,
        &[format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, stream, session_id, \
             turn_id, claude_code_api_request_id, served_model, output) VALUES \
             ('{tenant}', {call}, '{day} 00:10:00', '{day} 00:10:00', 'claude-code.transcript', \
              {cc_session}, {cc_turn}, {attempt}, 'm-a', 40), \
             ('{tenant}', {codex_call}, '{day} 00:20:00', '{day} 00:20:00', 'codex.rollout', \
              {codex_session}, {codex_turn}, NULL, 'm-b', 520)"
        )],
    );
    ch.store_call_lines(tenant);
    let answer = |id| totals(&ch, tenant, id, &["harness"], &[]);
    let (cc, codex) = (Some("claude-code"), Some("codex"));
    assert_eq!(answer("latency.request_ms"), []);
    assert_eq!(
        answer("latency.attempts_per_call"),
        [total(&[cc], 1, &[Some(1.0), Some(0.0)])]
    );

    insert(
        &ch,
        &[
            format!(
                "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
                 duration_ms, ttft_ms) VALUES ('{tenant}', {call}, '{day} 00:10:05', \
                 'claude-code.otel', {cc_session}, 5000, 1000)"
            ),
            format!(
                "INSERT INTO core_codex_llm_call_span (tenant_id, event_id, ts, stream, session_id, \
                 kind, trace_id, span_id, start_time, end_time) VALUES ('{tenant}', {sampling}, \
                 '{day} 00:20:00', 'codex.otel', {codex_session}, 'codex.sampling', 'trace-x', \
                 'span-x', '{day} 00:20:00', '{day} 00:20:03')"
            ),
            links_insert_sql(
                tenant,
                &[
                    Link {
                        linker: "claude-code.retry",
                        unit: &cc_session,
                        kind: "attempt_of",
                        child: &id(13),
                        parent: &call,
                    },
                    Link {
                        linker: "codex.span",
                        unit: &codex_turn,
                        kind: "span_of",
                        child: &sampling,
                        parent: &codex_call,
                    },
                ],
            ),
        ],
    );
    assert_eq!(
        answer("latency.request_ms"),
        [],
        "stored lines hold their facts as of their batch"
    );
    ch.store_call_lines(tenant);
    let one = |v: f64| [Some(v); 3];
    assert_eq!(
        answer("latency.request_ms"),
        [
            total(&[cc], 1, &one(5000.0)),
            total(&[codex], 1, &one(3000.0))
        ]
    );
    assert_eq!(
        answer("latency.attempts_per_call"),
        [total(&[cc], 1, &[Some(2.0), Some(1.0)])]
    );
}

// A Claude Code call's end fact can, rarely, sit under another session than its call, and still
// gives the call its output, as `call_end` looks it up by the call's id.
#[test]
#[ignore = "needs the services"]
fn a_calls_end_fact_under_another_session_gives_its_output() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let Ids {
        cc_session,
        codex_session: other_session,
        call,
        ..
    } = Ids::of(tenant);
    let day = DAY;
    insert(
        &ch,
        &[
            format!(
                "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, \
                 served_model) VALUES ('{tenant}', {call}, '{day} 00:10:00', \
                 'claude-code.transcript', {cc_session}, 'm-a')"
            ),
            format!(
                "INSERT INTO core_claude_code_llm_call_end (tenant_id, event_id, ts, stream, \
                 session_id, output) VALUES ('{tenant}', {call}, '{day} 00:10:05', \
                 'claude-code.transcript', {other_session}, 40)"
            ),
        ],
    );
    ch.store_call_lines(tenant);
    assert_eq!(
        ch.reading(tenant).fetch(&CompiledQuery::<()>::over(
            range(),
            "SELECT output FROM llm_calls",
            Vec::new()
        )),
        ["40"]
    );
}

// `turn_latencies` copies `claude_code_turn_spans_sql`'s join, which the sessions feature reads
// over a session's whole life: both reach the same turns' interactions.
#[test]
#[ignore = "needs the services"]
fn a_turns_interaction_is_the_one_the_shared_spans_reach() {
    let ch = connect();
    let tenant = ch.new_tenant();
    write_latency(&ch, tenant);
    let read = |sql: String| {
        ch.reading(tenant)
            .fetch(&CompiledQuery::<()>::over(range(), sql, Vec::new()))
    };
    let shared = read(format!(
        "SELECT lower(hex(turn_id)), duration_ms FROM ({}) ORDER BY ALL",
        claude_code_turn_spans_sql(TenantCondition::Setting, "1")
    ));
    assert_eq!(shared.len(), 1, "interaction 42 names no turn: {shared:?}");
    assert_eq!(
        read(
            "SELECT lower(hex(turn_id)), interaction_ms FROM turn_latencies \
             WHERE interaction_ms IS NOT NULL ORDER BY ALL"
                .to_owned()
        ),
        shared
    );
}

/// The UTC day the threshold tests read: from its noon, so a threshold read from `from` − 7 days
/// rather than from the day's midnight would cut its window's first morning.
fn day_nine() -> TimeRange {
    TimeRange::new(at("2026-01-09T12:00:00Z"), at("2026-01-10T00:00:00Z")).expect("a valid range")
}

/// 2026-01-`day` at `minute` minutes past midnight, plus `ms` milliseconds, as SQL time text.
fn january_ts_sql(day: u32, minute: u32, ms: u32) -> String {
    format!(
        "2026-01-{day:02} {:02}:{:02}:{:02}.{:03}",
        minute / 60,
        minute % 60,
        ms / 1000,
        ms % 1000
    )
}

/// Writes `tenant`'s model calls around [`day_nine`].
///
/// Model `m-busy` has 196 timed calls from 2026-01-02 to 2026-01-08, 28 a day from 00:30, with
/// durations 10 ms to 1,960 ms, each third a Claude Code call timed by its facet, a Claude Code
/// side request (a facet with no call), or a Codex call timed by its sampling span, so its p95
/// over them is 1,862.5 ms. `m-thin` has 19 timed calls over those days, one short of a
/// threshold. Each day also has a Claude Code call of `m-busy` with no facet and a Codex call
/// whose span ends before it starts, and 2026-01-05 a Codex call whose 50 s span only a
/// superseded batch of its turn's links names. A slow `m-busy` call on 2026-01-01 falls
/// before every window. On 2026-01-09 after noon, `m-busy` has a 5 s and a 100 ms call, and
/// `m-thin` a 999 s one; on 2026-01-10, `m-busy` has a 1,870 ms call. The first Claude Code call
/// has two iterations, so two stored lines, and still counts once.
fn write_model_week(ch: &ClickHouse, tenant: TenantId) {
    write_claude_code_week(ch, tenant);
    write_codex_week(ch, tenant);
    ch.store_slow_thresholds(tenant);
}

/// How Claude Code records a model request.
#[derive(Clone, Copy)]
enum Record {
    /// A call row, beside its facet when timed.
    Call,
    /// A side request: a facet with no call row.
    SideRequest,
}

/// [`write_model_week`]'s Claude Code calls and side requests.
fn write_claude_code_week(ch: &ClickHouse, tenant: TenantId) {
    let id = |n| id_literal_for(tenant, n);
    let session = id(1);
    let (mut calls, mut facets, mut iterations) = (vec![], vec![], vec![]);
    let mut next = 100;
    let mut event = || {
        next += 1;
        id(next)
    };
    // A Claude Code request of `model` at `ts`, timed by its facet when `ms` is given; returns its
    // id.
    let mut claude_code = |ts: &str, model: &str, ms: Option<u32>, record: Record| {
        let call = event();
        match record {
            Record::Call => calls.push(format!(
                "('{tenant}', {call}, '{ts}', 'claude-code.transcript', {session}, '{model}')"
            )),
            Record::SideRequest => {}
        }
        if let Some(ms) = ms {
            facets.push(format!(
                "('{tenant}', {call}, '{ts}', 'claude-code.otel', {session}, '{model}', {ms})"
            ));
        }
        call
    };
    for k in 0..196 {
        let (day, minute) = (2 + k / 28, 30 + (k % 28) * 30);
        let ms = (k + 1) * 10;
        let ts = january_ts_sql(day, minute, 0);
        match k % 3 {
            0 => {
                let call = claude_code(&ts, "m-busy", Some(ms), Record::Call);
                // The first timed call has two iterations, so two stored lines, and counts once.
                if k == 0 {
                    for (n, iteration) in [(900, 0), (901, 1)] {
                        iterations.push(format!(
                            "('{tenant}', {}, '{ts}', 'claude-code.transcript', {session}, {call}, \
                             {iteration}, 'm-busy', 5)",
                            id(n)
                        ));
                    }
                }
            }
            1 => {
                claude_code(&ts, "m-busy", Some(ms), Record::SideRequest);
            }
            _ => {}
        }
    }
    for k in 0..19 {
        let (day, minute) = (2 + k % 7, 60 + k / 7 * 30);
        claude_code(
            &january_ts_sql(day, minute, 0),
            "m-thin",
            Some(50 + k % 2 * 10),
            Record::Call,
        );
    }
    for day in 2..=8 {
        claude_code(&january_ts_sql(day, 120, 0), "m-busy", None, Record::Call);
    }
    for (ts, model, ms) in [
        ("2026-01-01 23:00:00".to_owned(), "m-busy", 999_999),
        (january_ts_sql(9, 780, 0), "m-busy", 5000),
        (january_ts_sql(9, 810, 0), "m-busy", 100),
        (january_ts_sql(9, 780, 0), "m-thin", 999_999),
        (january_ts_sql(10, 600, 0), "m-busy", 1870),
    ] {
        claude_code(&ts, model, Some(ms), Record::Call);
    }
    insert(
        ch,
        &[
            format!(
                "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, \
                 served_model) VALUES {}",
                calls.join(", ")
            ),
            format!(
                "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
                 requested_model, duration_ms) VALUES {}",
                facets.join(", ")
            ),
            format!(
                "INSERT INTO core_claude_code_llm_call_iteration (tenant_id, event_id, ts, stream, \
                 session_id, parent_event_id, iteration, model, output) VALUES {}",
                iterations.join(", ")
            ),
        ],
    );
    ch.store_call_lines(tenant);
}

/// [`write_model_week`]'s Codex calls, their spans and their turn's links.
fn write_codex_week(ch: &ClickHouse, tenant: TenantId) {
    let id = |n| id_literal_for(tenant, n);
    let (codex_session, codex_turn) = (id(2), id(4));
    let (mut calls, mut spans) = (vec![], vec![]);
    let mut next = 500;
    let mut event = || {
        next += 1;
        id(next)
    };
    // A Codex call of `m-busy` with its sampling span, as (span, call).
    let mut codex = |ts: &str, start: &str, end: &str| {
        let (call, span) = (event(), event());
        calls.push(format!(
            "('{tenant}', {call}, '{ts}', 'codex.rollout', {codex_session}, {codex_turn}, \
             'm-busy')"
        ));
        spans.push(format!(
            "('{tenant}', {span}, '{ts}', 'codex.otel', {codex_session}, 'codex.sampling', \
             't', {span}, '{start}', '{end}')"
        ));
        (span, call)
    };
    let mut span_links = vec![];
    for k in (0..196).filter(|k| k % 3 == 2) {
        let (day, minute) = (2 + k / 28, 30 + (k % 28) * 30);
        span_links.push(codex(
            &january_ts_sql(day, minute, 0),
            &january_ts_sql(day, minute, 0),
            &january_ts_sql(day, minute, (k + 1) * 10),
        ));
    }
    for day in 2..=8 {
        span_links.push(codex(
            &january_ts_sql(day, 150, 0),
            &january_ts_sql(day, 150, 0),
            &january_ts_sql(day, 149, 0),
        ));
    }
    let stale = [codex(
        &january_ts_sql(5, 160, 0),
        &january_ts_sql(5, 160, 0),
        &january_ts_sql(5, 160, 50_000),
    )];
    // One insert of `span_links` as the turn's batch of `span_of` links.
    let batch = |span_links: &[(String, String)]| {
        let edges: Vec<_> = span_links
            .iter()
            .map(|(span, call)| Link {
                linker: "codex.span",
                unit: &codex_turn,
                kind: "span_of",
                child: span,
                parent: call,
            })
            .collect();
        links_insert_sql(tenant, &edges)
    };
    insert(
        ch,
        &[
            format!(
                "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, \
                 turn_id, served_model) VALUES {}",
                calls.join(", ")
            ),
            format!(
                "INSERT INTO core_codex_llm_call_span (tenant_id, event_id, ts, stream, session_id, \
                 kind, trace_id, span_id, start_time, end_time) VALUES {}",
                spans.join(", ")
            ),
            // A batch the turn's current one, written after it, supersedes.
            batch(&stale),
            batch(&span_links),
        ],
    );
    ch.store_call_lines(tenant);
}

/// Where a tool call's end is recorded.
enum End {
    /// On its end fact, at this time.
    Fact(String),
    /// On its own row, at this time.
    Row(String),
}

/// Writes `tenant`'s tool calls before [`day_nine`]: 20 `Bash` calls of 100 ms to 2 s by their
/// end facts, 5 on the morning of 2026-01-02 and the rest on 2026-01-08, so their p95 is
/// 1,905 ms, and one whose end precedes its start; 19 `Read` calls, one on 2026-01-02 and the
/// rest on 2026-01-08, one short of a threshold. On 2026-01-09 after noon, a 5 s and a 1,905 ms
/// `Bash` call and a 999 s `Read` call, ended on their rows. Stores their steps and the thresholds
/// they count toward.
fn write_tool_week(ch: &ClickHouse, tenant: TenantId) {
    let id = |n| id_literal_for(tenant, n);
    let session = id(1);
    let (mut calls, mut ends) = (vec![], vec![]);
    let mut call = |n: u32, tool: &str, start: String, end: End| {
        let row_end = match &end {
            End::Fact(_) => "NULL".to_owned(),
            End::Row(at) => format!("'{at}'"),
        };
        calls.push(format!(
            "('{tenant}', {}, '{start}', 'claude-code.transcript', {session}, '{tool}', 'builtin', \
             '{start}', {row_end})",
            id(n)
        ));
        if let End::Fact(at) = end {
            ends.push(format!(
                "('{tenant}', {}, '{at}', 'claude-code.transcript', {session}, '{at}', 'ok')",
                id(n)
            ));
        }
    };
    for k in 0..20 {
        let (day, minute) = (if k < 5 { 2 } else { 8 }, 30 + k * 10);
        call(
            1000 + k,
            "Bash",
            january_ts_sql(day, minute, 0),
            End::Fact(january_ts_sql(day, minute, (k + 1) * 100)),
        );
    }
    call(
        1100,
        "Bash",
        january_ts_sql(8, 600, 0),
        End::Fact(january_ts_sql(8, 599, 0)),
    );
    for k in 0..19 {
        let (day, minute) = (if k == 0 { 2 } else { 8 }, 610 + k);
        call(
            1200 + k,
            "Read",
            january_ts_sql(day, minute, 0),
            End::Fact(january_ts_sql(day, minute, (k + 1) * 10)),
        );
    }
    call(
        1103,
        "Bash",
        january_ts_sql(9, 780, 0),
        End::Row(january_ts_sql(9, 780, 5000)),
    );
    call(
        1104,
        "Read",
        january_ts_sql(9, 780, 0),
        End::Row(january_ts_sql(9, 796, 39_000)),
    );
    call(
        1105,
        "Bash",
        january_ts_sql(9, 800, 0),
        End::Row(january_ts_sql(9, 800, 1905)),
    );
    insert(
        ch,
        &[
            format!(
                "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, name, \
                 kind, start_time, end_time) VALUES {}",
                calls.join(", ")
            ),
            format!(
                "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, \
                 end_time, status) VALUES {}",
                ends.join(", ")
            ),
        ],
    );
    ch.store_session_steps(tenant);
    ch.store_slow_thresholds(tenant);
}

/// The metric `id`'s totals over `range`, kept by `group_by` and filtered on `filters`.
fn totals_over(
    reader: &ClickHouse,
    id: &str,
    range: TimeRange,
    group_by: &[&str],
    filters: &[(&str, &str)],
) -> Vec<MetricRow> {
    let query = MetricQuery {
        group_by: Some(group_by.iter().map(|name| column(name)).collect()),
        ..metric_query(range, None, filters)
    };
    reader.fetch_rows(&metric_def(id).compile(&query).expect("compiles").query)
}

// A day's threshold is the p95 of the timed calls of the 7 UTC days before it, read from that
// day's midnight, so a range starting at noon cuts none of its first morning; a thin model has
// none, so none of its calls is slow. Its durations are `llm_calls`' over the same days,
// and each call is judged by its own day's threshold.
#[test]
#[ignore = "needs the services"]
fn a_models_threshold_is_the_p95_of_its_calls_over_the_7_utc_days_before() {
    let ch = connect();
    let tenant = ch.new_tenant();
    write_model_week(&ch, tenant);
    let reader = ch.reading(tenant);
    let read = |range: TimeRange, sql: &str| {
        reader.fetch(&CompiledQuery::<()>::over(range, sql, Vec::new()))
    };
    let thresholds_sql =
        "SELECT day, model, p95_ms, samples FROM model_slow_thresholds ORDER BY ALL";
    let thresholds = read(day_nine(), thresholds_sql);
    assert_eq!(thresholds, ["2026-01-09\tm-busy\t1862.5\t196"]);

    let week = TimeRange::new(at("2026-01-02T00:00:00Z"), at("2026-01-09T00:00:00Z"))
        .expect("a valid range");
    assert_eq!(
        read(
            week,
            "SELECT '2026-01-09', model, quantileExactInclusive(0.95)(toFloat64(duration_ms)), \
             count() AS samples FROM llm_calls WHERE duration_ms IS NOT NULL \
             GROUP BY model HAVING samples >= 20 ORDER BY ALL"
        ),
        thresholds,
        "the threshold's durations are llm_calls'"
    );
    // The same calls' percentiles, each between the two nearest calls.
    let row = |range: TimeRange, model: &str, samples, values: &[f64]| MetricRow {
        start: range.start(),
        dimensions: Box::new([Some(model.to_owned())]),
        samples,
        values: values.iter().copied().map(Some).collect(),
    };
    assert_eq!(
        totals_over(
            &reader,
            "latency.request_ms",
            week,
            &["model"],
            &[("model", "m-busy")]
        ),
        [row(week, "m-busy", 196, &[985.0, 1862.5, 1940.5])]
    );

    assert_eq!(
        totals_over(&reader, "latency.slow_calls", day_nine(), &["model"], &[]),
        [
            row(day_nine(), "m-busy", 2, &[1.0, 0.5]),
            row(day_nine(), "m-thin", 1, &[0.0, 0.0])
        ]
    );

    // Over two days, each day's window drops the day 8 days before it and gains the day before.
    // 2026-01-10's p95 falls between two calls at a position a double can't hold, so it rounds.
    let days = TimeRange::new(at("2026-01-09T12:00:00Z"), at("2026-01-11T00:00:00Z"))
        .expect("a valid range");
    assert_eq!(
        read(
            days,
            "SELECT day, model, round(p95_ms, 6), samples FROM model_slow_thresholds ORDER BY ALL"
        ),
        [
            "2026-01-09\tm-busy\t1862.5\t196",
            "2026-01-10\tm-busy\t1885.5\t170"
        ]
    );
    // The 1,870 ms call of 2026-01-10 is under its own day's threshold, if over the day before's.
    assert_eq!(
        totals_over(&reader, "latency.slow_calls", days, &["model"], &[]),
        [
            row(days, "m-busy", 3, &[1.0, 1.0 / 3.0]),
            row(days, "m-thin", 1, &[0.0, 0.0])
        ]
    );
}

// A tool's threshold holds per harness and tool name, and a tool with too few calls has none, so
// none of its calls is slow; a call as long as its threshold isn't slow either.
#[test]
#[ignore = "needs the services"]
fn a_tools_threshold_is_the_p95_of_its_calls_over_the_7_utc_days_before() {
    let ch = connect();
    let tenant = ch.new_tenant();
    write_tool_week(&ch, tenant);
    let reader = ch.reading(tenant);
    let read = |sql: String| reader.fetch(&CompiledQuery::<()>::over(day_nine(), sql, Vec::new()));
    let thresholds_sql =
        "SELECT day, harness, tool, p95_ms, samples FROM tool_slow_thresholds ORDER BY ALL";
    assert_eq!(
        read(thresholds_sql.to_owned()),
        ["2026-01-09\tclaude-code\tBash\t1905\t20"]
    );
    // 2026-01-10's window drops 2026-01-02's calls and gains 2026-01-09's, too few for either tool.
    let days = TimeRange::new(at("2026-01-09T12:00:00Z"), at("2026-01-11T00:00:00Z"))
        .expect("a valid range");
    assert_eq!(
        reader.fetch(&CompiledQuery::<()>::over(days, thresholds_sql, Vec::new())),
        ["2026-01-09\tclaude-code\tBash\t1905\t20"]
    );
    let SlowTagSql {
        join,
        is_slow,
        threshold_ms: _,
        samples: _,
    } = SlowTag::Tool.sql("step");
    assert_eq!(
        read(format!(
            "SELECT step.tool, {is_slow} FROM (SELECT ts, toString(splitByChar('.', stream)[1]) \
             AS harness, toString(name) AS tool, toUInt64(dateDiff('millisecond', start_time, \
             assumeNotNull(end_time))) AS duration_ms FROM core_tool_call \
             WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND end_time IS NOT NULL \
             AND ts >= '2026-01-09 12:00:00') AS step {join} ORDER BY ALL"
        )),
        ["Bash\t0", "Bash\t1", "Read\t0"]
    );
}
