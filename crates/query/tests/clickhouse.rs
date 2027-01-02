//! Tests of the queries this crate compiles itself, against ClickHouse
//! (`just test-int scry-query`). Each test makes random tenants; each feature's metrics are
//! tested in its own crate.

use std::collections::BTreeSet;

use chrono::{DateTime, Datelike as _, TimeDelta, Utc, Weekday};
use scry_query::test_util::{column, metric_query, series_in};
use scry_query::{
    ColumnName, CompileError, CompiledQuery, Dimension, EmptyBucket, MetricDef, MetricQuery,
    MetricRow, MetricSource, MetricUnit, MetricValue, POINTS_MAX, Page, PageSize, Param,
    ParamValue, TENANT_SQL, TenantCondition, TimeRange, relinked_units_query, tenant_and_range_sql,
    ts_in_range_sql, unlinked_rows_sql,
};
use scry_schema::{ClaudeCodeSpanKind, DataClass, TenantId};
use scry_store::core_migrations;
use scry_store::test_util::{
    Bound, DedicatedDatabase, Filter, HttpClickHouse as ClickHouse, MetricFixture, MetricPushdown,
    Pushdown, ReadCount, assert_column_types, assert_filters_reach_the_reads,
    assert_metrics_read_only_their_tenant, id_literal as id, id_literal_for, site_tenant,
};

#[test]
#[ignore = "needs the services"]
fn stale_context_costs_read_only_each_tenants_newest_step_batch() {
    let ch = ClickHouse::connect();
    let (tenant, other) = (ch.new_tenant(), ch.new_tenant());
    let step = |owner: TenantId, session, version, generation, is_current| {
        ch.run(
            &format!(
                "INSERT INTO core_session_step (tenant_id, session_id, linker_version, \
                    generation, event_id, kind, context_tokens, price_digest) \
                 SELECT {{tenant:UUID}}, {}, {version}, {generation}, {}, 'tool_call', 10, \
                    {} {}",
                id(session),
                id(100 + session),
                scry_query::price_digest_sql(),
                if is_current { "" } else { "+ 1" },
            ),
            &[("tenant", owner.to_string())],
        );
    };
    let header = |owner: TenantId, session, version, generation| {
        ch.run(
            &format!(
                "INSERT INTO core_link (tenant_id, unit, linker, kind, linker_version, \
                    generation) SELECT {{tenant:UUID}}, {}, 'core.session_steps', 'batch', \
                    {version}, {generation}",
                id(session),
            ),
            &[("tenant", owner.to_string())],
        );
    };

    // A fresh batch supersedes stale rows whose delete has not completed.
    step(tenant, 1, 3, 1, false);
    header(tenant, 1, 3, 1);
    step(tenant, 1, 3, 2, true);
    header(tenant, 1, 3, 2);
    // An empty batch still supersedes every step of its predecessor.
    step(tenant, 2, 3, 1, false);
    header(tenant, 2, 3, 1);
    header(tenant, 2, 3, 2);
    // The newer consumer version wins over an older version's higher generation.
    step(tenant, 3, 2, 99, true);
    header(tenant, 3, 2, 99);
    step(tenant, 3, 3, 1, false);
    header(tenant, 3, 3, 1);
    // This tenant's higher, fresh batch must not hide the first tenant's stale batch.
    step(other, 3, 3, 100, true);
    header(other, 3, 3, 100);

    let stale = ch.run(
        &format!(
            "SELECT tenant, session FROM ({}) \
             WHERE tenant IN ({{tenant:String}}, {{other:String}}) ORDER BY tenant, session",
            scry_query::stale_session_steps_sql(),
        ),
        &[("tenant", tenant.to_string()), ("other", other.to_string())],
    );
    assert_eq!(
        stale.lines().collect::<Vec<_>>(),
        [format!("{tenant}\t{:032x}", 3)],
        "only current-batch stale steps may requeue sessions"
    );
}

#[test]
#[ignore = "needs the services"]
fn link_health_reads_only_its_tenant_and_the_newest_batches() {
    let ch = ClickHouse::connect();
    let (a, b) = (ch.new_tenant(), ch.new_tenant());
    // Sessions 1 to 4 of `a` sit below session 9 without a native root; 8 carries its root.
    let session =
        |tenant: TenantId, n, root: &str| format!("('{tenant}', {}, {}, {root})", id(n), id(9));
    ch.run(
        &format!(
            "INSERT INTO core_session (tenant_id, event_id, parent_session_id, root_session_id) \
             VALUES {}, {}, {}, {}, {}, {}, ('{a}', {}, NULL, NULL)",
            session(a, 1, "NULL"),
            session(a, 2, "NULL"),
            session(a, 3, "NULL"),
            session(a, 4, "NULL"),
            session(a, 8, &id(9)),
            session(b, 1, "NULL"),
            id(9)
        ),
        &[],
    );
    // Session 5 is a fork of 9, which roots its own tree and so needs no link.
    ch.run(
        &format!(
            "INSERT INTO core_session (tenant_id, event_id, parent_session_id, relation) \
             VALUES ('{a}', {}, {}, 'fork')",
            id(5),
            id(9)
        ),
        &[],
    );
    // One insert per batch: a header row, then its edges, all carrying what the batch read: its
    // row count (`unit_version`) and their digest.
    let batch = |tenant: TenantId, unit, version, generation, (read, digest), children: &[u32]| {
        let row = |kind: &str, child: String, parent: &str| {
            format!(
                "('{tenant}', 'synthetic.root', {version}, {}, {generation}, {read}, {}, '{kind}', {child}, {parent})",
                id(unit),
                id(digest)
            )
        };
        let rows: Vec<_> = std::iter::once(row("batch", id(0), "NULL"))
            .chain(
                children
                    .iter()
                    .map(|&child| row("root_session", id(child), &id(9))),
            )
            .collect();
        ch.run(
            &format!(
                "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, \
                 unit_version, unit_digest, kind, child_event_id, parent_event_id) VALUES {}",
                rows.join(", ")
            ),
            &[],
        );
    };
    // Unit 1 relinked after a late row: generation 2 read one more row, and no longer links
    // session 3.
    batch(a, 1, 1, 1, (2, 1), &[1, 3]);
    batch(a, 1, 1, 2, (3, 2), &[1]);
    // Unit 2 relinked by a version bump only: not counted as relinked.
    batch(a, 2, 1, 5, (1, 1), &[]);
    batch(a, 2, 2, 6, (1, 1), &[2]);
    // Unit 3: two batches of one generation over the same rows; the later block wins and drops
    // session 4.
    batch(a, 3, 1, 7, (1, 1), &[4]);
    batch(a, 3, 1, 7, (1, 1), &[]);
    // Unit 4 relinked at version 1, then bumped to version 2: only the newest version counts.
    batch(a, 4, 1, 8, (1, 1), &[]);
    batch(a, 4, 1, 9, (2, 2), &[]);
    batch(a, 4, 2, 10, (2, 2), &[]);
    // Unit 5 linked twice at version 2 over the same rows, by the live and the backfill cursor:
    // not counted as relinked.
    batch(a, 5, 2, 11, (1, 1), &[]);
    batch(a, 5, 2, 12, (1, 1), &[]);
    // Unit 6 relinked after a normalizer replay rewrote its rows at a new version: the same
    // count, a new digest, not counted as relinked.
    batch(a, 6, 2, 13, (1, 1), &[]);
    batch(a, 6, 2, 14, (1, 3), &[]);
    // Tenant `b`'s session 1 shares an `event_id` with a linked session of `a`, and `b` links
    // it in a unit sharing `a`'s unit 1, at a higher generation than `a`'s newest batch of it.
    batch(b, 1, 1, 3, (1, 1), &[1]);

    write_rows_each_table_backed_kind_expects(&ch, a);

    // Every edge kind whose expected rows a core table names counts its unlinked rows of the
    // range, which the fixture's rows, all at the epoch, fall in.
    let unlinked = |tenant: TenantId| {
        let range = TimeRange::new(
            DateTime::UNIX_EPOCH,
            DateTime::UNIX_EPOCH + TimeDelta::days(1),
        )
        .expect("a valid range");
        ch.reading(tenant).fetch(&CompiledQuery::<()>::over(
            range,
            format!(
                "SELECT kind, count() FROM ({}) GROUP BY kind ORDER BY kind",
                unlinked_rows_sql()
            ),
            Vec::new(),
        ))
    };
    assert_eq!(
        unlinked(a),
        [
            "attempt_of\t1",
            "end_of\t1",
            "parent_tool_call\t2",
            "root_session\t2",
            "span_of\t1",
            "summary_of\t1",
            "tier_of\t1",
        ]
    );
    assert_eq!(unlinked(b), Vec::<String>::new());
    check_standalone_codex_facet(&ch, a, b, unlinked);
    assert_eq!(ch.fetch(&relinked_units_query(a)), ["synthetic.root\t1"]);
    assert_eq!(ch.fetch(&relinked_units_query(b)), Vec::<String>::new());
}

/// A Codex facet published as its own call needs no tier link. Neither a different
/// tenant's batch nor a superseded call line can excuse the missing link.
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
fn check_standalone_codex_facet(
    ch: &ClickHouse,
    a: TenantId,
    b: TenantId,
    unlinked: impl Fn(TenantId) -> Vec<String>,
) {
    for tenant in [b, a] {
        ch.run(
            &format!(
                "INSERT INTO core_llm_call_line (tenant_id, llm_call_id, stream, linker_version, generation) \
                 SELECT {{owner:UUID}}, {}, 'codex.otel', 1, 1",
                id(40)
            ),
            &[("owner", tenant.to_string())],
        );
        let publish = |generation: u64| {
            ch.run(
                "INSERT INTO core_link (tenant_id, linker, linker_version, generation, kind) \
                 SELECT {owner:UUID}, 'core.call_lines', 1, {generation:UInt64}, 'batch'",
                &[
                    ("owner", tenant.to_string()),
                    ("generation", generation.to_string()),
                ],
            );
        };
        publish(1);
        assert_eq!(
            unlinked(a).iter().any(|row| row == "tier_of\t1"),
            tenant != a
        );
        publish(2);
        assert!(unlinked(a).iter().any(|row| row == "tier_of\t1"));
    }
}

/// Writes `tenant` one row each table-backed edge kind besides `root_session` should link, and
/// one beside it that no linker should: an attempt a call names as its own, a Claude Code
/// transcript call beside an OTel one, a Claude Code OTel facet, a tool call that isn't an inner
/// command, a wait's end under the wait's id.
/// `parent_tool_call` expects an inner command and a wait.
fn write_rows_each_table_backed_kind_expects(ch: &ClickHouse, tenant: TenantId) {
    for sql in [
        format!(
            "INSERT INTO core_claude_code_api_request (tenant_id, event_id) \
             VALUES ('{tenant}', {}), ('{tenant}', {})",
            id(20),
            id(21)
        ),
        format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, stream, claude_code_api_request_id) \
             VALUES ('{tenant}', {}, 'claude-code.transcript', {}), \
             ('{tenant}', {}, 'claude-code.otel', NULL)",
            id(22),
            id(21),
            id(23)
        ),
        format!(
            "INSERT INTO core_codex_llm_call_span (tenant_id, event_id) VALUES ('{tenant}', {})",
            id(30)
        ),
        format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, stream) \
             VALUES ('{tenant}', {}, 'codex.otel'), ('{tenant}', {}, 'claude-code.otel')",
            id(40),
            id(41)
        ),
        format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, parent_event_id, native_id) \
             VALUES ('{tenant}', {}, NULL, 'exec-1'), ('{tenant}', {}, NULL, 'call-1')",
            id(50),
            id(51)
        ),
        format!(
            "INSERT INTO core_wait (tenant_id, event_id, parent_event_id) VALUES ('{tenant}', {}, NULL)",
            id(60)
        ),
        format!(
            "INSERT INTO core_wait_end (tenant_id, event_id) VALUES ('{tenant}', {}), ('{tenant}', {})",
            id(60),
            id(61)
        ),
    ] {
        ch.run(&sql, &[]);
    }
}

/// A call row the served-model test writes; `id`, `session`, `root` and `turn` are id numbers.
struct Call {
    id: u32,
    session: u32,
    root: Option<u32>,
    turn: u32,
    second: u32,
    requested: &'static str,
    served: &'static str,
}

impl Call {
    /// Call `id` in (session, root session, turn) at `second`.
    const fn new(
        id: u32,
        (session, root, turn): (u32, Option<u32>, u32),
        second: u32,
        requested: &'static str,
        served: &'static str,
    ) -> Self {
        Self {
            id,
            session,
            root,
            turn,
            second,
            requested,
            served,
        }
    }
}

#[test]
#[ignore = "needs the services"]
fn a_call_is_served_by_another_model_only_inside_a_fallback_lines_scope() {
    let ch = ClickHouse::connect();
    let (a, b) = (ch.new_tenant(), ch.new_tenant());
    let at = |second: u32| format!("'2030-01-01 00:00:{second:02}'");
    // One fallback line per row: (session, turn, second, scope, fallback model).
    let lines = |tenant: TenantId, rows: &[(u32, u32, u32, &str, &str)]| {
        let values: Vec<String> = rows
            .iter()
            .enumerate()
            .map(|(n, &(session, turn, second, scope, model))| {
                format!(
                    "('{tenant}', {}, {}, {}, {}, '{scope}', '{model}')",
                    id(900 + u32::try_from(n).expect("few lines")),
                    at(second),
                    id(session),
                    id(turn)
                )
            })
            .collect();
        ch.run(
            &format!(
                "INSERT INTO core_claude_code_model_fallback \
                 (tenant_id, event_id, ts, session_id, turn_id, scope, fallback_model) VALUES {}",
                values.join(", ")
            ),
            &[],
        );
    };
    let calls = |tenant: TenantId, rows: &[Call]| {
        let values: Vec<String> = rows
            .iter()
            .map(|call| {
                format!(
                    "('{tenant}', {}, {}, {}, {}, {}, '{}', '{}')",
                    id(call.id),
                    at(call.second),
                    id(call.session),
                    call.root.map_or_else(|| "NULL".to_owned(), id),
                    id(call.turn),
                    call.requested,
                    call.served
                )
            })
            .collect();
        ch.run(
            &format!(
                "INSERT INTO core_llm_call (tenant_id, event_id, ts, session_id, root_session_id, \
                 turn_id, requested_model, served_model) VALUES {}",
                values.join(", ")
            ),
            &[],
        );
    };
    let (opus, sonnet, haiku, opus_5) = (
        "claude-opus-5-5",
        "claude-sonnet-5-5",
        "claude-haiku-5-5",
        "claude-opus-5",
    );

    // Session 1: an availability fallback to Sonnet in turn 10 covers that turn's later calls
    // only, though each names Sonnet as requested and served, and not those of a subagent under
    // session 1 (session 8).
    // Session 2: a session-wide refusal fallback to Opus 5 in turn 20 reaches its later turns
    // and a later subagent (session 3), but not a subagent defined on Haiku (session 4), its own
    // call before the line, or a later call of an unrelated session on Opus 5 (session 7).
    // Session 5: a `/model` switch from Opus to Sonnet writes no line and is never a mismatch.
    // Session 6: a server-side fallback answers with Opus 5 while Opus was requested.
    lines(
        a,
        &[(1, 10, 2, "turn", sonnet), (2, 20, 2, "session", opus_5)],
    );
    calls(
        a,
        &[
            Call::new(1, (1, None, 10), 1, opus, opus),
            Call::new(2, (1, None, 10), 3, sonnet, sonnet),
            Call::new(3, (1, None, 11), 4, sonnet, sonnet),
            Call::new(4, (2, None, 20), 3, opus_5, opus_5),
            Call::new(5, (2, None, 21), 4, opus_5, opus_5),
            Call::new(6, (3, Some(2), 30), 5, opus_5, opus_5),
            Call::new(7, (4, Some(2), 40), 5, haiku, haiku),
            Call::new(8, (5, None, 50), 1, opus, opus),
            Call::new(9, (5, None, 51), 2, sonnet, sonnet),
            Call::new(10, (6, None, 60), 1, opus, opus_5),
            Call::new(11, (2, None, 20), 1, opus_5, opus_5),
            Call::new(12, (7, None, 70), 5, opus_5, opus_5),
            Call::new(13, (8, Some(1), 80), 4, sonnet, sonnet),
        ],
    );
    // Tenant `b` holds the same call as `a`'s call 2 but no fallback line.
    calls(b, &[Call::new(2, (1, None, 10), 3, sonnet, sonnet)]);

    let served_by_another = |tenant: TenantId| -> Vec<String> {
        ch.run(
            &format!(
                "SELECT hex(event_id) FROM core_llm_call AS call \
                 WHERE tenant_id = {{tenant:UUID}} AND {} ORDER BY event_id FORMAT TSV",
                scry_query::served_by_another_model_sql("call")
            ),
            &[("tenant", tenant.to_string())],
        )
        .lines()
        .map(str::to_owned)
        .collect()
    };
    let hex = |calls: &[u32]| -> Vec<String> {
        calls.iter().map(|call| format!("{call:032X}")).collect()
    };
    assert_eq!(served_by_another(a), hex(&[2, 4, 5, 6, 10]));
    assert_eq!(served_by_another(b), hex(&[]));
}

/// One `core_claude_code_span` row of session 7, which starts and ends `seconds` past
/// 2030-01-01 00:00:00.
struct SpanFixture {
    event: u32,
    kind: ClaudeCodeSpanKind,
    trace: &'static str,
    span: &'static str,
    parent: Option<&'static str>,
    seconds: (u32, u32),
    step: Option<u32>,
    /// The kind's own columns, as SQL values: `bash_command_class`, `permission_decision`,
    /// `decision_source`, `interaction_sequence`, `queued_send_count`, `trace_parent_source`.
    own: &'static str,
}

fn insert_spans(ch: &ClickHouse, tenant: TenantId, spans: &[SpanFixture]) {
    let values: Vec<String> = spans
        .iter()
        .map(|fixture| {
            let SpanFixture {
                event,
                kind,
                trace,
                span,
                parent,
                seconds: (start, end),
                step,
                own,
            } = fixture;
            format!(
                "('{tenant}', {}, '2030-01-01 00:00:{start:02}', {}, '{}', '{trace}', '{span}', \
                 {}, '2030-01-01 00:00:{start:02}', '2030-01-01 00:00:{end:02}', {}, {own})",
                id(*event),
                id(7),
                kind.as_str(),
                parent.map_or_else(|| "NULL".to_owned(), |parent| format!("'{parent}'")),
                step.map_or_else(|| "NULL".to_owned(), id),
            )
        })
        .collect();
    ch.run(
        &format!(
            "INSERT INTO core_claude_code_span (tenant_id, event_id, ts, session_id, kind, \
             trace_id, span_id, parent_span_id, start_time, end_time, step_event_id, \
             bash_command_class, permission_decision, decision_source, interaction_sequence, \
             queued_send_count, trace_parent_source) VALUES {}",
            values.join(", ")
        ),
        &[],
    );
}

/// The TSV lines `sql` answers for `tenant`, which it binds as `{tenant_id:UUID}`.
fn read_tsv(ch: &ClickHouse, tenant: TenantId, sql: &str) -> Vec<String> {
    ch.run(
        &format!("{sql} FORMAT TSV"),
        &[("tenant_id", tenant.to_string())],
    )
    .lines()
    .map(str::to_owned)
    .collect()
}

const TRACE: &str = "0af7651916cd43dd8448eb211c80319c";
const OTHER_TRACE: &str = "1bf7651916cd43dd8448eb211c80319c";
const NO_OWN: &str = "NULL, NULL, NULL, NULL, NULL, NULL";
const CHECK_OWN: &str = "NULL, 'accept', 'config', NULL, NULL, NULL";

/// Tenant `a`'s spans. Interaction `i1` holds the spans of calls 50 and 51, both of turn 10, and
/// tool call 30, whose check `c1` took a second; tool call 31's check is in another trace under
/// the same span id, so it has none. Interaction `i2` holds no call span, so it names no turn.
const SPANS: [SpanFixture; 8] = [
    SpanFixture {
        event: 1,
        kind: ClaudeCodeSpanKind::Interaction,
        trace: TRACE,
        span: "00000000000000a1",
        parent: None,
        seconds: (0, 9),
        step: None,
        own: "NULL, NULL, NULL, 2, 0, 'none'",
    },
    SpanFixture {
        event: 2,
        kind: ClaudeCodeSpanKind::LlmRequest,
        trace: TRACE,
        span: "00000000000000b1",
        parent: Some("00000000000000a1"),
        seconds: (0, 2),
        step: Some(50),
        own: NO_OWN,
    },
    SpanFixture {
        event: 9,
        kind: ClaudeCodeSpanKind::LlmRequest,
        trace: TRACE,
        span: "00000000000000b2",
        parent: Some("00000000000000a1"),
        seconds: (6, 8),
        step: Some(51),
        own: NO_OWN,
    },
    SpanFixture {
        event: 3,
        kind: ClaudeCodeSpanKind::Tool,
        trace: TRACE,
        span: "00000000000000d1",
        parent: Some("00000000000000a1"),
        seconds: (2, 5),
        step: Some(30),
        own: "'vcs', NULL, NULL, NULL, NULL, NULL",
    },
    SpanFixture {
        event: 4,
        kind: ClaudeCodeSpanKind::PermissionCheck,
        trace: TRACE,
        span: "00000000000000e1",
        parent: Some("00000000000000d1"),
        seconds: (2, 3),
        step: None,
        own: CHECK_OWN,
    },
    SpanFixture {
        event: 5,
        kind: ClaudeCodeSpanKind::Tool,
        trace: TRACE,
        span: "00000000000000d2",
        parent: Some("00000000000000a1"),
        seconds: (5, 6),
        step: Some(31),
        own: NO_OWN,
    },
    SpanFixture {
        event: 6,
        kind: ClaudeCodeSpanKind::PermissionCheck,
        trace: OTHER_TRACE,
        span: "00000000000000e2",
        parent: Some("00000000000000d2"),
        seconds: (5, 6),
        step: None,
        own: CHECK_OWN,
    },
    SpanFixture {
        event: 8,
        kind: ClaudeCodeSpanKind::Interaction,
        trace: OTHER_TRACE,
        span: "00000000000000a2",
        parent: None,
        seconds: (10, 12),
        step: None,
        own: "NULL, NULL, NULL, 3, 0, 'none'",
    },
];

/// Two tenants' spans: `a` holds [`SPANS`] and calls 50 and 51, and `b` holds `a`'s first tool
/// span and its check only.
fn insert_span_fixture(ch: &ClickHouse) -> (TenantId, TenantId) {
    let (a, b) = (ch.new_tenant(), ch.new_tenant());
    insert_spans(ch, a, &SPANS);
    insert_spans(ch, b, &SPANS[3..5]);
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, session_id, turn_id) \
             VALUES ('{a}', {}, '2030-01-01 00:00:00', {session}, {turn}), \
                    ('{a}', {}, '2030-01-01 00:00:06', {session}, {turn})",
            id(50),
            id(51),
            session = id(7),
            turn = id(10),
        ),
        &[],
    );

    (a, b)
}

#[test]
#[ignore = "needs the services"]
fn a_permission_check_reaches_its_tool_call_by_its_parent_span_in_the_same_trace() {
    let ch = ClickHouse::connect();
    let (a, b) = insert_span_fixture(&ch);
    let tools = |tenant| {
        read_tsv(
            &ch,
            tenant,
            &format!(
                "SELECT hex(tool_call_id), duration_ms, bash_command_class, permission_check_ms, \
                 permission_decision, decision_source \
                 FROM ({}) ORDER BY tool_call_id",
                // A condition that leaves the tenant to the relation.
                scry_query::claude_code_tool_call_spans_sql(TenantCondition::Bound, "1")
            ),
        )
    };
    assert_eq!(
        tools(a),
        [
            format!("{:032X}\t3000\tvcs\t1000\taccept\tconfig", 30),
            format!("{:032X}\t1000\t\\N\t\\N\t\\N\t\\N", 31),
        ]
    );
    assert_eq!(
        tools(b),
        [format!("{:032X}\t3000\tvcs\t1000\taccept\tconfig", 30)]
    );
}

#[test]
#[ignore = "needs the services"]
fn an_interaction_reaches_its_turn_through_its_calls_spans() {
    let ch = ClickHouse::connect();
    let (a, _) = insert_span_fixture(&ch);
    let turns = read_tsv(
        &ch,
        a,
        &format!(
            "SELECT hex(turn_id), duration_ms, interaction_sequence, queued_send_count, \
             trace_parent_source FROM ({})",
            scry_query::claude_code_turn_spans_sql(TenantCondition::Bound, "1")
        ),
    );
    assert_eq!(turns, [format!("{:032X}\t9000\t2\t0\tnone", 10)]);
}

#[test]
#[ignore = "needs the services"]
fn a_facet_counts_as_a_call_until_a_call_of_its_own_lands() {
    let ch = ClickHouse::connect();
    let (a, b) = (ch.new_tenant(), ch.new_tenant());
    // Session 100 has three Codex facets and no rollout yet. Session 200 has rollout call 21 on
    // the main model, so its main-model facet 22 is never a call, but its side-model facet 23 is;
    // call 21 names no effort, and keeps none though facet 22, linked to it by the newest tier
    // batch, names `low`. Claude Code facet 31 has no call of its id, a side request, so it is
    // one; facet 32's call landed, so only the call counts. Tenant `b` holds session 100's
    // facets too.
    insert_facets(
        &ch,
        &[
            (a, 1, 100, "codex.otel", "'gpt-main'", 10, "high"),
            (a, 2, 100, "codex.otel", "'gpt-main'", 20, "high"),
            (a, 3, 100, "codex.otel", "'gpt-main'", 30, "high"),
            (a, 22, 200, "codex.otel", "'gpt-main'", 5, "low"),
            (a, 23, 200, "codex.otel", "'gpt-side'", 6, "low"),
            (a, 31, 300, "claude-code.otel", "NULL", 7, "high"),
            (a, 32, 300, "claude-code.otel", "NULL", 8, "high"),
            (b, 1, 100, "codex.otel", "'gpt-main'", 10, "high"),
        ],
    );
    // Calls 21 and 32 land a second before the facets' day.
    insert_calls(
        &ch,
        a,
        "2029-12-31 23:59:59",
        &[
            (21, 200, "codex.rollout", 5, "NULL"),
            (32, 300, "claude-code.transcript", 8, "NULL"),
        ],
    );
    ch.run(
        &format!(
            "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, \
             unit_version, unit_digest, kind, child_event_id, parent_event_id) VALUES \
             ('{a}', 'codex.tier', 1, {unit}, 1, 2, {unit}, 'batch', {}, NULL), \
             ('{a}', 'codex.tier', 1, {unit}, 1, 2, {unit}, 'tier_of', {}, {})",
            id(0),
            id(22),
            id(21),
            unit = id(200)
        ),
        &[],
    );

    // The calls whose rows fall from `from` to the end of the facets' day.
    let counted_from = |tenant: TenantId, from: &str| -> Vec<String> {
        let range = TimeRange::new(at(from), at("2030-01-02T00:00:00Z")).expect("a valid range");
        ch.reading(tenant).fetch(&CompiledQuery::<()>::over(
            range,
            format!(
                "SELECT lower(hex(event_id)), output, reasoning_effort FROM ({}) AS call \
                 ORDER BY event_id",
                scry_query::calls_sql(TenantCondition::Setting, &ts_in_range_sql())
            ),
            Vec::new(),
        ))
    };
    // From the day before the facets' day.
    let counted = |tenant: TenantId| counted_from(tenant, "2029-12-31T00:00:00Z");
    let row = |call: u32, output: u32, effort: &str| format!("{call:032x}\t{output}\t{effort}");
    let others = [
        row(21, 5, "\\N"),
        row(23, 6, "low"),
        row(31, 7, "high"),
        row(32, 8, "\\N"),
    ];
    let session_100 = [row(1, 10, "high"), row(2, 20, "high"), row(3, 30, "high")];
    assert_eq!(counted(a), [session_100.as_slice(), &others].concat());
    assert_eq!(counted(b), [row(1, 10, "high")]);
    // From the facets' day, calls 21 and 32 are out of range, yet still stop facets 22 and 32
    // counting.
    assert_eq!(
        counted_from(a, "2030-01-01T00:00:00Z"),
        [
            session_100.as_slice(),
            &[row(23, 6, "low"), row(31, 7, "high")]
        ]
        .concat()
    );

    // Session 100's rollout lands: its three calls replace its three facets, never adding to them.
    insert_calls(
        &ch,
        a,
        "2030-01-01 00:00:00",
        &[
            (11, 100, "codex.rollout", 10, "'high'"),
            (12, 100, "codex.rollout", 20, "'high'"),
            (13, 100, "codex.rollout", 30, "'high'"),
        ],
    );
    let session_100 = [
        row(11, 10, "high"),
        row(12, 20, "high"),
        row(13, 30, "high"),
    ];
    assert_eq!(counted(a), [session_100.as_slice(), &others].concat());
    assert_eq!(counted(b), [row(1, 10, "high")]);
}

#[test]
#[ignore = "needs the services"]
fn a_reply_without_a_request_id_counts_once_though_its_two_records_share_no_key() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    // Session 100's transcript call 11 is facet 1's reply, which named no request. Facet 2 is a side
    // request, which no transcript holds. Session 200 has telemetry alone.
    insert_facets(
        &ch,
        &[
            (tenant, 1, 100, "claude-code.otel", "NULL", 10, "high"),
            (tenant, 2, 100, "claude-code.otel", "NULL", 20, "high"),
            (tenant, 3, 200, "claude-code.otel", "NULL", 30, "high"),
        ],
    );
    ch.run(
        &format!(
            "ALTER TABLE core_llm_call_otel \
             UPDATE attributes = map('claude-code.unkeyed_call', 'true') \
             WHERE tenant_id = '{tenant}' AND event_id IN ({}, {}) SETTINGS mutations_sync = 1",
            id(1),
            id(3)
        ),
        &[],
    );
    insert_calls(
        &ch,
        tenant,
        "2030-01-01 00:00:00",
        &[(11, 100, "claude-code.transcript", 10, "NULL")],
    );
    let range = TimeRange::new(at("2030-01-01T00:00:00Z"), at("2030-01-02T00:00:00Z"))
        .expect("a valid range");
    let counted: Vec<String> = ch.reading(tenant).fetch(&CompiledQuery::<()>::over(
        range,
        format!(
            "SELECT lower(hex(event_id)) FROM ({}) AS call ORDER BY event_id",
            scry_query::calls_sql(TenantCondition::Setting, &ts_in_range_sql())
        ),
        Vec::new(),
    ));
    assert_eq!(counted, [2, 3, 11].map(|call| format!("{call:032x}")));
}

#[test]
#[ignore = "needs the services"]
fn a_sessions_otel_prompts_show_only_until_a_transcript_or_rollout_user_message_lands() {
    let ch = ClickHouse::connect();
    let (a, b) = (ch.new_tenant(), ch.new_tenant());
    let day = "2030-01-01 00:00:00";
    // Session 100 has only OTel prompts: 1 with text, 2 withheld. Session 200's rollout wrote
    // user message 21 the second before the day, so its OTel prompt 22 is hidden even from a
    // range that leaves 21 out. Session 300's transcript wrote only assistant message 31, so its
    // OTel prompt 32 shows. Session 400 has a rollout call and no message but its OTel prompt
    // 41. Tenant `b` holds an OTel prompt of session 200 and no rollout message.
    let withheld = "'otel.log_user_prompt', 24";
    let with_text = "NULL, NULL";
    insert_messages(
        &ch,
        &[
            (a, 1, 100, day, "codex.otel", "user", with_text),
            (a, 2, 100, day, "codex.otel", "user", withheld),
            (
                a,
                21,
                200,
                "2029-12-31 23:59:59",
                "codex.rollout",
                "user",
                with_text,
            ),
            (a, 22, 200, day, "codex.otel", "user", with_text),
            (
                a,
                31,
                300,
                day,
                "claude-code.transcript",
                "assistant",
                with_text,
            ),
            (
                a,
                32,
                300,
                day,
                "claude-code.otel",
                "user",
                "'OTEL_LOG_USER_PROMPTS', 12",
            ),
            (a, 41, 400, day, "codex.otel", "user", with_text),
            (b, 22, 200, day, "codex.otel", "user", with_text),
        ],
    );
    insert_calls(&ch, a, day, &[(42, 400, "codex.rollout", 5, "NULL")]);

    // The messages whose rows fall from `from` to the end of the day.
    let shown_from = |tenant: TenantId, from: &str| -> Vec<String> {
        let range = TimeRange::new(at(from), at("2030-01-02T00:00:00Z")).expect("a valid range");
        ch.reading(tenant).fetch(&CompiledQuery::<()>::over(
            range,
            format!(
                "SELECT lower(hex(event_id)), role, withheld_by, withheld_length \
                 FROM ({}) AS message ORDER BY event_id",
                scry_query::messages_sql(TenantCondition::Setting, &ts_in_range_sql())
            ),
            Vec::new(),
        ))
    };
    let row = |message: u32, role: &str, setting: &str, length: &str| {
        format!("{message:032x}\t{role}\t{setting}\t{length}")
    };
    let prompt = |message: u32| row(message, "user", "\\N", "\\N");
    let session_100 = [prompt(1), row(2, "user", "otel.log_user_prompt", "24")];
    let others = [
        row(31, "assistant", "\\N", "\\N"),
        row(32, "user", "OTEL_LOG_USER_PROMPTS", "12"),
        prompt(41),
    ];
    // From the day before, and from the day, which leaves message 21 out.
    assert_eq!(
        shown_from(a, "2029-12-31T00:00:00Z"),
        [session_100.as_slice(), &[prompt(21)], &others].concat()
    );
    assert_eq!(
        shown_from(a, "2030-01-01T00:00:00Z"),
        [session_100.as_slice(), &others].concat()
    );
    assert_eq!(shown_from(b, "2029-12-31T00:00:00Z"), [prompt(22)]);
}

/// Writes one message per row: (tenant, message, session, time, stream, role, and the withheld
/// setting and length as SQL).
fn insert_messages(ch: &ClickHouse, rows: &[(TenantId, u32, u32, &str, &str, &str, &str)]) {
    let values: Vec<String> = rows
        .iter()
        .map(|&(tenant, message, session, at, stream, role, withheld)| {
            format!(
                "('{tenant}', {}, '{at}', '{stream}', {}, 'm-{message}', '{role}', {withheld})",
                id(message),
                id(session)
            )
        })
        .collect();
    ch.run(
        &format!(
            "INSERT INTO core_message (tenant_id, event_id, ts, stream, session_id, native_id, \
             role, withheld_by, withheld_length) VALUES {}",
            values.join(", ")
        ),
        &[],
    );
}

/// Writes one Codex or Claude Code call facet per row: (tenant, facet, session, stream, requested
/// model as SQL, check output, effort).
fn insert_facets(ch: &ClickHouse, rows: &[(TenantId, u32, u32, &str, &str, u32, &str)]) {
    let values: Vec<String> = rows
        .iter()
        .map(|&(tenant, facet, session, stream, model, output, effort)| {
            format!(
                "('{tenant}', {}, '2030-01-01 00:00:00', '{stream}', {}, {model}, {output}, \
                 '{effort}')",
                id(facet),
                id(session)
            )
        })
        .collect();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
             requested_model, check_output, reasoning_effort) VALUES {}",
            values.join(", ")
        ),
        &[],
    );
}

/// Writes `tenant` one call per row at `at`, on the main model of a Codex facet: (call, session,
/// stream, output, effort as SQL).
fn insert_calls(ch: &ClickHouse, tenant: TenantId, at: &str, rows: &[(u32, u32, &str, u32, &str)]) {
    let values: Vec<String> = rows
        .iter()
        .map(|&(call, session, stream, output, effort)| {
            format!(
                "('{tenant}', {}, '{at}', '{stream}', {}, 'gpt-main', {output}, {effort})",
                id(call),
                id(session)
            )
        })
        .collect();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, \
             requested_model, output, reasoning_effort) VALUES {}",
            values.join(", ")
        ),
        &[],
    );
}

/// The columns of a call's latency records over `core_llm_call`, the output standing in for a
/// duration.
const LATENCY_COLUMNS: &str = "tenant_id, ts, event_id AS sample, \
    CAST(served_model AS Nullable(String)) AS model, CAST(speed AS Nullable(String)) AS account, \
    toFloat64(output) AS duration_ms";

/// A test metric by model and account: the p95 of call durations, the call count, and the
/// count of distinct models, which is 0 in an empty bucket but doesn't add up.
fn latency(records: MetricSource) -> MetricDef {
    let dimension = |name: &str| Dimension {
        name: name.parse().expect("an identifier"),
        description: "d".into(),
        class: DataClass::Meta,
        is_required: false,
    };
    let value = |name: &str, unit, sql: &str, is_additive, empty_bucket| MetricValue {
        name: name.parse().expect("an identifier"),
        description: "v".into(),
        unit,
        sql: sql.into(),
        is_additive,
        empty_bucket,
    };
    MetricDef {
        id: "test.latency".parse().expect("a valid id"),
        description: "Call latency".into(),
        class: DataClass::Meta,
        dimensions: Box::new([dimension("model"), dimension("account")]),
        source: records,
        values: Box::new([
            value(
                "p95_ms",
                MetricUnit::Milliseconds,
                "quantileExactInclusiveOrNull(0.95)(duration_ms)",
                false,
                EmptyBucket::Gap,
            ),
            value(
                "calls",
                MetricUnit::Count,
                "toFloat64(count())",
                true,
                EmptyBucket::Zero,
            ),
            value(
                "models",
                MetricUnit::Count,
                "toFloat64(uniqExact(model))",
                false,
                EmptyBucket::Zero,
            ),
        ]),
    }
}

fn latency_select() -> MetricDef {
    latency(MetricSource::Sql(
        format!(
            "SELECT {LATENCY_COLUMNS} FROM core_llm_call WHERE {}",
            tenant_and_range_sql()
        )
        .into(),
    ))
}

fn at(text: &str) -> DateTime<Utc> {
    text.parse().expect("an RFC 3339 time")
}

fn range(start: &str, end: &str) -> TimeRange {
    TimeRange::new(at(start), at(end)).expect("a valid range")
}

/// Writes `tenant` 100 calls of account `a` taking 10 to 1,000 ms and 5 of account `b` taking
/// 30,000 ms, all on model `m` within 2026-01-01's first hour.
fn write_latency_calls(ch: &ClickHouse, tenant: TenantId) {
    let id = |n| id_literal_for(tenant, n);
    let rows: Vec<String> = (1..=105u32)
        .map(|n| {
            let (account, duration) = if n <= 100 {
                ("a", n * 10)
            } else {
                ("b", 30_000)
            };
            format!(
                "('{tenant}', {}, '2026-01-01 00:{:02}:00', 'm', '{account}', {duration})",
                id(n),
                n % 60
            )
        })
        .collect();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, served_model, speed, output) \
             VALUES {}",
            rows.join(", ")
        ),
        &[],
    );
}

#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
fn a_percentile_over_dropped_dimensions_is_taken_over_their_merged_rows() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_latency_calls(&ch, tenant);
    let def = latency_select();
    let hour = range("2026-01-01T00:00:00Z", "2026-01-01T01:00:00Z");
    let p95 = |query: MetricQuery| -> Vec<f64> {
        ch.reading(tenant)
            .fetch_rows(&def.compile(&query).expect("compiles").query)
            .iter()
            .map(|row| row.values[0].expect("a p95"))
            .collect()
    };

    let per_model = p95(MetricQuery {
        group_by: Some(Box::new([column("model")])),
        ..metric_query(hour, None, &[])
    });
    let direct: f64 = ch
        .run(
            "SELECT quantileExactInclusive(0.95)(toFloat64(output)) FROM core_llm_call \
             WHERE tenant_id = {tenant:UUID} FORMAT TSV",
            &[("tenant", tenant.to_string())],
        )
        .trim()
        .parse()
        .expect("a number");
    assert_eq!(per_model, [direct]);
    let per_account = p95(metric_query(hour, None, &[]));
    assert_eq!(per_account.len(), 2);
    assert!(
        per_account.iter().any(|&p| p > direct),
        "{per_account:?} against {direct}"
    );
}

/// The bucket starts of a series of `def` for a tenant with no calls over `range`, in `zone`:
/// every row is a filled bucket of the one merged group.
fn filled_starts(
    ch: &ClickHouse,
    def: &MetricDef,
    range: TimeRange,
    bucket: &str,
    zone: &str,
) -> Vec<DateTime<Utc>> {
    let query = MetricQuery {
        group_by: Some(Box::new([])),
        ..series_in(metric_query(range, None, &[]), bucket, zone)
    };
    ch.reading(ch.new_tenant())
        .fetch_rows(&def.compile(&query).expect("compiles").query)
        .iter()
        .map(|row| row.start)
        .collect()
}

#[test]
#[ignore = "needs the services"]
fn a_day_across_a_dst_change_is_25_hours_and_a_week_starts_on_monday() {
    let ch = ClickHouse::connect();
    let def = latency_select();
    let days = filled_starts(
        &ch,
        &def,
        range("2026-10-31T07:00:00Z", "2026-11-03T08:00:00Z"),
        "1d",
        "America/Los_Angeles",
    );
    assert_eq!(
        days,
        [
            at("2026-10-31T07:00:00Z"),
            at("2026-11-01T07:00:00Z"),
            at("2026-11-02T08:00:00Z"),
        ]
    );
    assert_eq!(days[2] - days[1], TimeDelta::hours(25));

    for bucket in ["1w", "2w"] {
        let weeks = filled_starts(
            &ch,
            &def,
            range("2026-10-28T00:00:00Z", "2026-11-20T00:00:00Z"),
            bucket,
            "UTC",
        );
        assert!(
            weeks
                .first()
                .is_some_and(|start| *start <= at("2026-10-28T00:00:00Z"))
        );
        assert!(
            weeks.iter().all(|start| start.weekday() == Weekday::Mon),
            "{bucket}: {weeks:?}"
        );
    }
}

/// `tenant`'s calls at each of `times`, of model `model`, each taking 1 ms.
fn write_calls_at(ch: &ClickHouse, tenant: TenantId, model: &str, times: &[&str]) {
    let rows: Vec<String> = times
        .iter()
        .enumerate()
        .map(|(n, ts)| {
            let n = u32::try_from(n).expect("a few calls") + 1;
            format!("('{tenant}', {}, '{ts}', '{model}', 1)", id(n))
        })
        .collect();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, served_model, output) VALUES {}",
            rows.join(", ")
        ),
        &[],
    );
}

// Hours start again at each local midnight, and a daylight-saving change moves the starts
// against UTC: the first bucket of 2026-11-01 in Los Angeles lasts three hours. Each real
// bucket appears once, and no filled one overlaps it.
#[test]
#[ignore = "needs the services"]
fn hour_buckets_fill_on_the_grid_clickhouse_cuts() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_calls_at(&ch, tenant, "m", &["2026-11-01 10:30:00"]);
    let range = range("2026-11-01T07:00:00Z", "2026-11-01T17:00:00Z");
    let two_hours = merged_series(&ch.reading(tenant), range, "2h", "America/Los_Angeles");
    let expected: Vec<(DateTime<Utc>, u64)> = [
        ("2026-11-01T07:00:00Z", 0),
        ("2026-11-01T10:00:00Z", 1),
        ("2026-11-01T12:00:00Z", 0),
        ("2026-11-01T14:00:00Z", 0),
        ("2026-11-01T16:00:00Z", 0),
    ]
    .map(|(start, samples)| (at(start), samples))
    .into();
    assert_eq!(two_hours, expected);
}

/// The series of the calls `reader` reads over `range` in `bucket` and `zone`, its groups merged,
/// as (start, samples).
fn merged_series(
    reader: &ClickHouse,
    range: TimeRange,
    bucket: &str,
    zone: &str,
) -> Vec<(DateTime<Utc>, u64)> {
    let query = MetricQuery {
        group_by: Some(Box::new([])),
        ..series_in(metric_query(range, None, &[]), bucket, zone)
    };
    reader
        .fetch_rows(&latency_select().compile(&query).expect("compiles").query)
        .iter()
        .map(|row| (row.start, row.samples))
        .collect()
}

/// The series ClickHouse's own `toStartOfInterval` cuts: the start of the bucket of each second
/// of `range` and of its last instant, ascending, with the count of `tenant`'s calls in each. No
/// bucket is shorter than a second, so every one is there.
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
fn cut_series(
    ch: &ClickHouse,
    tenant: TenantId,
    range: TimeRange,
    bucket: &str,
    zone: &str,
) -> Vec<(DateTime<Utc>, u64)> {
    let (count, unit) = bucket.split_at(bucket.len() - 1);
    let unit = match unit {
        "m" => "MINUTE",
        "h" => "HOUR",
        "d" => "DAY",
        _ => panic!("{bucket}: a minute, hour or day bucket"),
    };
    let start = |instant: &str| {
        format!("toUnixTimestamp(toStartOfInterval({instant}, INTERVAL {count} {unit}, '{zone}'))")
    };
    let nanos = |at: DateTime<Utc>| at.timestamp_nanos_opt().expect("fits").to_string();
    let params = [
        ("from", nanos(range.start())),
        ("to", nanos(range.end())),
        ("tenant", tenant.to_string()),
    ];
    let rows = |sql: String| -> Vec<(i64, u64)> {
        ch.run(&format!("{sql} FORMAT TSV"), &params)
            .lines()
            .map(|line| {
                let (start, n) = line.split_once('\t').expect("two columns");
                (start.parse().expect("seconds"), n.parse().expect("a count"))
            })
            .collect()
    };
    let starts = rows(format!(
        "SELECT DISTINCT {}, 0 FROM numbers(intDiv({{to:Int64}} - {{from:Int64}} - 1, 1000000000) \
         + 2) ORDER BY 1",
        start(
            "fromUnixTimestamp64Nano(least({from:Int64} + number * 1000000000, {to:Int64} - 1), \
             'UTC')"
        )
    ));
    let calls = rows(format!(
        "SELECT {}, count() FROM core_llm_call WHERE tenant_id = {{tenant:UUID}} \
         AND ts >= fromUnixTimestamp64Nano({{from:Int64}}, 'UTC') \
         AND ts < fromUnixTimestamp64Nano({{to:Int64}}, 'UTC') GROUP BY 1",
        start("ts")
    ));
    starts
        .into_iter()
        .map(|(start, _)| {
            let n = calls
                .iter()
                .find(|(s, _)| *s == start)
                .map_or(0, |(_, n)| *n);
            (DateTime::from_timestamp(start, 0).expect("a valid time"), n)
        })
        .collect()
}

/// The cases of the zone test: (zone, bucket, from, to, first call, hours between calls, buckets,
/// or 0 not to count them).
const ZONE_CASES: [(&str, &str, &str, &str, &str, i64, usize); 9] = [
    (
        "America/Santiago",
        "1d",
        "2026-09-01T04:00:00Z",
        "2026-09-15T03:00:00Z",
        "2026-09-01T12:00:00Z",
        12,
        14,
    ),
    (
        "Africa/Cairo",
        "1d",
        "2026-04-20T00:00:00Z",
        "2026-04-28T00:00:00Z",
        "2026-04-20T00:30:00Z",
        6,
        9,
    ),
    (
        "Australia/Lord_Howe",
        "1h",
        "2026-04-04T00:00:00Z",
        "2026-04-07T00:00:00Z",
        "2026-04-04T00:20:00Z",
        1,
        0,
    ),
    (
        "Australia/Lord_Howe",
        "2h",
        "2026-04-04T00:00:00Z",
        "2026-04-07T00:00:00Z",
        "2026-04-04T00:20:00Z",
        1,
        0,
    ),
    (
        "Australia/Lord_Howe",
        "1h",
        "2026-10-03T10:30:00Z",
        "2026-10-03T22:00:00Z",
        "2026-10-03T10:40:00Z",
        1,
        0,
    ),
    (
        "Australia/Lord_Howe",
        "2h",
        "2026-10-03T10:30:00Z",
        "2026-10-03T22:00:00Z",
        "2026-10-03T10:40:00Z",
        1,
        0,
    ),
    (
        "America/Los_Angeles",
        "2h",
        "2026-10-31T00:00:00Z",
        "2026-11-03T00:00:00Z",
        "2026-10-31T00:10:00Z",
        1,
        0,
    ),
    (
        "Africa/Monrovia",
        "1m",
        "1972-01-07T00:00:00Z",
        "1972-01-08T00:01:00Z",
        "1972-01-07T23:59:45Z",
        24,
        1442,
    ),
    (
        "Africa/Monrovia",
        "30m",
        "1972-01-07T00:00:00Z",
        "1972-01-08T00:01:00Z",
        "1972-01-07T23:59:45Z",
        24,
        50,
    ),
];

// Each bucket a zone's calendar cuts is on the grid, wherever an offset change moves its
// starts: a day whose midnight a spring-forward skips (Santiago, Cairo), an hour across a
// 30-minute change (Lord Howe), 2h across a fall-back (Los Angeles), and the 30-second last
// minute and 15.5-minute last half hour of a day cut 44.5 minutes short (Monrovia, which cuts
// minutes from each local midnight). Every call lands in its own bucket, and no point falls
// before the range, as a missed start's 1970 point would.
#[test]
#[ignore = "needs the services"]
fn every_bucket_a_zone_cuts_is_on_the_grid_across_offset_changes() {
    let ch = ClickHouse::connect();
    for (zone, bucket, from, to, first, every_hours, buckets) in ZONE_CASES {
        let tenant = ch.new_tenant();
        let range = range(from, to);
        let step = TimeDelta::hours(every_hours);
        let calls: Vec<String> = std::iter::successors(Some(at(first)), |call| Some(*call + step))
            .take_while(|call| *call < range.end())
            .map(|call| call.format("%Y-%m-%d %H:%M:%S").to_string())
            .collect();
        let call_times: Vec<&str> = calls.iter().map(String::as_str).collect();
        write_calls_at(&ch, tenant, "m", &call_times);

        let series = merged_series(&ch.reading(tenant), range, bucket, zone);
        let cut = cut_series(&ch, tenant, range, bucket, zone);
        let case = format!("{zone} {bucket} from {from}");
        assert_eq!(series, cut, "{case}");
        assert_eq!(
            series.iter().map(|(_, samples)| samples).sum::<u64>(),
            u64::try_from(calls.len()).expect("fits"),
            "{case}"
        );
        assert!(
            series
                .iter()
                .all(|(start, _)| *start > range.start() - TimeDelta::days(1)),
            "{case}: {series:?}"
        );
        if buckets > 0 {
            assert_eq!(series.len(), buckets, "{case}: {series:?}");
        }
    }
}

// A grid that misses a start a record has fails the query, rather than answering a point at
// index 0, which reads the grid's default start, 1970-01-01: sampled each minute, the grid of a
// 1m series misses Monrovia's 30-second bucket at 1972-01-07T23:59:30Z.
#[test]
#[ignore = "needs the services"]
fn a_record_whose_start_the_grid_lacks_fails_the_series() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_calls_at(&ch, tenant, "m", &["1972-01-07 23:59:45"]);
    let query = series_in(
        metric_query(
            range("1972-01-07T00:00:00Z", "1972-01-08T00:01:00Z"),
            None,
            &[],
        ),
        "1m",
        "Africa/Monrovia",
    );
    let compiled = latency_select().compile(&query).expect("compiles").query;
    let minute_apart: Vec<Param> = compiled
        .params()
        .iter()
        .map(|p| match &*p.name {
            "grid_step_ns" => Param {
                name: p.name.clone(),
                value: ParamValue::Int64(60_000_000_000),
            },
            _ => p.clone(),
        })
        .collect();
    assert_ne!(minute_apart, compiled.params(), "the grid's step is bound");
    let refusal = ch
        .reading(tenant)
        .refusal(&CompiledQuery::<MetricRow>::over(
            query.range,
            compiled.sql(),
            minute_apart,
        ));
    assert!(
        refusal.contains("FUNCTION_THROW_IF_VALUE_IS_NON_ZERO")
            && refusal.contains("a bucket start is missing from the series grid"),
        "{refusal}"
    );
}

// The fill reaches the range's last partial second, so every group has the bucket starting in
// it, whether or not it has a record there.
#[test]
#[ignore = "needs the services"]
fn a_range_ending_inside_a_second_fills_the_bucket_starting_in_it() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_calls_at(&ch, tenant, "a", &["2026-01-01 10:00:00.05"]);
    write_calls_at(&ch, tenant, "b", &["2026-01-01 09:59:00"]);
    let query = MetricQuery {
        group_by: Some(Box::new([column("model")])),
        ..metric_query(
            range("2026-01-01T09:59:00Z", "2026-01-01T10:00:00.1Z"),
            Some("1m"),
            &[],
        )
    };
    let rows = ch
        .reading(tenant)
        .fetch_rows(&latency_select().compile(&query).expect("compiles").query);
    let series: Vec<(Option<&str>, DateTime<Utc>)> = rows
        .iter()
        .map(|row| (row.dimensions[0].as_deref(), row.start))
        .collect();
    let (nine, ten) = (at("2026-01-01T09:59:00Z"), at("2026-01-01T10:00:00Z"));
    assert_eq!(
        series,
        [
            (Some("a"), nine),
            (Some("a"), ten),
            (Some("b"), nine),
            (Some("b"), ten)
        ]
    );
}

// The earliest start compile allows keeps every bucket start inside 1970 to 2106, in the zones
// furthest ahead of and behind UTC.
#[test]
#[ignore = "needs the services"]
fn buckets_from_the_earliest_allowed_start_do_not_wrap() {
    let ch = ClickHouse::connect();
    let def = latency_select();
    for zone in ["Etc/GMT-14", "Etc/GMT+12", "Asia/Tokyo"] {
        for bucket in ["1m", "8h", "1d", "30d", "1w", "3w"] {
            let refused = series_in(
                metric_query(
                    range("1970-01-01T00:00:00Z", "1970-01-02T00:00:00Z"),
                    None,
                    &[],
                ),
                bucket,
                zone,
            );
            let Err(CompileError::RangeOutsideCalendar { earliest, .. }) = def.compile(&refused)
            else {
                panic!("{bucket}: a range from 1970-01-01 is refused");
            };
            let range =
                TimeRange::new(earliest, earliest + TimeDelta::hours(1)).expect("a valid range");
            let starts = filled_starts(&ch, &def, range, bucket, zone);
            let first = starts.first().copied().expect("a filled bucket");
            assert!(
                first >= DateTime::UNIX_EPOCH
                    && first <= earliest
                    && starts.iter().all(|s| s.year() < 1980),
                "{zone} {bucket}: {starts:?} from {earliest}"
            );
        }
    }
}

// A series may run to the `DateTime` maximum: every bucket start is at or before an instant of
// the range, so none wraps to 1970.
#[test]
#[ignore = "needs the services"]
fn buckets_up_to_the_latest_allowed_end_do_not_wrap() {
    let ch = ClickHouse::connect();
    let def = latency_select();
    for zone in ["Etc/GMT-14", "Etc/GMT+12", "America/Los_Angeles"] {
        for bucket in ["1m", "1h", "8h", "1d", "1w", "3w"] {
            let late = series_in(
                metric_query(
                    range("2106-02-06T00:00:00Z", "2106-02-07T06:28:16Z"),
                    None,
                    &[],
                ),
                bucket,
                zone,
            );
            let Err(CompileError::RangeOutsideCalendar { latest, .. }) = def.compile(&late) else {
                panic!("{bucket}: a range past the DateTime maximum is refused");
            };
            let range =
                TimeRange::new(latest - TimeDelta::hours(1), latest).expect("a valid range");
            let starts = filled_starts(&ch, &def, range, bucket, zone);
            assert!(
                !starts.is_empty() && starts.iter().all(|s| s.year() > 2000 && *s < latest),
                "{zone} {bucket}: {starts:?} to {latest}"
            );
        }
    }
}

/// A metric whose records are `count` groups, labeled 0 to `count - 1`, of one record each at
/// 2026-01-01T00:00Z, for `tenant`, by a dimension named `start` and one named `samples`.
fn labels(tenant: TenantId, count: u32) -> MetricDef {
    let dimension = |name: &str| Dimension {
        name: column(name),
        description: "d".into(),
        class: DataClass::Meta,
        is_required: false,
    };
    MetricDef {
        id: "test.labels".parse().expect("a valid id"),
        description: "Labels".into(),
        class: DataClass::Meta,
        dimensions: Box::new([dimension("start"), dimension("samples")]),
        source: MetricSource::Sql(
            format!(
                "SELECT toUUID('{tenant}') AS tenant_id, \
                 toDateTime64('2026-01-01 00:00:00', 9, 'UTC') AS ts, number AS sample, \
                 CAST(toString(number) AS Nullable(String)) AS start, \
                 CAST('s' AS Nullable(String)) AS samples, toFloat64(number) AS n \
                 FROM numbers({count})"
            )
            .into(),
        ),
        values: Box::new([MetricValue {
            name: column("total"),
            description: "v".into(),
            unit: MetricUnit::Count,
            sql: "toFloat64(sum(n))".into(),
            is_additive: true,
            empty_bucket: EmptyBucket::Zero,
        }]),
    }
}

// The answer's own columns are named `start` and `samples`; a dimension of either name still
// reads its records' column.
#[test]
#[ignore = "needs the services"]
fn a_dimension_named_like_a_row_column_reads_its_own_values() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let def = labels(tenant, 2);
    let hours = range("2026-01-01T00:00:00Z", "2026-01-01T02:00:00Z");
    for query in [
        metric_query(hours, None, &[]),
        metric_query(hours, Some("1h"), &[]),
    ] {
        let rows = ch.fetch_rows(&def.compile(&query).expect("compiles").query);
        let dimensions: Vec<&[Option<String>]> = rows.iter().map(|row| &*row.dimensions).collect();
        let group = |label: &str| [Some(label.to_owned()), Some("s".to_owned())];
        let expected: Vec<[Option<String>; 2]> = match query.shape {
            scry_query::QueryShape::Series { .. } => {
                vec![group("0"), group("0"), group("1"), group("1")]
            }
            scry_query::QueryShape::Totals | scry_query::QueryShape::Table(_) => {
                vec![group("0"), group("1")]
            }
        };
        assert_eq!(dimensions, expected, "{:?}", query.shape);
        assert_eq!(rows[0].start, at("2026-01-01T00:00:00Z"));
    }
}

// More groups than the points hold: a page holds `POINTS_MAX` over the range's 1,003 buckets of
// them, 99, and reads one more, and the fill writes only the groups the page needs, so it stays
// under the test's memory cap.
#[test]
#[ignore = "needs the services"]
fn a_series_page_cut_by_the_points_reads_one_group_more_within_bounded_memory() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    // 5,000 groups of 1,000 hourly buckets: 5 million points, filled with string dimensions.
    let def = labels(tenant, 5_000);
    let query = metric_query(
        range("2026-01-01T00:00:00Z", "2026-02-11T16:00:00Z"),
        Some("1h"),
        &[],
    );
    let compiled = def.compile(&query).expect("compiles");
    assert_eq!(compiled.series_max(), POINTS_MAX / 1003);
    let rows: Vec<MetricRow> = ch.fetch_rows(&compiled.query);
    let groups: BTreeSet<&[Option<String>]> = rows.iter().map(|row| &*row.dimensions).collect();
    assert_eq!(groups.len(), 100);
    assert_eq!(rows.len(), 100 * 1000);

    // The last page reads from its offset to the last group, and no more.
    let last = MetricQuery {
        page: Page {
            offset: 4_950,
            size: PageSize::default(),
        },
        ..query
    };
    let rows: Vec<MetricRow> = ch.fetch_rows(&def.compile(&last).expect("compiles").query);
    let groups: BTreeSet<&[Option<String>]> = rows.iter().map(|row| &*row.dimensions).collect();
    assert_eq!(groups.len(), 50);
}

/// A metric of eight records for `tenant` at 2026-01-01T00:00Z, by `model` (`a`, `b`, `c` and
/// null, in turn) and `account` (`x` for the first four, else `y`).
fn models_by_account(tenant: TenantId) -> MetricDef {
    latency(MetricSource::Sql(
        format!(
            "SELECT toUUID('{tenant}') AS tenant_id, \
             toDateTime64('2026-01-01 00:00:00', 9, 'UTC') AS ts, number AS sample, \
             CAST(if(number % 4 = 3, NULL, ['a', 'b', 'c'][number % 4 + 1]) AS \
             Nullable(String)) AS model, CAST(if(number < 4, 'x', 'y') AS Nullable(String)) AS \
             account, toFloat64(number) AS duration_ms FROM numbers(8)"
        )
        .into(),
    ))
}

// One dimension's filters match any of their values, every filtered dimension must match, a
// repeated filter counts once, and a null dimension matches no filter.
#[test]
#[ignore = "needs the services"]
fn filters_match_any_value_of_a_dimension_and_every_dimension() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let def = models_by_account(tenant);
    let hour = range("2026-01-01T00:00:00Z", "2026-01-01T01:00:00Z");
    let groups = |filters: &[(&str, &str)]| -> Vec<[Option<String>; 2]> {
        let query = metric_query(hour, None, filters);
        ch.reading(tenant)
            .fetch_rows(&def.compile(&query).expect("compiles").query)
            .into_iter()
            .map(|row| {
                assert_eq!(row.samples, 1);
                let [model, account]: [Option<String>; 2] = row
                    .dimensions
                    .into_vec()
                    .try_into()
                    .expect("two dimensions");
                [model, account]
            })
            .collect()
    };
    let group = |model: &str, account: &str| [Some(model.to_owned()), Some(account.to_owned())];

    assert_eq!(
        groups(&[("model", "a"), ("model", "b"), ("model", "a")]),
        [
            group("a", "x"),
            group("a", "y"),
            group("b", "x"),
            group("b", "y")
        ]
    );
    assert_eq!(
        groups(&[("model", "a"), ("account", "y"), ("model", "b")]),
        [group("a", "y"), group("b", "y")]
    );
    let every_model = groups(&[("model", "a"), ("model", "b"), ("model", "c")]);
    assert_eq!(every_model.len(), 6);
    assert!(every_model.iter().all(|[model, _]| model.is_some()));
    assert_eq!(groups(&[]).len(), 8);
}

/// The latency records' one read, of the calls in the range, which the model filter reaches.
const CALLS_READ: Pushdown = Pushdown {
    reads: &[("core_llm_call", Bound::Range)],
    tenant_only: &[],
    filter: Some(Filter {
        dimension: "model",
        value: "m",
        column: "model",
    }),
};

// Planned and run as the feature reader, under its row policy, a metric still keeps the tenant,
// the range and its filter in its read's key condition, and reads only its tenant's rows.
#[test]
#[ignore = "needs the services"]
fn a_metric_keeps_its_conditions_in_its_read_and_reads_only_its_tenant_as_the_reader() {
    let def = latency_select();
    assert_filters_reach_the_reads(
        &[core_migrations()],
        &[MetricPushdown {
            def: &def,
            write: write_latency_calls,
            pushdown: &CALLS_READ,
            read_count: ReadCount::Any,
        }],
    );
    let hour = range("2026-01-01T00:00:00Z", "2026-01-01T01:00:00Z");
    assert_metrics_read_only_their_tenant(
        &[core_migrations()],
        hour,
        &[MetricFixture {
            def: &def,
            write: write_latency_calls,
        }],
    );
}

/// The latency records with each call's session joined, its parent session as the `account`,
/// reading the sessions from `sessions`, a table or a subquery.
fn latency_by_parent_session(sessions: &str) -> MetricDef {
    // The calls' side names `model` itself: ClickHouse pushes a filter on a cast over a joined
    // column down as the cast of its source column, which the check can't tie to the dimension.
    latency(MetricSource::Sql(
        format!(
            "SELECT call.tenant_id AS tenant_id, call.ts AS ts, call.event_id AS sample, \
             call.model AS model, \
             CAST(hex(session.parent_session_id) AS Nullable(String)) AS account, \
             toFloat64(call.output) AS duration_ms \
             FROM (SELECT tenant_id, ts, event_id, session_id, output, \
             CAST(served_model AS Nullable(String)) AS model FROM core_llm_call \
             WHERE {}) AS call \
             LEFT JOIN {sessions} AS session ON session.event_id = call.session_id",
            tenant_and_range_sql()
        )
        .into(),
    ))
}

/// Writes [`write_latency_calls`]'s calls and the one session they belong to, whose id is each
/// call's zero-default `session_id`.
fn write_latency_calls_in_a_session(ch: &ClickHouse, tenant: TenantId) {
    write_latency_calls(ch, tenant);
    ch.run(
        &format!(
            "INSERT INTO core_session (tenant_id, event_id, parent_session_id) \
             VALUES ('{tenant}', {}, {})",
            id(0),
            id(9)
        ),
        &[],
    );
}

/// The reads of a join of the calls in the range with their sessions, by `event_id`; the model
/// filter reaches the calls' read.
const JOINED_READS: Pushdown = Pushdown {
    reads: &[
        ("core_llm_call", Bound::Range),
        ("core_session", Bound::Key("event_id")),
    ],
    tenant_only: &[],
    filter: Some(Filter {
        dimension: "model",
        value: "m",
        column: "model",
    }),
};

// A join's right side limits its read by its own bound, the sessions of the range's calls,
// which the records name.
#[test]
#[ignore = "needs the services"]
fn a_joined_read_limited_by_a_bound_the_records_name_passes_the_pushdown_check() {
    let bounded = latency_by_parent_session(&format!(
        "(SELECT event_id, parent_session_id FROM core_session \
         WHERE {TENANT_SQL} AND event_id IN (SELECT session_id FROM core_llm_call \
         WHERE {}))",
        tenant_and_range_sql()
    ));
    assert_filters_reach_the_reads(
        &[core_migrations()],
        &[MetricPushdown {
            def: &bounded,
            write: write_latency_calls_in_a_session,
            pushdown: &JOINED_READS,
            read_count: ReadCount::Any,
        }],
    );
}

// A join's right side that only the tenant limits reads every session the tenant has.
#[test]
#[ignore = "needs the services"]
#[should_panic(expected = "core_session: no bound on event_id")]
fn a_joined_read_limited_only_by_the_tenant_fails_the_pushdown_check() {
    let unbounded = latency_by_parent_session("core_session");
    assert_filters_reach_the_reads(
        &[core_migrations()],
        &[MetricPushdown {
            def: &unbounded,
            write: write_latency_calls_in_a_session,
            pushdown: &JOINED_READS,
            read_count: ReadCount::Any,
        }],
    );
}

// Each value's type follows its empty bucket, whether or not it adds up: the distinct count of
// models is a `Float64` that doesn't add up.
#[test]
#[ignore = "needs the services"]
fn each_value_outputs_the_type_its_empty_bucket_declares() {
    assert_column_types(&ClickHouse::connect(), &latency_select());
}

// A quiet range still charts: a merged series answers every bucket, each value 0 or null by its
// empty bucket, while a series that keeps a dimension has no group to fill.
#[test]
#[ignore = "needs the services"]
fn a_series_without_records_fills_every_bucket_only_when_merged() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let def = latency_select();
    let hours = range("2026-01-01T00:00:00Z", "2026-01-01T03:00:00Z");
    let series = |group_by: Option<Box<[ColumnName]>>| {
        let query = MetricQuery {
            group_by,
            ..metric_query(hours, Some("1h"), &[])
        };
        ch.reading(tenant)
            .fetch_rows(&def.compile(&query).expect("compiles").query)
    };
    let empty = |start| MetricRow {
        start: at(start),
        dimensions: Box::new([]),
        samples: 0,
        values: Box::new([None, Some(0.0), Some(0.0)]),
    };
    assert_eq!(
        series(Some(Box::new([]))),
        [
            empty("2026-01-01T00:00:00Z"),
            empty("2026-01-01T01:00:00Z"),
            empty("2026-01-01T02:00:00Z"),
        ]
    );
    assert_eq!(series(Some(Box::new([column("model")]))), []);
    assert_eq!(series(None), []);
}

// A series reads whole granules, so its read meets rows of other tenants and rows outside the
// range, whose bucket starts no grid of the range holds. The guard against a missing start reads
// an aggregate, so ClickHouse can't push it into the read's PREWHERE, where those rows would
// fail it; one insert puts them all in one part, in the readers' tenant's granule, and the
// series runs as the feature reader, as a feature's query does.
#[test]
#[ignore = "needs the services"]
fn a_series_passes_the_rows_its_granules_hold_beyond_its_tenant_and_range() {
    let database = DedicatedDatabase::new("granule");
    let ch = ClickHouse::migrated((*database).clone(), &[core_migrations()], site_tenant());
    let (tenant, other) = (site_tenant(), ch.new_tenant());
    let calls = [
        (tenant, "2026-01-01 00:30:00"),
        (tenant, "2026-01-01 01:30:00"),
        (tenant, "2026-01-01 05:17:00"),
        (tenant, "2026-01-20 12:34:00"),
        (other, "2026-01-01 00:30:00"),
        (other, "2026-01-20 12:34:00"),
    ];
    let rows: Vec<String> = (1..)
        .zip(calls)
        .map(|(n, (owner, ts))| format!("('{owner}', {}, '{ts}', 'm', 1)", id(n)))
        .collect();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, served_model, output) VALUES {}",
            rows.join(", ")
        ),
        &[],
    );

    let hours = range("2026-01-01T00:00:00Z", "2026-01-01T03:00:00Z");
    let expected: Vec<(DateTime<Utc>, u64)> = [
        ("2026-01-01T00:00:00Z", 1),
        ("2026-01-01T01:00:00Z", 1),
        ("2026-01-01T02:00:00Z", 0),
    ]
    .map(|(start, samples)| (at(start), samples))
    .into();
    assert_eq!(
        merged_series(&ch.as_feature_reader(), hours, "1h", "UTC"),
        expected
    );
}
