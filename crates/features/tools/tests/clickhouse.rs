//! Tests of the tools metrics against ClickHouse (`just test-int scry-feature-tools`). Each test
//! makes random tenants.

use chrono::{DateTime, TimeDelta, Utc};
use scry_query::test_util::{column, metric_query};
use scry_query::{CompiledQuery, MetricDef, MetricQuery, MetricRow, Statement, TimeRange};
use scry_schema::TenantId;
use scry_store::test_util::{
    Bound, HttpClickHouse as ClickHouse, MetricFixture, MetricPushdown, Pushdown, ReadCount,
    assert_additive, assert_column_types, assert_filters_reach_the_reads,
    assert_metrics_read_only_their_tenant, id_literal as id, postgres_config, site_tenant,
};
use scry_store::{Postgres, core_migrations};

/// The model the fixture's model calls ran on, which no other test prices: the test databases
/// and their prices are shared.
const MODEL: &str = "tools-fixture-model";

/// A model a fixture's session switches to, which no test prices.
const OTHER_MODEL: &str = "tools-fixture-other-model";

/// A model a fixture's session switches to, which [`seed_prices`] prices at a third of [`MODEL`]'s
/// prices.
const SWITCH_MODEL: &str = "tools-fixture-switch-model";

/// [`MODEL`]'s output price in nano-dollars per million tokens: $15.
const OUTPUT_NANO_USD_PER_MTOK: u64 = 15_000_000_000;

/// Puts [`MODEL`]'s and [`SWITCH_MODEL`]'s prices in force in `ch`'s database, then reloads the
/// price dictionary so a query sees them at once; seeding again adds no row. Per million tokens,
/// [`MODEL`]: $3 uncached input, $0.30 cache reads, $3.75 five-minute and $6 one-hour cache
/// writes, and $15 output; [`SWITCH_MODEL`]: $1, $0.10, $1.25, $2 and $5.
fn seed_prices(ch: &ClickHouse) {
    // An input price makes the lookup take the model as its own rather than a catalog match.
    let prices = Statement::new(
        format!(
            "INSERT INTO prices (model, bucket, nano_usd_per_mtok, origin) \
             SELECT seed.model, seed.bucket, seed.price, 'seed' \
             FROM (VALUES ('{MODEL}', 'input_uncached', 3000000000::bigint), \
                ('{MODEL}', 'cache_read', 300000000::bigint), \
                ('{MODEL}', 'cache_write_5m', 3750000000::bigint), \
                ('{MODEL}', 'cache_write_1h', 6000000000::bigint), \
                ('{MODEL}', 'output', {OUTPUT_NANO_USD_PER_MTOK}::bigint), \
                ('{SWITCH_MODEL}', 'input_uncached', 1000000000::bigint), \
                ('{SWITCH_MODEL}', 'cache_read', 100000000::bigint), \
                ('{SWITCH_MODEL}', 'cache_write_5m', 1250000000::bigint), \
                ('{SWITCH_MODEL}', 'cache_write_1h', 2000000000::bigint), \
                ('{SWITCH_MODEL}', 'output', 5000000000::bigint)) \
                AS seed(model, bucket, price) \
             WHERE NOT EXISTS (SELECT 1 FROM prices \
                WHERE prices.model = seed.model AND prices.bucket = seed.bucket)"
        ),
        vec![],
    );
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(async {
            // A plain connection: migrating again would reset the readers' tenant.
            let postgres = Postgres::connect(&postgres_config(), ch.database().clone())
                .await
                .expect("connects");
            postgres
                .execute(site_tenant(), &prices)
                .await
                .expect("seeds");
        });
    ch.run("SYSTEM RELOAD DICTIONARY dict_prices", &[]);
}

fn instant(text: &str) -> DateTime<Utc> {
    text.parse().expect("an RFC 3339 time")
}

/// The range the fixture's records fall in, but for one at its end.
fn range() -> TimeRange {
    TimeRange::new(
        instant("2026-01-01T00:00:00Z"),
        instant("2026-01-01T02:00:00Z"),
    )
    .expect("a valid range")
}

fn metric_def(id: &str) -> MetricDef {
    let id = id.parse().expect("a valid metric id");
    scry_feature_tools::metrics()
        .find(|def| def.id == id)
        .expect("tools defines it")
}

/// Writes `tenant`'s fixture to every table a tools metric reads. In range: Claude Code calls
/// `Bash` ok in 2 s (`cargo test`), `Bash` failed in 5 s with exit code 1 and `ShellError`
/// (`git status | jq` and a stage that names no program), `Bash` denied, an MCP call to
/// `linear` ok in 1 s, an `Agent` call that started an `Explore` subagent with no end time, a
/// `Skill` call naming `pdf`, an `Agent` call that asked for `Plan` and whose result names
/// `Explore`, ok in 4 s; a Codex `exec_command` with no end whose command didn't parse, which
/// its item says failed with exit code 2, and a Codex `spawn_agent` asking for `explorer`,
/// whose end says `unknown` after 2 s, as a Codex output's does, and whose item says it
/// succeeded; a Codex code-mode `exec` whose end says `unknown` after 3 s and whose cell says
/// it failed. At the range's end, one more `Bash`. A Claude Code permission wait of 3 s on the
/// failed `Bash`, whose earlier end at 2 s rejected and whose last accepted, and a Codex wait of
/// 10 s on the `exec_command`, each reaching its call and its end through its harness's links,
/// and a synthetic harness's wait of 1 s on the MCP call that
/// names its call and shares its id with its end. Two hook runs, ok in 22 ms and failed in 100
/// ms with exit code 2. Claude Code model calls on [`MODEL`], with 10, 20, 30, 40 and 50 output
/// tokens: one attributed to the skill `pdf` and the subagent type `Explore`, one only its
/// transcript attributes (subagent type `Plan`), one attributed to nothing, a metered one
/// attributed to the MCP tool `linear` `get_issue` and the plugin `tracker`, and one only its
/// OTel facet attributes (subagent type `general-purpose`). The two in-range `Bash` calls'
/// `claude_code.tool` spans, classed `vcs`, each with a permission check of 1 s and 3 s, and a
/// check in another trace under the MCP call's span id, which is no check of it. Two Claude
/// Code hook events on `Bash`: a `PreToolUse` of 2 hooks in 148 ms, and a `PostToolUse` of 5 in
/// 518 ms, one of which blocked and one failed. A compaction that names a model call the
/// fixture doesn't hold.
fn write_fixture(ch: &ClickHouse, tenant: TenantId) {
    let inserts = [
        tool_calls(tenant),
        named_calls(tenant),
        call_facts(tenant),
        waits_and_hooks(tenant),
        spans_and_hook_events(tenant),
        model_calls(tenant),
        compaction(tenant),
    ];
    for insert in inserts.iter().flatten() {
        ch.run(insert, &[]);
    }
    ch.store_call_lines(tenant);
    ch.store_session_steps(tenant);
}

/// A time on 2026-01-01 between 00:00 and 01:00, as a ClickHouse literal.
fn t(minute: u32, second: u32) -> String {
    format!("'2026-01-01 00:{minute:02}:{second:02}'")
}

/// A time of day (`hh:mm:ss`) on 2026-01-01, as a ClickHouse literal.
fn at(time: &str) -> String {
    format!("'2026-01-01 {time}'")
}

/// A second of the last minute before 2026-01-01, as a ClickHouse literal.
fn before(second: &str) -> String {
    format!("'2025-12-31 23:59:{second}'")
}

/// The fixture's tool calls and their ends.
fn tool_calls(tenant: TenantId) -> Vec<String> {
    let (cc, codex) = (id(100), id(200));
    let call = |n: u32, start: &str, stream: &str, session: &str, rest: &str| {
        format!(
            "('{tenant}', {}, {start}, {start}, '{stream}', {session}, {rest})",
            id(n)
        )
    };
    vec![
        format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, start_time, stream, session_id, \
             name, kind, category, server, status, end_time) VALUES {}",
            [
                call(
                    1,
                    &t(10, 0),
                    "claude-code.transcript",
                    &cc,
                    "'Bash', 'builtin', 'shell', NULL, 'unknown', NULL"
                ),
                call(
                    2,
                    &t(20, 0),
                    "claude-code.transcript",
                    &cc,
                    "'Bash', 'builtin', 'shell', NULL, 'unknown', NULL"
                ),
                call(
                    3,
                    &t(25, 0),
                    "claude-code.transcript",
                    &cc,
                    "'Bash', 'builtin', 'shell', NULL, 'unknown', NULL"
                ),
                call(
                    4,
                    &t(30, 0),
                    "claude-code.transcript",
                    &cc,
                    "'mcp__linear__get_issue', 'mcp', 'other', 'linear', 'unknown', NULL"
                ),
                call(
                    5,
                    &t(35, 0),
                    "claude-code.transcript",
                    &cc,
                    "'Agent', 'subagent', 'agent_message', NULL, 'unknown', NULL"
                ),
                call(
                    6,
                    &t(40, 0),
                    "codex.rollout",
                    &codex,
                    "'exec_command', 'builtin', 'shell', NULL, 'unknown', NULL"
                ),
                call(
                    11,
                    &t(39, 0),
                    "codex.rollout",
                    &codex,
                    "'exec', 'builtin', 'other', NULL, 'unknown', NULL"
                ),
                call(
                    7,
                    "'2026-01-01 02:00:00'",
                    "claude-code.transcript",
                    &cc,
                    "'Bash', 'builtin', 'shell', NULL, 'unknown', NULL"
                ),
            ]
            .join(", ")
        ),
        format!(
            "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, end_time, \
             status, result_size_bytes, spawned_agent_type, exit_code) VALUES \
             ('{tenant}', {}, {e1}, 'claude-code.transcript', {cc}, {e1}, 'ok', 100, NULL, NULL), \
             ('{tenant}', {}, {e2}, 'claude-code.transcript', {cc}, {e2}, 'error', 2000, NULL, 1), \
             ('{tenant}', {}, {e3}, 'claude-code.transcript', {cc}, {e3}, 'denied', NULL, NULL, NULL), \
             ('{tenant}', {}, {e4}, 'claude-code.transcript', {cc}, {e4}, 'ok', 300, NULL, NULL), \
             ('{tenant}', {}, {e5}, 'claude-code.transcript', {cc}, {e5}, 'ok', NULL, 'Explore', NULL), \
             ('{tenant}', {}, {e11}, 'codex.rollout', {codex}, {e11}, 'unknown', NULL, NULL, NULL)",
            id(1),
            id(2),
            id(3),
            id(4),
            id(5),
            id(11),
            e1 = t(10, 2),
            e2 = t(20, 5),
            e3 = t(25, 0),
            e4 = t(30, 1),
            // An end before its start leaves the duration unknown.
            e5 = t(34, 0),
            e11 = t(39, 3),
        ),
    ]
}

/// Calls whose input names something, and the end that names what one of them ran: a skill, a
/// Codex call that asked for its type, and a Claude Code call that asked for `Plan` while its
/// result names the `Explore` that ran.
fn named_calls(tenant: TenantId) -> Vec<String> {
    let (cc, codex) = (id(100), id(200));
    vec![
        format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, start_time, stream, session_id, \
             name, kind, category, server, status, end_time, skill_name, requested_agent_type) \
             VALUES \
             ('{tenant}', {}, {s8}, {s8}, 'claude-code.transcript', {cc}, 'Skill', 'skill', \
              'other', NULL, 'unknown', NULL, 'pdf', NULL), \
             ('{tenant}', {}, {s9}, {s9}, 'codex.rollout', {codex}, 'spawn_agent', 'subagent', \
              'agent_message', NULL, 'unknown', NULL, NULL, 'explorer'), \
             ('{tenant}', {}, {s10}, {s10}, 'claude-code.transcript', {cc}, 'Agent', 'subagent', \
              'agent_message', NULL, 'unknown', NULL, NULL, 'Plan')",
            id(8),
            id(9),
            id(10),
            s8 = t(36, 0),
            s9 = t(37, 0),
            s10 = t(38, 0),
        ),
        format!(
            "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, \
             end_time, status, spawned_agent_type) VALUES \
             ('{tenant}', {}, {e9}, 'codex.rollout', {codex}, {e9}, 'unknown', NULL), \
             ('{tenant}', {}, {e10}, 'claude-code.transcript', {cc}, {e10}, 'ok', 'Explore')",
            id(9),
            id(10),
            e9 = t(37, 2),
            e10 = t(38, 4),
        ),
    ]
}

/// The decision, OTel facet, Codex item and cell, and shell rows of the fixture's tool calls.
fn call_facts(tenant: TenantId) -> Vec<String> {
    let (cc, codex) = (id(100), id(200));
    vec![
        // Codex approved call 6 by its configuration, then a person declined its retry: the
        // later decision is the call's.
        format!(
            "INSERT INTO core_tool_call_decision (tenant_id, event_id, ts, stream, session_id, \
             tool_call_id, permission_decision, decision_source) VALUES \
             ('{tenant}', {}, {}, 'claude-code.otel', {cc}, {}, 'accept', 'config'), \
             ('{tenant}', {}, {}, 'claude-code.otel', {cc}, {}, 'reject', 'user_reject'), \
             ('{tenant}', {}, {}, 'codex.otel', {codex}, {}, 'denied', 'User'), \
             ('{tenant}', {}, {}, 'codex.otel', {codex}, {}, 'approved', 'Config')",
            id(1),
            t(10, 0),
            id(1),
            id(3),
            t(25, 0),
            id(3),
            id(61),
            t(40, 1),
            id(6),
            id(60),
            t(40, 0),
            id(6),
        ),
        format!(
            "INSERT INTO core_tool_call_otel (tenant_id, event_id, ts, stream, session_id, \
             duration_ms, claude_code_error_type) VALUES ('{tenant}', {}, {}, 'claude-code.otel', \
             {cc}, 1500, 'ShellError')",
            id(2),
            t(20, 5)
        ),
        format!(
            "INSERT INTO core_codex_tool_call_item (tenant_id, event_id, ts, stream, session_id, \
             end_time, status, exit_code, duration_ms) VALUES \
             ('{tenant}', {}, {e6}, 'codex.rollout', {codex}, {e6}, 'error', 2, 2500), \
             ('{tenant}', {}, {e9}, 'codex.rollout', {codex}, {e9}, 'ok', NULL, NULL)",
            id(6),
            id(9),
            e6 = t(40, 3),
            e9 = t(37, 1),
        ),
        format!(
            "INSERT INTO core_codex_tool_call_cell (tenant_id, event_id, ts, stream, session_id, \
             turn_id, cell_id, role, status) VALUES \
             ('{tenant}', {}, {}, 'codex.otel', {codex}, {}, '1', 'exec', 'error')",
            id(11),
            t(39, 0),
            id(201),
        ),
        format!(
            "INSERT INTO core_tool_call_shell (tenant_id, event_id, ts, stream, session_id, \
             parse_status, stages) VALUES \
             ('{tenant}', {}, {}, 'claude-code.transcript', {cc}, 'clean', [('cargo', 'test')]), \
             ('{tenant}', {}, {}, 'claude-code.transcript', {cc}, 'clean', \
              [('git', 'status'), ('jq', NULL), (NULL, NULL)]), \
             ('{tenant}', {}, {}, 'codex.rollout', {codex}, 'fatal', [])",
            id(1),
            t(10, 0),
            id(2),
            t(20, 0),
            id(6),
            t(40, 0),
        ),
    ]
}

/// The fixture's Claude Code spans and hook event runs.
fn spans_and_hook_events(tenant: TenantId) -> Vec<String> {
    let (cc, cc_turn) = (id(100), id(110));
    let span = |n: u32,
                kind: &str,
                trace: &str,
                (span, parent): (&str, &str),
                (start, end): (String, String),
                rest: &str| {
        format!(
            "('{tenant}', {}, {start}, 'claude-code.otel', {cc}, '{kind}', '{trace}', '{span}', \
             {parent}, {start}, {end}, {rest})",
            id(n)
        )
    };
    let trace = "0af7651916cd43dd8448eb211c80319c";
    let tool = |call: u32| format!("{}, NULL, NULL, 'vcs'", id(call));
    let check = "NULL, 'accept', 'config', NULL";
    vec![
        format!(
            "INSERT INTO core_claude_code_span (tenant_id, event_id, ts, stream, session_id, kind, \
             trace_id, span_id, parent_span_id, start_time, end_time, step_event_id, \
             permission_decision, decision_source, bash_command_class) VALUES {}",
            [
                span(
                    31,
                    "claude_code.tool",
                    trace,
                    ("00000000000000d1", "NULL"),
                    (t(10, 0), t(10, 2)),
                    &tool(1)
                ),
                span(
                    32,
                    "claude_code.tool.blocked_on_user",
                    trace,
                    ("00000000000000e1", "'00000000000000d1'"),
                    (t(10, 0), t(10, 1)),
                    check
                ),
                span(
                    33,
                    "claude_code.tool",
                    trace,
                    ("00000000000000d2", "NULL"),
                    (t(20, 0), t(20, 5)),
                    &tool(2)
                ),
                span(
                    34,
                    "claude_code.tool.blocked_on_user",
                    trace,
                    ("00000000000000e2", "'00000000000000d2'"),
                    (t(20, 0), t(20, 3)),
                    check
                ),
                span(
                    35,
                    "claude_code.tool",
                    trace,
                    ("00000000000000d4", "NULL"),
                    (t(30, 0), t(30, 1)),
                    &format!("{}, NULL, NULL, NULL", id(4))
                ),
                span(
                    36,
                    "claude_code.tool.blocked_on_user",
                    "1bf7651916cd43dd8448eb211c80319c",
                    ("00000000000000e4", "'00000000000000d4'"),
                    (t(30, 0), t(30, 1)),
                    check
                ),
            ]
            .join(", ")
        ),
        format!(
            "INSERT INTO core_claude_code_hook_event_run (tenant_id, event_id, ts, stream, \
             session_id, turn_id, event, match_query, end_time, duration_ms, hook_count, \
             success_count, blocking_count, non_blocking_error_count, cancelled_count) VALUES \
             ('{tenant}', {}, {t1}, 'claude-code.otel', {cc}, {cc_turn}, 'PreToolUse', 'Bash', \
              {t1}, 148, 2, 2, 0, 0, 0), \
             ('{tenant}', {}, {t2}, 'claude-code.otel', {cc}, {cc_turn}, 'PostToolUse', 'Bash', \
              {t2}, 518, 5, 3, 1, 1, 0)",
            id(41),
            id(42),
            t1 = t(20, 0),
            t2 = t(20, 6),
        ),
    ]
}

/// The fixture's waits, their ends and links, and hook runs. As the harnesses write them, no wait
/// names its tool call and no end shares its wait's id: Claude Code keys an end by the tool call
/// and links under the wait's turn, Codex links under the wait's session. The synthetic harness's
/// wait takes the schema's other shape (`WaitRow`, `WaitEndRow`): it names its tool call, and its
/// end is under its own id with no link. The Claude Code wait has two ends: a rejection by
/// `user_reject` 2 s in, then the acceptance by `user_temporary` at 3 s that ends it.
fn waits_and_hooks(tenant: TenantId) -> Vec<String> {
    let (cc, cc_turn, codex, codex_turn) = (id(100), id(110), id(200), id(210));
    vec![
        format!(
            "INSERT INTO core_wait (tenant_id, event_id, ts, start_time, stream, session_id, \
             turn_id, kind, parent_event_id) VALUES \
             ('{tenant}', {}, {w1}, {w1}, 'claude-code.hook', {cc}, {cc_turn}, 'permission', NULL), \
             ('{tenant}', {}, {w2}, {w2}, 'codex.hook', {codex}, {codex_turn}, 'permission', NULL), \
             ('{tenant}', {}, {w3}, {w3}, 'synthetic.hook', {cc}, {cc_turn}, 'permission', {})",
            id(11),
            id(12),
            id(15),
            id(4),
            w1 = t(20, 0),
            w2 = t(40, 0),
            w3 = t(30, 0),
        ),
        format!(
            "INSERT INTO core_wait_end (tenant_id, event_id, ts, stream, session_id, turn_id, \
             end_time, status, permission_decision, decision_source) VALUES \
             ('{tenant}', {}, {e1}, 'claude-code.otel', {cc}, {cc_turn}, {e1}, 'ok', 'accept', \
              'user_temporary'), \
             ('{tenant}', {}, {e2}, 'codex.otel', {codex}, {codex_turn}, {e2}, 'ok', 'approved', \
              'User'), \
             ('{tenant}', {}, {e3}, 'synthetic.hook', {cc}, {cc_turn}, {e3}, 'ok', 'allow', \
              'config'), \
             ('{tenant}', {}, {e4}, 'claude-code.otel', {cc}, {cc_turn}, {e4}, 'ok', 'reject', \
              'user_reject')",
            id(14),
            id(13),
            id(15),
            id(16),
            e1 = t(20, 3),
            e2 = t(40, 10),
            e3 = t(30, 1),
            e4 = t(20, 2),
        ),
        format!(
            "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, \
             unit_version, unit_digest, kind, child_event_id, parent_event_id) VALUES \
             ('{tenant}', 'claude-code.wait', 1, {cc_turn}, 1, 1, {cc_turn}, 'batch', {cc_turn}, NULL), \
             ('{tenant}', 'claude-code.wait', 1, {cc_turn}, 1, 1, {cc_turn}, 'parent_tool_call', {}, {}), \
             ('{tenant}', 'claude-code.wait', 1, {cc_turn}, 1, 1, {cc_turn}, 'end_of', {}, {}), \
             ('{tenant}', 'claude-code.wait', 1, {cc_turn}, 1, 1, {cc_turn}, 'end_of', {}, {})",
            id(11),
            id(2),
            id(14),
            id(11),
            id(16),
            id(11),
        ),
        format!(
            "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, \
             unit_version, unit_digest, kind, child_event_id, parent_event_id) VALUES \
             ('{tenant}', 'codex.tools.waits', 1, {codex}, 1, 1, {codex}, 'batch', {codex}, NULL), \
             ('{tenant}', 'codex.tools.waits', 1, {codex}, 1, 1, {codex}, 'parent_tool_call', {}, {}), \
             ('{tenant}', 'codex.tools.waits', 1, {codex}, 1, 1, {codex}, 'end_of', {}, {})",
            id(12),
            id(6),
            id(13),
            id(12),
        ),
        format!(
            "INSERT INTO core_hook_run (tenant_id, event_id, ts, start_time, stream, session_id, \
             event, command, status, exit_code, duration_ms) VALUES \
             ('{tenant}', {}, {}, {}, 'claude-code.hook', {cc}, 'PreToolUse', 'scry hook', 'ok', 0, 22), \
             ('{tenant}', {}, {}, {}, 'claude-code.hook', {cc}, 'PreToolUse', 'scry hook', 'error', 2, 100)",
            id(21),
            t(10, 0),
            t(10, 0),
            id(22),
            t(50, 0),
            t(50, 0),
        ),
    ]
}

/// The fixture's model calls, and an unrelated row in each other table the priced lines read.
fn model_calls(tenant: TenantId) -> Vec<String> {
    let cc = id(100);
    vec![
        // Requested through Vertex AI, the last call bills per token.
        format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, stream, session_id, \
             requested_model, served_model, output, claude_code_agent_name) VALUES \
             ('{tenant}', {}, {}, {}, 'claude-code.transcript', {cc}, NULL, '{MODEL}', 10, \
              'Explore'), \
             ('{tenant}', {}, {}, {}, 'claude-code.transcript', {cc}, NULL, '{MODEL}', 20, 'Plan'), \
             ('{tenant}', {}, {}, {}, 'claude-code.transcript', {cc}, NULL, '{MODEL}', 30, NULL), \
             ('{tenant}', {}, {}, {}, 'claude-code.transcript', {cc}, '{MODEL}@20260101', \
              '{MODEL}', 40, NULL), \
             ('{tenant}', {}, {}, {}, 'claude-code.transcript', {cc}, NULL, '{MODEL}', 50, NULL)",
            id(31),
            t(36, 0),
            t(36, 0),
            id(32),
            t(37, 0),
            t(37, 0),
            id(33),
            t(38, 0),
            t(38, 0),
            id(34),
            t(39, 0),
            t(39, 0),
            id(35),
            t(39, 30),
            t(39, 30),
        ),
        // The second call has no facet, the third's names nothing, and only the fifth's names
        // its subagent type.
        format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
             claude_code_skill_name, claude_code_mcp_server_name, claude_code_mcp_tool_name, \
             claude_code_plugin_name, claude_code_agent_name) VALUES \
             ('{tenant}', {}, {}, 'claude-code.otel', {cc}, 'pdf', NULL, NULL, NULL, NULL), \
             ('{tenant}', {}, {}, 'claude-code.otel', {cc}, NULL, NULL, NULL, NULL, NULL), \
             ('{tenant}', {}, {}, 'claude-code.otel', {cc}, NULL, 'linear', 'get_issue', 'tracker', \
              NULL), \
             ('{tenant}', {}, {}, 'claude-code.otel', {cc}, NULL, NULL, NULL, NULL, \
              'general-purpose')",
            id(31),
            t(36, 0),
            id(33),
            t(38, 0),
            id(34),
            t(39, 0),
            id(35),
            t(39, 30),
        ),
        // A call only OTel saw, which no transcript line names: its facet is the call.
        format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
             requested_model, check_output, claude_code_skill_name) VALUES \
             ('{tenant}', {}, {}, 'claude-code.otel', {cc}, '{MODEL}', 60, 'xlsx')",
            id(36),
            t(39, 45),
        ),
        // A row in each other table the priced lines read, keyed to no call of the fixture, so
        // the plan check sees every read and no count changes.
        format!(
            "INSERT INTO core_claude_code_api_request (tenant_id, event_id, ts, stream, \
             session_id) VALUES ('{tenant}', {}, {}, 'claude-code.otel', {})",
            id(41),
            t(36, 0),
            id(300),
        ),
        format!(
            "INSERT INTO core_turn (tenant_id, event_id, ts, stream, session_id, start_time) \
             VALUES ('{tenant}', {}, {at}, 'claude-code.transcript', {}, {at})",
            id(42),
            id(300),
            at = t(36, 0),
        ),
        format!(
            "INSERT INTO core_claude_code_llm_call_end (tenant_id, event_id, ts, stream, \
             session_id, output) VALUES ('{tenant}', {}, {}, 'claude-code.transcript', {}, 1)",
            id(43),
            t(36, 0),
            id(300),
        ),
        format!(
            "INSERT INTO core_claude_code_llm_call_iteration (tenant_id, event_id, ts, stream, \
             session_id, parent_event_id, iteration, model) VALUES ('{tenant}', {}, {}, \
             'claude-code.transcript', {}, {}, 1, 'm-a')",
            id(44),
            t(36, 0),
            id(300),
            id(43),
        ),
        format!(
            "INSERT INTO core_session_billing (tenant_id, event_id, ts, stream, provider, \
             auth_mode) VALUES ('{tenant}', {}, {}, 'codex.rollout', 'openai', 'apikey')",
            id(300),
            t(36, 0),
        ),
        format!(
            "INSERT INTO core_quota_sample (tenant_id, event_id, ts, stream, harness, account, \
             window, used_basis_points, fetched_at) VALUES ('{tenant}', {}, {at}, \
             'claude-code.quota', 'claude-code', 'acct', 'five_hour', 100, {at})",
            id(45),
            at = t(5, 0),
        ),
    ]
}

/// The fixture's compaction, which names a model call the fixture doesn't hold, so the plan check
/// sees `tools.context`'s read of it.
fn compaction(tenant: TenantId) -> Vec<String> {
    vec![format!(
        "INSERT INTO core_compaction (tenant_id, event_id, ts, stream, session_id, start_time, \
         llm_call_id) VALUES ('{tenant}', {}, {at}, 'claude-code.transcript', {}, {at}, {})",
        id(46),
        id(100),
        id(47),
        at = t(36, 0),
    )]
}

/// Runs `query` against `def` for `tenant`.
fn run(ch: &ClickHouse, tenant: TenantId, def: &MetricDef, query: &MetricQuery) -> Vec<MetricRow> {
    ch.reading(tenant)
        .fetch_rows(&def.compile(query).expect("compiles").query)
}

/// A total's row: its dimensions, samples and values.
fn row(dimensions: &[Option<&str>], samples: u64, values: &[Option<f64>]) -> MetricRow {
    MetricRow {
        start: instant("2026-01-01T00:00:00Z"),
        dimensions: dimensions.iter().map(|d| d.map(str::to_owned)).collect(),
        samples,
        values: values.into(),
    }
}

fn group_by(names: &[&str], filters: &[(&str, &str)]) -> MetricQuery {
    MetricQuery {
        group_by: Some(names.iter().map(|name| column(name)).collect()),
        ..metric_query(range(), None, filters)
    }
}

#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::too_many_lines,
    reason = "one expected row per harness and tool"
)]
fn calls_count_each_outcome_and_duration() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_fixture(&ch, tenant);
    let calls = metric_def("tools.calls");

    // call_count, failure_count, failure_rate, denied_count, p50, p95, p99, execution p50, p95
    // and p99, result p95, permission p50 and p95, duration total.
    assert_eq!(
        run(&ch, tenant, &calls, &group_by(&["harness", "tool"], &[])),
        [
            row(
                &[Some("claude-code"), Some("Agent")],
                2,
                &[
                    Some(2.0),
                    Some(0.0),
                    Some(0.0),
                    Some(0.0),
                    Some(4000.0),
                    Some(4000.0),
                    Some(4000.0),
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    Some(4000.0)
                ]
            ),
            // Failed one of the two that ran; the denied call never ran. The two that ran waited
            // 1 s and 3 s on their permission checks.
            row(
                &[Some("claude-code"), Some("Bash")],
                3,
                &[
                    Some(3.0),
                    Some(1.0),
                    Some(0.5),
                    Some(1.0),
                    Some(2000.0),
                    Some(4700.0),
                    Some(4940.0),
                    Some(1500.0),
                    Some(1500.0),
                    Some(1500.0),
                    Some(1905.0),
                    Some(2000.0),
                    Some(2900.0),
                    Some(7000.0)
                ]
            ),
            row(
                &[Some("claude-code"), Some("Skill")],
                1,
                &[
                    Some(1.0),
                    Some(0.0),
                    None,
                    Some(0.0),
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    Some(0.0)
                ]
            ),
            row(
                &[Some("claude-code"), Some("mcp__linear__get_issue")],
                1,
                &[
                    Some(1.0),
                    Some(0.0),
                    Some(0.0),
                    Some(0.0),
                    Some(1000.0),
                    Some(1000.0),
                    Some(1000.0),
                    None,
                    None,
                    None,
                    Some(300.0),
                    // Its only check span is in another trace.
                    None,
                    None,
                    Some(1000.0)
                ]
            ),
            // Its cell's failure, not its end's `unknown`.
            row(
                &[Some("codex"), Some("exec")],
                1,
                &[
                    Some(1.0),
                    Some(1.0),
                    Some(1.0),
                    Some(0.0),
                    Some(3000.0),
                    Some(3000.0),
                    Some(3000.0),
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    Some(3000.0)
                ]
            ),
            // No end, but its item says it failed.
            row(
                &[Some("codex"), Some("exec_command")],
                1,
                &[
                    Some(1.0),
                    Some(1.0),
                    Some(1.0),
                    Some(0.0),
                    None,
                    None,
                    None,
                    Some(2500.0),
                    Some(2500.0),
                    Some(2500.0),
                    None,
                    None,
                    None,
                    Some(0.0)
                ]
            ),
            // Its item's success, not its end's `unknown`.
            row(
                &[Some("codex"), Some("spawn_agent")],
                1,
                &[
                    Some(1.0),
                    Some(0.0),
                    Some(0.0),
                    Some(0.0),
                    Some(2000.0),
                    Some(2000.0),
                    Some(2000.0),
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    Some(2000.0)
                ]
            ),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn calls_class_each_failure_and_name_each_skill_and_subagent_type() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_fixture(&ch, tenant);
    let calls = metric_def("tools.calls");

    // A failure's class is its stored status, error type and exit code: its end's, else its Codex
    // item's or cell's.
    let failed = group_by(
        &["status", "error_type", "exit_code"],
        &[("status", "error")],
    );
    assert_eq!(
        run(&ch, tenant, &calls, &failed)
            .iter()
            .map(|row| (row.dimensions.clone(), row.samples))
            .collect::<Vec<_>>(),
        [
            (
                vec![
                    Some("error".to_owned()),
                    Some("ShellError".to_owned()),
                    Some("1".to_owned())
                ]
                .into_boxed_slice(),
                1
            ),
            (
                vec![Some("error".to_owned()), None, Some("2".to_owned())].into_boxed_slice(),
                1
            ),
            (
                vec![Some("error".to_owned()), None, None].into_boxed_slice(),
                1
            )
        ]
    );

    // A subagent's type is what ran, which Claude Code's result names, else what its call asked
    // for; a skill call names its skill.
    let samples_by = |dimension: &str, kind: &str| {
        run(
            &ch,
            tenant,
            &calls,
            &group_by(&[dimension], &[("kind", kind)]),
        )
        .into_iter()
        .map(|row| (row.dimensions, row.samples))
        .collect::<Vec<_>>()
    };
    let dimensions = |text: &str| -> Box<[Option<String>]> { [Some(text.to_owned())].into() };
    assert_eq!(
        samples_by("subagent_type", "subagent"),
        [(dimensions("Explore"), 2), (dimensions("explorer"), 1)]
    );
    assert_eq!(samples_by("skill", "skill"), [(dimensions("pdf"), 1)]);
}

#[test]
#[ignore = "needs the services"]
fn calls_carry_their_decision_whoever_made_it() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_fixture(&ch, tenant);
    let calls = metric_def("tools.calls");
    let dims =
        |harness: &str, decision: Option<&str>, source: Option<&str>| -> Box<[Option<String>]> {
            [Some(harness), decision, source]
                .map(|d| d.map(str::to_owned))
                .into()
        };
    assert_eq!(
        run(
            &ch,
            tenant,
            &calls,
            &group_by(&["harness", "permission_decision", "decision_source"], &[])
        )
        .iter()
        .map(|row| (row.dimensions.clone(), row.samples))
        .collect::<Vec<_>>(),
        [
            (dims("claude-code", Some("accept"), Some("config")), 1),
            (dims("claude-code", Some("reject"), Some("user_reject")), 1),
            (dims("claude-code", None, None), 5),
            (dims("codex", Some("denied"), Some("User")), 1),
            (dims("codex", None, None), 2),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn calls_carry_claude_codes_shell_command_class_from_their_span() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_fixture(&ch, tenant);
    let calls = metric_def("tools.calls");
    // The denied `Bash` call has no span, so no class.
    assert_eq!(
        run(
            &ch,
            tenant,
            &calls,
            &group_by(&["bash_command_class"], &[("tool", "Bash")])
        )
        .iter()
        .map(|row| (row.dimensions.clone(), row.samples))
        .collect::<Vec<_>>(),
        [([Some("vcs".to_owned())].into(), 2), ([None].into(), 1),]
    );
}

#[test]
#[ignore = "needs the services"]
fn shell_runs_count_each_program_with_its_calls_outcome() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_fixture(&ch, tenant);
    let runs = metric_def("tools.shell_runs");
    let rows: Vec<_> = run(
        &ch,
        tenant,
        &runs,
        &group_by(&["program", "subcommand", "parse_status"], &[]),
    )
    .into_iter()
    .map(|row| (row.dimensions, row.values[0], row.values[2]))
    .collect();
    let dims =
        |program: Option<&str>, subcommand: Option<&str>, parse: &str| -> Box<[Option<String>]> {
            [program, subcommand, Some(parse)]
                .map(|d| d.map(str::to_owned))
                .into()
        };
    assert_eq!(
        rows,
        [
            (
                dims(Some("cargo"), Some("test"), "clean"),
                Some(1.0),
                Some(0.0)
            ),
            (
                dims(Some("git"), Some("status"), "clean"),
                Some(1.0),
                Some(1.0)
            ),
            (dims(Some("jq"), None, "clean"), Some(1.0), Some(1.0)),
            // A parsed stage that names no program is a run too.
            (dims(None, None, "clean"), Some(1.0), Some(1.0)),
            // A command that didn't parse is one run with no program; its item says it failed.
            (dims(None, None, "fatal"), Some(1.0), Some(1.0)),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn calls_count_each_shell_call_once_under_its_lead_program() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    // Two more `Bash` calls whose lines open with plumbing: `cd … && make 2>&1 | tail` and
    // `cd … && cat …`, all plumbing.
    let (cc, make, cat) = (id(100), id(71), id(72));
    for insert in [
        format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, start_time, stream, session_id, \
             name, kind, category, status) VALUES \
             ('{tenant}', {make}, {at}, {at}, 'claude-code.transcript', {cc}, 'Bash', 'builtin', \
              'shell', 'unknown'), \
             ('{tenant}', {cat}, {at}, {at}, 'claude-code.transcript', {cc}, 'Bash', 'builtin', \
              'shell', 'unknown')",
            at = t(41, 0),
        ),
        format!(
            "INSERT INTO core_tool_call_shell (tenant_id, event_id, ts, stream, session_id, \
             parse_status, stages) VALUES \
             ('{tenant}', {make}, {at}, 'claude-code.transcript', {cc}, 'clean', \
              [('cd', NULL), ('make', NULL), ('tail', NULL)]), \
             ('{tenant}', {cat}, {at}, 'claude-code.transcript', {cc}, 'clean', \
              [('cd', NULL), ('cat', NULL)])",
            at = t(41, 0),
        ),
    ] {
        ch.run(&insert, &[]);
    }
    write_fixture(&ch, tenant);
    let calls = metric_def("tools.calls");
    let rows: Vec<_> = run(
        &ch,
        tenant,
        &calls,
        &group_by(&["tool", "lead_program"], &[("kind", "builtin")]),
    )
    .into_iter()
    .map(|row| (row.dimensions, row.samples))
    .collect();
    let dims = |tool: &str, program: Option<&str>| -> Box<[Option<String>]> {
        [Some(tool), program].map(|d| d.map(str::to_owned)).into()
    };
    assert_eq!(
        rows,
        [
            (dims("Bash", Some("cargo")), 1),
            // A line of nothing but plumbing takes its last stage.
            (dims("Bash", Some("cat")), 1),
            (dims("Bash", Some("git")), 1),
            // The lead skips the plumbing before it.
            (dims("Bash", Some("make")), 1),
            // The denied call has no parsed command, so it is no shell call.
            (dims("Bash", None), 1),
            (dims("exec", None), 1),
            (dims("exec_command", Some("unparsed")), 1),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn waits_reach_their_tool_and_end_by_their_own_ids_or_their_harness_links() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_fixture(&ch, tenant);
    let waits = metric_def("tools.waits");
    // The Claude Code wait takes its latest end and that end's decision, not its earlier rejection.
    assert_eq!(
        run(
            &ch,
            tenant,
            &waits,
            &group_by(&["harness", "tool", "permission_decision"], &[])
        ),
        [
            row(
                &[Some("claude-code"), Some("Bash"), Some("accept")],
                1,
                &[Some(1.0), Some(3000.0), Some(3000.0)]
            ),
            row(
                &[Some("codex"), Some("exec_command"), Some("approved")],
                1,
                &[Some(1.0), Some(10_000.0), Some(10_000.0)]
            ),
            row(
                &[
                    Some("synthetic"),
                    Some("mcp__linear__get_issue"),
                    Some("allow")
                ],
                1,
                &[Some(1.0), Some(1000.0), Some(1000.0)]
            ),
        ]
    );

    // Each wait reads its kind from its own row, its decision's source from its latest end, and
    // the waited-for call's kind and server from that call's step.
    assert_eq!(
        run(
            &ch,
            tenant,
            &waits,
            &group_by(
                &[
                    "harness",
                    "wait_kind",
                    "kind",
                    "mcp_server",
                    "decision_source"
                ],
                &[]
            )
        ),
        [
            row(
                &[
                    Some("claude-code"),
                    Some("permission"),
                    Some("builtin"),
                    None,
                    Some("user_temporary")
                ],
                1,
                &[Some(1.0), Some(3000.0), Some(3000.0)]
            ),
            row(
                &[
                    Some("codex"),
                    Some("permission"),
                    Some("builtin"),
                    None,
                    Some("User")
                ],
                1,
                &[Some(1.0), Some(10_000.0), Some(10_000.0)]
            ),
            row(
                &[
                    Some("synthetic"),
                    Some("permission"),
                    Some("mcp"),
                    Some("linear"),
                    Some("config")
                ],
                1,
                &[Some(1.0), Some(1000.0), Some(1000.0)]
            ),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn hook_runs_count_failures_and_run_times() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_fixture(&ch, tenant);
    let hooks = metric_def("tools.hook_runs");
    assert_eq!(
        run(&ch, tenant, &hooks, &group_by(&["event", "command"], &[])),
        [row(
            &[Some("PreToolUse"), Some("scry hook")],
            2,
            &[
                Some(2.0),
                Some(1.0),
                Some(0.5),
                Some(61.0),
                Some(96.1),
                Some(122.0)
            ]
        )]
    );
}

#[test]
#[ignore = "needs the services"]
fn hook_events_count_their_hooks_outcomes_and_times() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_fixture(&ch, tenant);
    let events = metric_def("tools.hook_events");
    // event_count, hook_count, blocking_count, non_blocking_error_count, cancelled_count, p50,
    // p95.
    assert_eq!(
        run(&ch, tenant, &events, &group_by(&["match_query"], &[])),
        [row(
            &[Some("Bash")],
            2,
            &[
                Some(2.0),
                Some(7.0),
                Some(1.0),
                Some(1.0),
                Some(0.0),
                Some(333.0),
                Some(499.5)
            ]
        )]
    );
}

#[test]
#[ignore = "needs the services"]
fn attributed_cost_groups_by_what_claude_code_names() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_fixture(&ch, tenant);
    seed_prices(&ch);
    let cost = metric_def("tools.attributed_cost");
    // A call costs its output tokens at $15 per million: 10 tokens are 150,000 nano-dollars. The
    // call attributed to nothing is left out, and the one only OTel saw counts.
    let dimensions = [
        "billing_kind",
        "skill",
        "mcp_server",
        "mcp_tool",
        "subagent_type",
        "plugin",
    ];
    assert_eq!(
        run(&ch, tenant, &cost, &group_by(&dimensions, &[])),
        [
            row(
                &[
                    Some("metered"),
                    None,
                    Some("linear"),
                    Some("get_issue"),
                    None,
                    Some("tracker")
                ],
                1,
                &[Some(600_000.0), Some(1.0), Some(1.0), Some(0.0)]
            ),
            row(
                &[
                    Some("unknown"),
                    Some("pdf"),
                    None,
                    None,
                    Some("Explore"),
                    None
                ],
                1,
                &[Some(150_000.0), Some(1.0), Some(1.0), Some(0.0)]
            ),
            row(
                &[Some("unknown"), Some("xlsx"), None, None, None, None],
                1,
                &[Some(900_000.0), Some(1.0), Some(1.0), Some(0.0)]
            ),
            row(
                &[Some("unknown"), None, None, None, Some("Plan"), None],
                1,
                &[Some(300_000.0), Some(1.0), Some(1.0), Some(0.0)]
            ),
            row(
                &[
                    Some("unknown"),
                    None,
                    None,
                    None,
                    Some("general-purpose"),
                    None
                ],
                1,
                &[Some(750_000.0), Some(1.0), Some(1.0), Some(0.0)]
            ),
        ]
    );
}

/// Native calls whose iterations distinguish priced usage lines from distinct enclosing calls.
fn write_attributed_coverage(ch: &ClickHouse, tenant: TenantId) {
    let session = id(900);
    for (call, tool, output, metered, time) in [
        (901, "zero", 0, false, at("00:45:00")),
        (902, "unknown", 20, false, at("00:45:01")),
        (903, "partial", 30, false, at("00:45:02")),
        (904, "multiline", 30, false, at("00:45:03")),
        (905, "partial", 10, true, at("00:45:04")),
        (906, "boundary", 1000, false, at("02:00:00")),
    ] {
        let requested = if metered {
            format!("'{MODEL}@20260101'")
        } else {
            "NULL".into()
        };
        ch.run(
            &format!(
                "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, stream, \
                 session_id, requested_model, served_model, output) VALUES \
                 ('{tenant}', {call}, {time}, {time}, 'claude-code.transcript', {session}, \
                  {requested}, '{MODEL}', {output})",
                call = id(call),
            ),
            &[],
        );
        ch.run(
            &format!(
                "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
                 claude_code_mcp_server_name, claude_code_mcp_tool_name) VALUES \
                 ('{tenant}', {call}, {time}, 'claude-code.otel', {session}, 'coverage', '{tool}')",
                call = id(call),
            ),
            &[],
        );
    }
    for (event, call, iteration, model, output) in [
        (911, 901, 1, MODEL, 0),
        (912, 902, 1, OTHER_MODEL, 20),
        (913, 903, 1, MODEL, 10),
        (914, 903, 2, OTHER_MODEL, 20),
        (915, 904, 1, MODEL, 10),
        (916, 904, 2, MODEL, 20),
    ] {
        ch.run(
            &format!(
                "INSERT INTO core_claude_code_llm_call_iteration (tenant_id, event_id, ts, \
                 stream, session_id, parent_event_id, iteration, model, output) VALUES \
                 ('{tenant}', {}, {}, 'claude-code.transcript', {session}, {}, \
                  {iteration}, '{model}', {output})",
                id(event),
                at("00:45:05"),
                id(call),
            ),
            &[],
        );
    }
    ch.store_call_lines(tenant);
}

#[test]
#[ignore = "needs the services"]
fn attributed_cost_counts_actual_priced_lines_without_changing_call_counts() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    seed_prices(&ch);
    write_attributed_coverage(&ch, tenant);
    // Identical identities in another tenant must not add any usage or coverage.
    write_attributed_coverage(&ch, ch.new_tenant());
    let cost = metric_def("tools.attributed_cost");
    let filter = [("mcp_server", "coverage")];
    assert_eq!(
        run(
            &ch,
            tenant,
            &cost,
            &group_by(&["billing_kind", "mcp_tool"], &filter)
        ),
        [
            row(
                &[Some("metered"), Some("partial")],
                1,
                &[Some(150_000.0), Some(1.0), Some(1.0), Some(0.0)]
            ),
            row(
                &[Some("unknown"), Some("multiline")],
                1,
                &[Some(450_000.0), Some(1.0), Some(2.0), Some(0.0)]
            ),
            row(
                &[Some("unknown"), Some("partial")],
                1,
                &[Some(150_000.0), Some(1.0), Some(1.0), Some(1.0)]
            ),
            row(
                &[Some("unknown"), Some("unknown")],
                1,
                &[Some(0.0), Some(1.0), Some(0.0), Some(1.0)]
            ),
            row(
                &[Some("unknown"), Some("zero")],
                1,
                &[Some(0.0), Some(1.0), Some(1.0), Some(0.0)]
            ),
        ]
    );
    assert_eq!(
        run(&ch, tenant, &cost, &group_by(&["billing_kind"], &filter)),
        [
            row(
                &[Some("metered")],
                1,
                &[Some(150_000.0), Some(1.0), Some(1.0), Some(0.0)]
            ),
            row(
                &[Some("unknown")],
                4,
                &[Some(600_000.0), Some(4.0), Some(4.0), Some(2.0)]
            ),
        ]
    );
    assert_eq!(
        run(
            &ch,
            tenant,
            &cost,
            &group_by(&["billing_kind", "model"], &filter)
        ),
        [
            row(
                &[Some("metered"), Some(MODEL)],
                1,
                &[Some(150_000.0), Some(1.0), Some(1.0), Some(0.0)]
            ),
            row(
                &[Some("unknown"), Some(MODEL)],
                3,
                &[Some(600_000.0), Some(3.0), Some(4.0), Some(0.0)]
            ),
            row(
                &[Some("unknown"), Some(OTHER_MODEL)],
                2,
                &[Some(0.0), Some(2.0), Some(0.0), Some(2.0)]
            ),
        ]
    );
}

/// The context fixture's sessions, as their stream and id: a Claude Code session, and a Codex
/// session whose calls fall between its, one at the same time as one of them.
fn context_sessions() -> [(&'static str, String); 2] {
    [
        ("claude-code.transcript", id(400)),
        ("codex.rollout", id(500)),
    ]
}

/// Model calls and tool calls, each call's result ending before the next model call of its
/// session (see the test for what each gap covers).
fn context_fixture(tenant: TenantId) -> Vec<String> {
    let [claude, codex] = &context_sessions();
    // (id, session, ts, model, input_uncached, cache_read, cache_write_5m, cache_write_1h, output)
    let model_calls = [
        (401, claude, before("40"), MODEL, 500, 0, 0, 0, "0"),
        (402, claude, at("00:00:05"), MODEL, 900, 0, 0, 0, "50"),
        (501, codex, at("00:00:15"), MODEL, 2000, 0, 0, 0, "100"),
        (403, claude, at("00:00:20"), MODEL, 0, 900, 450, 0, "NULL"),
        (502, codex, at("00:00:20"), MODEL, 300, 2000, 0, 0, "50"),
        (404, claude, at("00:00:40"), MODEL, 0, 1370, 0, 80, "10"),
        (503, codex, at("00:00:45"), MODEL, 50, 2300, 0, 0, "10"),
        (405, claude, at("00:01:00"), MODEL, 300, 0, 0, 0, "5"),
        (504, codex, at("00:01:05"), OTHER_MODEL, 2500, 0, 0, 0, "0"),
        (506, codex, at("01:00:00"), OTHER_MODEL, 2600, 0, 0, 0, "20"),
        (507, codex, at("01:00:30"), OTHER_MODEL, 400, 0, 0, 0, "0"),
        (508, codex, at("02:00:10"), OTHER_MODEL, 500, 0, 0, 0, "0"),
    ]
    .map(
        |(n, (stream, session), ts, model, uncached, read, write_5m, write_1h, output)| {
            // Codex records only the model it asked for; Claude Code's transcript, the one served.
            let (requested, served) = if *stream == codex.0 {
                (format!("'{model}'"), "NULL".to_owned())
            } else {
                ("NULL".to_owned(), format!("'{model}'"))
            };
            format!(
                "('{tenant}', {}, {ts}, {ts}, '{stream}', {session}, {requested}, {served}, \
                 {uncached}, {read}, {write_5m}, {write_1h}, {output})",
                id(n)
            )
        },
    );
    let mut inserts = vec![
        format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, stream, session_id, \
             requested_model, served_model, input_uncached, cache_read, cache_write_5m, \
             cache_write_1h, output) VALUES {}",
            model_calls.join(", ")
        ),
        format!(
            "INSERT INTO core_claude_code_llm_call_end (tenant_id, event_id, ts, stream, \
             session_id, output) VALUES ('{tenant}', {}, {}, '{}', {}, 20)",
            id(403),
            at("00:00:20"),
            claude.0,
            claude.1
        ),
        // The Codex compaction whose own request is the call at 01:00.
        format!(
            "INSERT INTO core_compaction (tenant_id, event_id, ts, stream, session_id, \
             start_time, llm_call_id) VALUES ('{tenant}', {}, {at}, '{}', {}, {at}, {})",
            id(509),
            codex.0,
            codex.1,
            id(506),
            at = at("01:00:00"),
        ),
        // A Claude Code compaction, whose row can't name its own request, the OTel call at 00:55,
        // and the link that joins them.
        format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, stream, session_id, \
             requested_model, input_uncached, output) \
             VALUES ('{tenant}', {}, {at}, {at}, 'claude-code.otel', {}, '{MODEL}', 5000, 300)",
            id(406),
            claude.1,
            at = at("00:00:55"),
        ),
        format!(
            "INSERT INTO core_compaction (tenant_id, event_id, ts, stream, session_id, \
             start_time, llm_call_id) VALUES ('{tenant}', {}, {}, '{}', {}, {}, NULL)",
            id(409),
            at("00:00:58"),
            claude.0,
            claude.1,
            at("00:00:51"),
        ),
        format!(
            "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, \
             unit_version, unit_digest, kind, child_event_id, parent_event_id) VALUES \
             ('{tenant}', 'claude-code.summary', 1, {session}, 1, 1, {session}, 'batch', \
              {session}, NULL), \
             ('{tenant}', 'claude-code.summary', 1, {session}, 1, 1, {session}, 'summary_of', \
              {}, {})",
            id(406),
            id(409),
            session = claude.1,
        ),
    ];
    inserts.extend(context_tool_calls(tenant));
    inserts
}

/// The context fixture's tool calls and their ends.
fn context_tool_calls(tenant: TenantId) -> [String; 2] {
    let [claude, codex] = &context_sessions();
    // (id, session, name, start, end, result_size_bytes)
    let tool_calls = [
        (411, claude, "Read", before("50"), before("58"), "300"),
        (412, claude, "Read", at("00:00:01"), at("00:00:02"), "100"),
        (413, claude, "Read", at("00:00:06"), at("00:00:10"), "3000"),
        (414, claude, "Grep", at("00:00:06"), at("00:00:12"), "1000"),
        (511, codex, "exec", at("00:00:08"), at("00:00:12"), "400"),
        (512, codex, "exec", at("00:00:16"), at("00:00:18"), "1000"),
        (415, claude, "Bash", at("00:00:21"), at("00:00:30"), "NULL"),
        (416, claude, "Read", at("00:00:21"), at("00:00:31"), "200"),
        (513, codex, "exec", at("00:00:31"), at("00:00:35"), "300"),
        (417, claude, "Read", at("00:00:41"), at("00:00:50"), "500"),
        (514, codex, "exec", at("00:00:46"), at("00:00:50"), "200"),
        (418, claude, "Read", at("00:01:01"), at("00:01:10"), "100"),
        (515, codex, "exec", at("00:59:00"), at("00:59:10"), "500"),
        (516, codex, "wait", at("01:59:50"), at("01:59:55"), "100"),
        (517, codex, "exec", at("02:00:01"), at("02:00:05"), "200"),
    ];
    let calls = tool_calls
        .clone()
        .map(|(n, (stream, session), name, start, _, _)| {
            format!(
                "('{tenant}', {}, {start}, {start}, '{stream}', {session}, '{name}', 'builtin', \
                 'unknown')",
                id(n)
            )
        });
    let ends = tool_calls.map(|(n, (stream, session), _, _, end, bytes)| {
        format!(
            "('{tenant}', {}, {end}, '{stream}', {session}, {end}, 'ok', {bytes})",
            id(n)
        )
    });
    [
        format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, start_time, stream, session_id, \
             name, kind, status) VALUES {}",
            calls.join(", ")
        ),
        format!(
            "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, \
             end_time, status, result_size_bytes) VALUES {}",
            ends.join(", ")
        ),
    ]
}

#[test]
#[ignore = "needs the services"]
fn context_counts_the_tokens_each_result_added_to_the_next_model_call() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    for insert in context_fixture(tenant) {
        ch.run(&insert, &[]);
    }
    // A Claude Code call only OTel saw: with no transcript row, it stays outside the chain.
    ch.run(
        &format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
             requested_model) VALUES ('{tenant}', {}, {}, 'claude-code.otel', {}, '{MODEL}')",
            id(410),
            at("00:00:45"),
            context_sessions()[0].1,
        ),
        &[],
    );
    ch.store_call_lines(tenant);
    ch.store_session_steps(tenant);

    // Each stored model call's prompt_growth_tokens, has_shrunk and is_compaction_request: a first call; a
    // chained call; a call whose prompt shrank since the chained call before it, past the
    // compaction's own request; that request, which only OTel records, and Codex's, which its
    // compaction's row names, both outside the chain; and the call only OTel saw.
    let chained = ch.run(
        &format!(
            "SELECT lower(hex(event_id)), prompt_growth_tokens, has_shrunk, is_compaction_request \
             FROM core_session_step WHERE tenant_id = {{tenant_id:UUID}} \
                AND event_id IN ({}) ORDER BY event_id FORMAT TSV",
            [401, 402, 405, 406, 410, 506].map(id).join(", ")
        ),
        &[("tenant_id", tenant.to_string())],
    );
    assert_eq!(
        chained.lines().collect::<Vec<_>>(),
        [
            (401, "\\N\tfalse\tfalse"),
            (402, "400\tfalse\tfalse"),
            (405, "-1160\ttrue\tfalse"),
            (406, "\\N\t\\N\ttrue"),
            (410, "\\N\t\\N\tfalse"),
            (506, "\\N\t\\N\ttrue"),
        ]
        .map(|(call, facts)| format!("{call:032x}\t{facts}"))
    );

    // context_tokens, measured_call_count. In the Claude Code session, the gap from before the
    // range grew 400 tokens, which its two results share 300 to 100, so the in-range one adds
    // 100. The next gap's 400 splits 300 to 100 by size; the one after grew 80 (written to the
    // 1-hour cache) over the 20 output tokens only the end fact reports, all for the result with
    // a size. The prompt that shrank and the result no call read add nothing. The Codex session's
    // calls fall between the Claude Code session's, its second at the same time as one of them,
    // and count only against its own: the result its first call read has no call before it to
    // measure from, its second call grew 200 over the first's prompt and output, and its third
    // didn't grow, a measured 0. The gap across a change of model has no measure: the two models
    // count the same context in different tokens. A compaction's own request isn't in the chain,
    // whether its row names it (Codex) or only OTel records it (Claude Code), so the result
    // before it is read first by the call after the compaction, whose prompt shrank.
    // The last in-range result's next call comes after the range and still counts: the gap grew
    // 100, which it shares 100 to 200 with a result after the range, a third of a token included.
    assert_eq!(
        run(
            &ch,
            tenant,
            &metric_def("tools.context"),
            &group_by(&["tool"], &[])
        ),
        [
            row(&[Some("Bash")], 1, &[Some(0.0), Some(0.0)]),
            row(&[Some("Grep")], 1, &[Some(100.0), Some(1.0)]),
            row(&[Some("Read")], 5, &[Some(480.0), Some(3.0)]),
            row(&[Some("exec")], 5, &[Some(200.0), Some(2.0)]),
            row(&[Some("wait")], 1, &[Some(100.0 / 3.0), Some(1.0)]),
        ]
    );
}

/// Two Claude Code tool calls in session 600 between its model calls at 00:30:00 and 00:30:30,
/// whose prompt grew 400 tokens, 300 over the first call's 100 output tokens, which only its end
/// fact reports, from the subagent's session, 700: a `Read` that ended twice, failed after 3 s
/// with 100 bytes and then succeeded after 15 s with 300, and an `Agent` whose end sits in session
/// 700 too. A Codex `exec` in session 800 at 00:10, whose model call before it ran at 22:00 the
/// day before the range, and whose next one grew 300 tokens.
fn stored_facts_fixture(tenant: TenantId) -> [String; 4] {
    let (claude, subagent, codex) = (id(600), id(700), id(800));
    [
        format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, stream, session_id, \
             requested_model, served_model, input_uncached) VALUES \
             ('{tenant}', {}, {a}, {a}, 'claude-code.transcript', {claude}, NULL, '{MODEL}', 1000), \
             ('{tenant}', {}, {b}, {b}, 'claude-code.transcript', {claude}, NULL, '{MODEL}', 1400), \
             ('{tenant}', {}, {c}, {c}, 'codex.rollout', {codex}, '{MODEL}', NULL, 1000), \
             ('{tenant}', {}, {d}, {d}, 'codex.rollout', {codex}, '{MODEL}', NULL, 1300)",
            id(601),
            id(602),
            id(801),
            id(802),
            a = t(30, 0),
            b = t(30, 30),
            c = "'2025-12-31 22:00:00'",
            d = t(20, 0),
        ),
        format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, start_time, stream, session_id, \
             name, kind, status) VALUES \
             ('{tenant}', {}, {a}, {a}, 'claude-code.transcript', {claude}, 'Read', 'builtin', \
              'unknown'), \
             ('{tenant}', {}, {b}, {b}, 'claude-code.transcript', {claude}, 'Agent', 'subagent', \
              'unknown'), \
             ('{tenant}', {}, {c}, {c}, 'codex.rollout', {codex}, 'exec', 'builtin', 'unknown')",
            id(611),
            id(612),
            id(811),
            a = t(30, 5),
            b = t(30, 10),
            c = t(10, 0),
        ),
        format!(
            "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, \
             end_time, status, result_size_bytes) VALUES \
             ('{tenant}', {}, {a}, 'claude-code.transcript', {claude}, {a}, 'error', 100), \
             ('{tenant}', {}, {b}, 'claude-code.transcript', {claude}, {b}, 'ok', 300), \
             ('{tenant}', {}, {c}, 'claude-code.transcript', {subagent}, {c}, 'ok', 100), \
             ('{tenant}', {}, {d}, 'codex.rollout', {codex}, {d}, 'ok', 100)",
            id(611),
            id(611),
            id(612),
            id(811),
            a = t(30, 8),
            b = t(30, 20),
            c = t(30, 25),
            d = t(10, 5),
        ),
        format!(
            "INSERT INTO core_claude_code_llm_call_end (tenant_id, event_id, ts, stream, \
             session_id, output) VALUES ('{tenant}', {}, {}, 'claude-code.transcript', \
             {subagent}, 100)",
            id(601),
            t(30, 1),
        ),
    ]
}

/// Writes `tenant`'s [`stored_facts_fixture`] and stores its sessions' steps.
fn write_stored_facts_fixture(ch: &ClickHouse, tenant: TenantId) {
    for insert in stored_facts_fixture(tenant) {
        ch.run(&insert, &[]);
    }
    ch.store_session_steps(tenant);
}

// A call's end, status and result size are its latest end fact's, by `end_time`, wherever the end
// sits.
#[test]
#[ignore = "needs the services"]
fn a_call_with_two_ends_takes_its_latest_ends_status_duration_and_size() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_stored_facts_fixture(&ch, tenant);

    // call_count, failure_count, failure_rate, denied_count, p50, p95, p99, execution p50, p95
    // and p99, result p95, permission p50 and p95, duration total.
    let ran = |duration_ms: f64, bytes: f64| {
        [
            Some(1.0),
            Some(0.0),
            Some(0.0),
            Some(0.0),
            Some(duration_ms),
            Some(duration_ms),
            Some(duration_ms),
            None,
            None,
            None,
            Some(bytes),
            None,
            None,
            Some(duration_ms),
        ]
    };
    assert_eq!(
        run(
            &ch,
            tenant,
            &metric_def("tools.calls"),
            &group_by(&["tool", "status"], &[])
        ),
        [
            row(&[Some("Agent"), Some("ok")], 1, &ran(15000.0, 100.0)),
            row(&[Some("Read"), Some("ok")], 1, &ran(15000.0, 300.0)),
            row(&[Some("exec"), Some("ok")], 1, &ran(5000.0, 100.0)),
        ]
    );
}

// A call's execution time is its Codex item's duration over its OTel facet's, and two OTel rows
// under one call's event id count its duration once.
#[test]
#[ignore = "needs the services"]
fn execution_time_takes_the_items_duration_over_the_otel_facets() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let (codex, item_and_otel, otel_twice) = (id(900), id(901), id(902));
    for insert in [
        format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, start_time, stream, session_id, \
             name, kind, category, status) VALUES \
             ('{tenant}', {item_and_otel}, {at}, {at}, 'codex.rollout', {codex}, 'exec_command', \
              'builtin', 'shell', 'unknown'), \
             ('{tenant}', {otel_twice}, {at}, {at}, 'codex.rollout', {codex}, 'shell', \
              'builtin', 'shell', 'unknown')",
            at = t(10, 0),
        ),
        format!(
            "INSERT INTO core_codex_tool_call_item (tenant_id, event_id, ts, stream, session_id, \
             end_time, status, duration_ms) VALUES \
             ('{tenant}', {item_and_otel}, {at}, 'codex.rollout', {codex}, {at}, 'ok', 2500)",
            at = t(10, 3),
        ),
        format!(
            "INSERT INTO core_tool_call_otel (tenant_id, event_id, ts, stream, session_id, \
             normalizer_version, duration_ms) VALUES \
             ('{tenant}', {item_and_otel}, {at}, 'codex.otel', {codex}, 1, 1800), \
             ('{tenant}', {otel_twice}, {at}, 'codex.otel', {codex}, 1, 700), \
             ('{tenant}', {otel_twice}, {at}, 'codex.otel', {codex}, 2, 700)",
            at = t(10, 3),
        ),
    ] {
        ch.run(&insert, &[]);
    }
    ch.store_session_steps(tenant);

    // Execution p50, p95 and p99.
    let execution: Vec<_> = run(
        &ch,
        tenant,
        &metric_def("tools.calls"),
        &group_by(&["tool"], &[]),
    )
    .into_iter()
    .map(|row| (row.dimensions, row.values[7..10].to_vec()))
    .collect();
    let tool = |name: &str| -> Box<[Option<String>]> { [Some(name.to_owned())].into() };
    assert_eq!(
        execution,
        [
            (tool("exec_command"), vec![Some(2500.0); 3]),
            (tool("shell"), vec![Some(700.0); 3]),
        ]
    );
}

// A result is measured against its own call's session's chain, wherever its end and its readers'
// end facts sit, and however long before the range the model call before it ran.
#[test]
#[ignore = "needs the services"]
fn a_result_is_measured_in_its_calls_session_over_the_whole_chain() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_stored_facts_fixture(&ch, tenant);

    // context_tokens, measured_call_count. The 300 tokens split 225 to 75 by the results' sizes.
    assert_eq!(
        run(
            &ch,
            tenant,
            &metric_def("tools.context"),
            &group_by(&["tool"], &[])
        ),
        [
            row(&[Some("Agent")], 1, &[Some(75.0), Some(1.0)]),
            row(&[Some("Read")], 1, &[Some(225.0), Some(1.0)]),
            row(&[Some("exec")], 1, &[Some(300.0), Some(1.0)]),
        ]
    );
}

// An inner Codex command's size, which its item row holds, shows on its step but takes no share of
// context: its output went to its cell, whose own result the model read.
#[test]
#[ignore = "needs the services"]
fn an_inner_commands_item_size_is_stored_but_takes_no_context() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let (codex, inner) = (id(800), id(812));
    for insert in stored_facts_fixture(tenant) {
        ch.run(&insert, &[]);
    }
    let (a, b) = (t(10, 1), t(10, 3));
    for insert in [
        format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, start_time, stream, session_id, \
             name, kind, status) VALUES ('{tenant}', {inner}, {a}, {a}, 'codex.rollout', {codex}, \
             'exec_command', 'builtin', 'ok')"
        ),
        format!(
            "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, \
             end_time, status) VALUES ('{tenant}', {inner}, {b}, 'codex.rollout', {codex}, {b}, \
             'ok')"
        ),
        format!(
            "INSERT INTO core_codex_tool_call_item (tenant_id, event_id, ts, stream, session_id, \
             end_time, result_size_bytes) VALUES ('{tenant}', {inner}, {b}, 'codex.rollout', \
             {codex}, {b}, 5000)"
        ),
    ] {
        ch.run(&insert, &[]);
    }
    ch.store_session_steps(tenant);

    let stored = ch.run(
        &format!(
            "SELECT result_size_bytes, context_tokens FROM core_session_step \
             WHERE tenant_id = {{tenant_id:UUID}} AND event_id = {inner} FORMAT TSV"
        ),
        &[("tenant_id", tenant.to_string())],
    );
    assert_eq!(stored.trim(), "5000\t\\N");
    // context_tokens, measured_call_count: the cell keeps all 300 tokens.
    assert_eq!(
        run(
            &ch,
            tenant,
            &metric_def("tools.context"),
            &group_by(&["tool"], &[])
        ),
        [
            row(&[Some("Agent")], 1, &[Some(75.0), Some(1.0)]),
            row(&[Some("Read")], 1, &[Some(225.0), Some(1.0)]),
            row(&[Some("exec")], 1, &[Some(300.0), Some(1.0)]),
            row(&[Some("exec_command")], 1, &[Some(0.0), Some(0.0)]),
        ]
    );
}

const SHELL_STAGES: &str =
    "[('git', 'status'), ('git', 'diff'), ('rg', NULL), ('rg', NULL), (NULL, NULL)]";
const SHARED_COSTS: &str = "[('included', 1000.), ('metered', NULL)]";

/// Stored shell facts with overlapping programs, equal measures on distinct calls, an inner
/// Codex command whose parent alone has context, and superseded/empty/foreign batches.
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse typed query parameters, not Rust format arguments"
)]
fn write_shell_context_steps(ch: &ClickHouse, tenant: TenantId) {
    let other = ch.new_tenant();
    for (owner, session, generation, event, tokens, costs, stages) in [
        (
            tenant,
            750,
            1,
            1,
            "999",
            "[('included', 99999.)]",
            SHELL_STAGES,
        ),
        (tenant, 750, 2, 1, "120", SHARED_COSTS, SHELL_STAGES),
        (
            tenant,
            750,
            2,
            2,
            "120",
            "[('included', 1000.)]",
            "[('git', 'status')]",
        ),
        (
            tenant,
            750,
            2,
            3,
            "0",
            "[('unknown', 0.)]",
            "[('rg', NULL)]",
        ),
        (tenant, 750, 2, 4, "NULL", "[]", "[('git', 'status')]"),
        (tenant, 750, 2, 5, "10", "[]", "[('rg', NULL)]"),
        (tenant, 750, 2, 6, "NULL", "[]", "[]"),
        (tenant, 750, 2, 7, "500", "[('included', 5000.)]", "[]"),
        (
            tenant,
            750,
            2,
            8,
            "999",
            "[('included', 99999.)]",
            "[('git', 'status')]",
        ),
        (
            tenant,
            751,
            1,
            100,
            "888",
            "[('included', 88888.)]",
            "[('rg', NULL)]",
        ),
        (
            other,
            750,
            3,
            200,
            "777",
            "[('included', 77777.)]",
            "[('rg', NULL)]",
        ),
    ] {
        let (stream, tool) = match event {
            3 | 4 => ("codex.rollout", "exec_command"),
            7 => ("codex.rollout", "exec"),
            _ => ("claude-code.transcript", "Bash"),
        };
        let parse = match event {
            1 => "recovered",
            6 => "fatal",
            7 => "",
            _ => "clean",
        };
        ch.run(
            "INSERT INTO core_session_step (tenant_id, session_id, linker_version, generation, \
             event_id, ts, stream, kind, parent_id, start, status, name, shell_stages, \
             shell_parse_status, context_tokens, context_costs) VALUES ({tenant:UUID}, \
             unhex({session:String}), 3, {generation:UInt64}, unhex({event:String}), \
             {ts:DateTime64(9, 'UTC')}, {stream:String}, 'tool_call', \
             CAST(nullIf(unhex({parent:String}), ''), 'Nullable(FixedString(16))'), \
             {ts:DateTime64(9, 'UTC')}, 'ok', {tool:String}, \
             {stages:Array(Tuple(Nullable(String), Nullable(String)))}, nullIf({parse:String}, ''), \
             toFloat64OrNull({tokens:String}), {costs:Array(Tuple(String, Nullable(Float64)))})",
            &[
                ("tenant", owner.to_string()),
                ("session", format!("{session:032x}")),
                ("generation", generation.to_string()),
                ("event", format!("{event:032x}")),
                ("ts", if event == 8 { "2026-01-01 02:00:00" } else { "2026-01-01 00:10:00" }.to_owned()),
                ("stream", stream.to_owned()),
                ("parent", if event == 4 { format!("{:032x}", 7) } else { String::new() }),
                ("tool", tool.to_owned()),
                ("stages", stages.to_owned()),
                ("parse", parse.to_owned()),
                ("tokens", tokens.to_owned()),
                ("costs", costs.to_owned()),
            ],
        );
    }
    mark_shell_context_batches(ch, tenant, other);
}

/// Publish the fixture's live, empty and foreign batches without a newer step for the empty one.
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse typed query parameters, not Rust format arguments"
)]
fn mark_shell_context_batches(ch: &ClickHouse, tenant: TenantId, other: TenantId) {
    for (owner, session, generation) in [(tenant, 750, 2), (tenant, 751, 2), (other, 750, 3)] {
        ch.run(
            "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, kind) \
             VALUES ({tenant:UUID}, 'core.session_steps', 3, unhex({session:String}), \
             {generation:UInt64}, 'batch')",
            &[
                ("tenant", owner.to_string()),
                ("session", format!("{session:032x}")),
                ("generation", generation.to_string()),
            ],
        );
    }
}

#[test]
#[ignore = "needs the services"]
fn shell_context_deduplicates_calls_after_grouping_and_filtering_parsed_programs() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_shell_context_steps(&ch, tenant);
    let context = metric_def("tools.shell_context");
    assert!(context.values.iter().all(|value| !value.is_additive));
    // Samples count distinct identities; measured coverage excludes unmeasured calls, unlike samples.
    assert_eq!(
        run(&ch, tenant, &context, &group_by(&["program"], &[])),
        [
            row(&[Some("git")], 3, &[Some(240.0), Some(2.0)]),
            row(&[Some("rg")], 3, &[Some(130.0), Some(3.0)]),
            row(&[None], 2, &[Some(120.0), Some(1.0)]),
        ]
    );
    assert_eq!(
        run(&ch, tenant, &context, &group_by(&[], &[])),
        [row(&[], 6, &[Some(250.0), Some(4.0)])]
    );
    assert_eq!(
        run(&ch, tenant, &context, &group_by(&[], &[("program", "git")])),
        [row(&[], 3, &[Some(240.0), Some(2.0)])]
    );
    assert_eq!(
        run(
            &ch,
            tenant,
            &context,
            &group_by(&["program", "subcommand"], &[("tool", "Bash")])
        ),
        [
            row(&[Some("git"), Some("diff")], 1, &[Some(120.0), Some(1.0)]),
            row(&[Some("git"), Some("status")], 2, &[Some(240.0), Some(2.0)]),
            row(&[Some("rg"), None], 2, &[Some(130.0), Some(2.0)]),
            row(&[None, None], 2, &[Some(120.0), Some(1.0)]),
        ]
    );
    assert_eq!(
        run(
            &ch,
            tenant,
            &metric_def("tools.shell_runs"),
            &group_by(&[], &[])
        ),
        [row(
            &[],
            6,
            &[Some(10.0), Some(6.0), Some(0.0), Some(0.0), None, None]
        )]
    );
}

#[test]
#[ignore = "needs the services"]
fn shell_context_cost_keeps_distinct_measured_unpriced_and_zero_calls_per_billing_kind() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_shell_context_steps(&ch, tenant);
    let cost = metric_def("tools.shell_context_cost");
    assert!(cost.values.iter().all(|value| !value.is_additive));
    assert_eq!(
        run(&ch, tenant, &cost, &group_by(&["billing_kind"], &[])),
        [
            row(
                &[Some("included")],
                2,
                &[Some(2000.0), Some(0.0), Some(2.0)]
            ),
            row(&[Some("metered")], 1, &[Some(0.0), Some(1.0), Some(1.0)]),
            row(&[Some("unknown")], 2, &[Some(0.0), Some(1.0), Some(2.0)]),
        ]
    );
    assert_eq!(
        run(
            &ch,
            tenant,
            &cost,
            &group_by(&["billing_kind"], &[("program", "git")])
        ),
        [
            row(
                &[Some("included")],
                2,
                &[Some(2000.0), Some(0.0), Some(2.0)]
            ),
            row(&[Some("metered")], 1, &[Some(0.0), Some(1.0), Some(1.0)]),
        ]
    );
    assert_eq!(
        run(
            &ch,
            tenant,
            &cost,
            &group_by(&["billing_kind"], &[("tool", "exec_command")])
        ),
        [row(
            &[Some("unknown")],
            1,
            &[Some(0.0), Some(0.0), Some(1.0)]
        )]
    );
    assert_eq!(
        run(
            &ch,
            tenant,
            &cost,
            &group_by(&["billing_kind"], &[("parse_status", "recovered")])
        ),
        [
            row(
                &[Some("included")],
                1,
                &[Some(1000.0), Some(0.0), Some(1.0)]
            ),
            row(&[Some("metered")], 1, &[Some(0.0), Some(1.0), Some(1.0)]),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse typed query parameters, not Rust format arguments"
)]
fn context_cost_keeps_measured_calls_whose_current_batch_has_no_prices() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let session = scry_schema::SessionId::from_bytes(750_u128.to_be_bytes());
    // An older batch's priced result must not fill a newer batch's missing price.
    for (generation, event, name, tokens, costs) in [
        (1, 7501, "Read", "100", "[('included', 999.)]"),
        (2, 7501, "Read", "100", "[]"),
        (2, 7502, "Zero", "0", "[]"),
        (2, 7503, "Unmeasured", "NULL", "[]"),
        (2, 7504, "Free", "10", "[('included', 0.)]"),
        (2, 7505, "Unpriced", "20", "[('metered', NULL)]"),
    ] {
        ch.run(
            "INSERT INTO core_session_step (tenant_id, session_id, linker_version, \
             generation, event_id, ts, stream, kind, start, name, context_tokens, \
             context_costs) VALUES ({tenant:UUID}, unhex({session:String}), 3, \
             {generation:UInt64}, unhex({event:String}), '2026-01-01 00:01:00', \
             'claude-code.transcript', 'tool_call', '2026-01-01 00:01:00', {name:String}, \
             toFloat64OrNull({tokens:String}), {costs:Array(Tuple(String, Nullable(Float64)))})",
            &[
                ("tenant", tenant.to_string()),
                ("session", session.to_string()),
                ("generation", generation.to_string()),
                ("event", format!("{event:032x}")),
                ("name", name.to_owned()),
                ("tokens", tokens.to_owned()),
                ("costs", costs.to_owned()),
            ],
        );
    }
    for generation in 1..=2 {
        ch.run(
            "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, \
             kind) VALUES ({tenant:UUID}, 'core.session_steps', 3, unhex({session:String}), \
             {generation:UInt64}, 'batch')",
            &[
                ("tenant", tenant.to_string()),
                ("session", session.to_string()),
                ("generation", generation.to_string()),
            ],
        );
    }

    assert_eq!(
        run(
            &ch,
            tenant,
            &metric_def("tools.context"),
            &group_by(&[], &[])
        ),
        [row(&[], 5, &[Some(130.0), Some(4.0)])]
    );
    assert_eq!(
        run(
            &ch,
            tenant,
            &metric_def("tools.context_cost"),
            &group_by(&["billing_kind", "tool"], &[]),
        ),
        [
            row(
                &[Some("included"), Some("Free")],
                1,
                &[Some(0.0), Some(0.0), Some(1.0)]
            ),
            row(
                &[Some("metered"), Some("Unpriced")],
                1,
                &[Some(0.0), Some(1.0), Some(1.0)]
            ),
            row(
                &[Some("unknown"), Some("Read")],
                1,
                &[Some(0.0), Some(1.0), Some(1.0)]
            ),
            row(
                &[Some("unknown"), Some("Zero")],
                1,
                &[Some(0.0), Some(1.0), Some(1.0)]
            ),
        ],
    );
}

#[test]
#[ignore = "needs the services"]
fn context_cost_prices_each_result_at_the_rates_of_the_calls_that_read_it() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    seed_prices(&ch);
    for insert in context_fixture(tenant) {
        ch.run(&insert, &[]);
    }
    ch.store_call_lines(tenant);
    ch.store_session_steps(tenant);

    // Nano-dollars per token: uncached input 3,000, cache reads 300, five-minute cache writes
    // 3,750 and one-hour cache writes 6,000. In the Claude Code session, the call at 00:05 reads
    // the in-range Read's 100 tokens as new context, its uncached input, at 3,000. The call at
    // 00:20 carries them at the rate of what it carried: its 900 cache reads and the 50 of its
    // 450 five-minute cache writes its growth of 400 didn't fill, 457,500 over 950 tokens. The
    // call at 00:40 carries them at 300, all its carried context cache reads, and the call at
    // 01:00, whose prompt shrank, no longer does. The 00:20 call's 400 new tokens, Read 300 and
    // Grep 100, pay its cache-write rate, 3,750, then 300 at 00:40; the 00:40 call's 80, the
    // second Read's, pay its one-hour cache-write rate, 6,000, alone. Every Codex result is read
    // by a call of a model with no price, so each is counted without a cost, a measured 0 too.
    let first_read = 100.0 * (3_000.0 + 457_500.0 / 950.0 + 300.0);
    assert_eq!(
        run(
            &ch,
            tenant,
            &metric_def("tools.context_cost"),
            &group_by(&["billing_kind", "tool"], &[])
        ),
        [
            row(
                &[Some("unknown"), Some("Grep")],
                1,
                &[Some(405_000.0), Some(0.0), Some(1.0)]
            ),
            row(
                &[Some("unknown"), Some("Read")],
                3,
                &[
                    Some(first_read + 1_215_000.0 + 480_000.0),
                    Some(0.0),
                    Some(3.0)
                ]
            ),
            row(
                &[Some("unknown"), Some("exec")],
                2,
                &[Some(0.0), Some(2.0), Some(2.0)]
            ),
            row(
                &[Some("unknown"), Some("wait")],
                1,
                &[Some(0.0), Some(1.0), Some(1.0)]
            ),
        ]
    );
}

/// The last model call of [`two_billing_kinds_fixture`]: its model, its uncached input tokens and
/// its cache reads.
#[derive(Clone, Copy)]
struct LastCall<'a> {
    model: &'a str,
    input_uncached: u32,
    cache_read: u32,
}

/// A Claude Code session whose one result, a `Read` of 100 bytes, calls of two billing kinds read.
/// On [`MODEL`]: a call of 1,000 uncached tokens with 500 output, then the result, then a call
/// that grows 100 tokens (1,000 cache reads and 600 five-minute cache writes) with 600 output, then
/// a call whose prompt grows by less than that output (1,600 cache reads and 100 five-minute
/// cache writes), as when a turn drops the reasoning its output counted. Last, the call
/// `last_call` gives, requested through Vertex AI, which bills per token.
fn two_billing_kinds_fixture(tenant: TenantId, last_call: LastCall<'_>) -> [String; 3] {
    let (stream, session) = ("claude-code.transcript", id(600));
    let LastCall {
        model: last_model,
        input_uncached: last_uncached,
        cache_read: last_read,
    } = last_call;
    // (id, ts, model, whether it was requested through Vertex AI, input_uncached, cache_read,
    // cache_write_5m, output)
    let model_calls = [
        (601, at("00:10:00"), MODEL, false, 1000, 0, 0, 500),
        (602, at("00:10:10"), MODEL, false, 0, 1000, 600, 600),
        (603, at("00:10:20"), MODEL, false, 0, 1600, 100, 0),
        (
            604,
            at("00:10:30"),
            last_model,
            true,
            last_uncached,
            last_read,
            0,
            0,
        ),
    ]
    .map(
        |(n, ts, model, is_vertex, uncached, read, write_5m, output)| {
            let requested = if is_vertex {
                format!("'{model}@20260101'")
            } else {
                "NULL".to_owned()
            };
            format!(
                "('{tenant}', {}, {ts}, {ts}, '{stream}', {session}, {requested}, '{model}', \
                 {uncached}, {read}, {write_5m}, {output})",
                id(n)
            )
        },
    );
    let (start, end) = (at("00:10:01"), at("00:10:02"));
    [
        format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, stream, session_id, \
             requested_model, served_model, input_uncached, cache_read, cache_write_5m, output) \
             VALUES {}",
            model_calls.join(", ")
        ),
        format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, start_time, stream, session_id, \
             name, kind, status) VALUES ('{tenant}', {}, {start}, {start}, '{stream}', {session}, \
             'Read', 'builtin', 'unknown')",
            id(611)
        ),
        format!(
            "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, \
             end_time, status, result_size_bytes) VALUES ('{tenant}', {}, {end}, '{stream}', \
             {session}, {end}, 'ok', 100)",
            id(611)
        ),
    ]
}

#[test]
#[ignore = "needs the services"]
fn context_cost_reads_a_result_through_a_smaller_growth_and_splits_it_by_billing_kind() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    seed_prices(&ch);
    for insert in two_billing_kinds_fixture(
        tenant,
        LastCall {
            model: OTHER_MODEL,
            input_uncached: 1900,
            cache_read: 0,
        },
    ) {
        ch.run(&insert, &[]);
    }
    ch.store_call_lines(tenant);
    ch.store_session_steps(tenant);

    // The result's 100 tokens pay the next call's five-minute cache-write rate, 3,750
    // nano-dollars a token. The call after it grew 500 tokens less than the output before it, but
    // its prompt didn't shrink, so it still carries them, at the rate of its 1,600 cache reads
    // and 100 cache writes it didn't grow: 855,000 over 1,700 tokens. The last call bills per
    // token on a model with no price, so the result has a record of that billing kind with no cost,
    // and only that record counts the call as unpriced.
    assert_eq!(
        run(
            &ch,
            tenant,
            &metric_def("tools.context_cost"),
            &group_by(&["billing_kind", "tool"], &[])
        ),
        [
            row(
                &[Some("metered"), Some("Read")],
                1,
                &[Some(0.0), Some(1.0), Some(1.0)]
            ),
            row(
                &[Some("unknown"), Some("Read")],
                1,
                &[
                    Some(100.0 * (855_000.0 / 1_700.0 + 3_750.0)),
                    Some(0.0),
                    Some(1.0)
                ]
            ),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn context_cost_carries_a_result_across_a_change_of_model_at_the_new_models_rates() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    seed_prices(&ch);
    for insert in two_billing_kinds_fixture(
        tenant,
        LastCall {
            model: SWITCH_MODEL,
            input_uncached: 300,
            cache_read: 1600,
        },
    ) {
        ch.run(&insert, &[]);
    }
    ch.store_call_lines(tenant);
    ch.store_session_steps(tenant);

    // The calls on the first model cost the result what they cost it in
    // `context_cost_reads_a_result_through_a_smaller_growth_and_splits_it_by_billing_kind`. The
    // last call's prompt of 1,900 tokens is larger than the 1,700 before it, but another model's
    // tokenizer counts them, so it has no growth and carries all of them at its model's rates:
    // 1,600 cache reads at 100 nano-dollars and 300 uncached at 1,000, 460,000 over 1,900 tokens.
    assert_eq!(
        run(
            &ch,
            tenant,
            &metric_def("tools.context_cost"),
            &group_by(&["billing_kind", "tool"], &[])
        ),
        [
            row(
                &[Some("metered"), Some("Read")],
                1,
                &[Some(100.0 * (460_000.0 / 1_900.0)), Some(0.0), Some(1.0)]
            ),
            row(
                &[Some("unknown"), Some("Read")],
                1,
                &[
                    Some(100.0 * (855_000.0 / 1_700.0 + 3_750.0)),
                    Some(0.0),
                    Some(1.0)
                ]
            ),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn context_cost_ends_a_result_at_a_smaller_prompt_on_another_model() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    seed_prices(&ch);
    for insert in two_billing_kinds_fixture(
        tenant,
        LastCall {
            model: OTHER_MODEL,
            input_uncached: 1600,
            cache_read: 0,
        },
    ) {
        ch.run(&insert, &[]);
    }
    ch.store_call_lines(tenant);
    ch.store_session_steps(tenant);

    // The last call's 1,600 tokens on another model are fewer than the 1,700 before it, which
    // a compaction followed by a model switch would give too, so the result's context ends there:
    // it keeps only the costs of the calls before it, and no record of the last call's billing
    // kind.
    assert_eq!(
        run(
            &ch,
            tenant,
            &metric_def("tools.context_cost"),
            &group_by(&["billing_kind", "tool"], &[])
        ),
        [row(
            &[Some("unknown"), Some("Read")],
            1,
            &[
                Some(100.0 * (855_000.0 / 1_700.0 + 3_750.0)),
                Some(0.0),
                Some(1.0)
            ]
        )]
    );
}

#[test]
#[ignore = "needs the services"]
fn every_metric_keeps_the_registry_contract() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    // With prices in force, so the cost metrics add up costs that aren't all 0.
    seed_prices(&ch);
    write_contract_fixture(&ch, tenant);
    let defs: Vec<_> = scry_feature_tools::metrics().collect();
    for def in &defs {
        assert_column_types(&ch, def);
        assert_additive(&ch, def, tenant, range());
    }
    let metrics: Vec<_> = defs
        .iter()
        .map(|def| MetricFixture {
            def,
            write: write_contract_fixture,
        })
        .collect();
    assert_metrics_read_only_their_tenant(&[core_migrations()], range(), &metrics);
}

/// Call facts, measured context chains and overlapping stored shell results for every metric.
fn write_contract_fixture(ch: &ClickHouse, tenant: TenantId) {
    write_fixture(ch, tenant);
    for insert in context_fixture(tenant) {
        ch.run(&insert, &[]);
    }
    ch.store_call_lines(tenant);
    ch.store_session_steps(tenant);
    write_shell_context_steps(ch, tenant);
}

/// The tool calls' stored steps in range, of the newest batch of their sessions.
const CALL_READS: [(&str, Bound); 1] = [("core_session_step", Bound::Range)];

/// [`CALL_READS`], and the calls' Codex item and OTel facets, for their run time, by the sessions
/// of the calls in range.
const TIMED_CALL_READS: [(&str, Bound); 3] = [
    ("core_session_step", Bound::Range),
    ("core_codex_tool_call_item", Bound::Key("session_id")),
    ("core_tool_call_otel", Bound::Key("session_id")),
];

/// Core's `llm_usage_lines` view reads the stored call lines in range, and this metric reads the
/// calls' attribution facets by the calls in range, whose set's own reads a plan doesn't show,
/// and the calls' rows in range.
const PRICED_READS: &[(&str, Bound)] = &[
    ("core_llm_call_line", Bound::Range),
    ("core_llm_call", Bound::Range),
    ("core_llm_call_otel", Bound::Key("event_id")),
];

#[test]
#[ignore = "needs the services"]
fn every_metric_limits_its_reads() {
    let cases: [(&str, Pushdown); 10] = [
        (
            "tools.calls",
            Pushdown {
                reads: &TIMED_CALL_READS,
                tenant_only: &[],
                filter: None,
            },
        ),
        (
            "tools.shell_runs",
            Pushdown {
                reads: &CALL_READS,
                tenant_only: &[],
                filter: None,
            },
        ),
        (
            "tools.waits",
            Pushdown {
                // The waits' stored steps in range, then their sessions' tool-call steps.
                reads: &[
                    ("core_session_step", Bound::Range),
                    ("core_session_step", Bound::Key("session_id")),
                ],
                tenant_only: &[],
                filter: None,
            },
        ),
        (
            "tools.hook_runs",
            Pushdown {
                reads: &[("core_hook_run", Bound::Range)],
                tenant_only: &[],
                filter: None,
            },
        ),
        (
            "tools.hook_events",
            Pushdown {
                reads: &[("core_claude_code_hook_event_run", Bound::Range)],
                tenant_only: &[],
                filter: None,
            },
        ),
        (
            "tools.attributed_cost",
            Pushdown {
                reads: PRICED_READS,
                tenant_only: &[],
                filter: None,
            },
        ),
        (
            "tools.context",
            Pushdown {
                reads: &CALL_READS,
                tenant_only: &[],
                filter: None,
            },
        ),
        (
            "tools.context_cost",
            Pushdown {
                // Each call's stored step holds its priced cost.
                reads: &CALL_READS,
                tenant_only: &[],
                filter: None,
            },
        ),
        (
            "tools.shell_context",
            Pushdown {
                reads: &CALL_READS,
                tenant_only: &[],
                filter: None,
            },
        ),
        (
            "tools.shell_context_cost",
            Pushdown {
                reads: &CALL_READS,
                tenant_only: &[],
                filter: None,
            },
        ),
    ];
    let pushdowns: Vec<_> = cases
        .iter()
        .map(|(id, pushdown)| (metric_def(id), pushdown))
        .collect();
    let metrics: Vec<_> = pushdowns
        .iter()
        .map(|(def, pushdown)| MetricPushdown {
            def,
            write: write_contract_fixture,
            pushdown,
            read_count: ReadCount::PerEntry,
        })
        .collect();
    assert_filters_reach_the_reads(&[core_migrations()], &metrics);
}

// Core's `tool_slow_thresholds` copies `tools.calls`' duration rule over its window, since a view
// can't widen the range of the records it reads: a day's threshold is the p95 `tools.calls`
// answers over the 7 UTC days before it.
#[test]
#[ignore = "needs the services"]
fn the_slow_threshold_of_a_tool_is_its_calls_p95_over_the_week_before() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    // 28 `Bash` calls on 2026-01-05, ended by their latest end fact, else their row (an end fact
    // wins over a row's end), or ending before they start, so untimed; 20 Codex `exec_command`
    // calls ended on their rows. Each call an end fact times ended once before, at 50 ms.
    let mut calls = Vec::new();
    let mut ends = Vec::new();
    for k in 0..48_u32 {
        let start = format!("2026-01-05 0{}:{:02}:00", k / 60, k % 60);
        let end = |ms: u32| format!("toDateTime64('{start}', 3) + toIntervalMillisecond({ms})");
        let ms = (k + 1) * 100;
        let (stream, name, row_end, fact_ends) = match (k < 28, k % 4) {
            (true, 0) => (
                "claude-code.transcript",
                "Bash",
                "NULL".to_owned(),
                vec![end(50), end(ms)],
            ),
            (true, 1) => ("claude-code.transcript", "Bash", end(ms), Vec::new()),
            (true, 2) => (
                "claude-code.transcript",
                "Bash",
                end(999_000),
                vec![end(50), end(ms)],
            ),
            (true, _) => (
                "claude-code.transcript",
                "Bash",
                "NULL".to_owned(),
                vec![format!("toDateTime64('{start}', 3) - toIntervalSecond(1)")],
            ),
            (false, _) => ("codex.rollout", "exec_command", end(ms), Vec::new()),
        };
        calls.push(format!(
            "('{tenant}', {}, '{start}', '{stream}', {}, '{name}', 'builtin', '{start}', {row_end})",
            id(3000 + k),
            id(3)
        ));
        for fact_end in fact_ends {
            ends.push(format!(
                "('{tenant}', {}, '{start}', '{stream}', {}, {fact_end}, 'ok')",
                id(3000 + k),
                id(3)
            ));
        }
    }
    ch.run(
        &format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, name, kind, \
             start_time, end_time) VALUES {}",
            calls.join(", ")
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, end_time, \
             status) VALUES {}",
            ends.join(", ")
        ),
        &[],
    );
    ch.store_session_steps(tenant);
    ch.store_slow_thresholds(tenant);

    let day = TimeRange::new(
        instant("2026-01-06T00:00:00Z"),
        instant("2026-01-07T00:00:00Z"),
    )
    .expect("a valid range");
    let thresholds = ch.reading(tenant).fetch(&CompiledQuery::<()>::over(
        day,
        "SELECT harness, tool, p95_ms FROM tool_slow_thresholds ORDER BY ALL",
        Vec::new(),
    ));
    let week =
        TimeRange::new(day.start() - TimeDelta::days(7), day.start()).expect("a valid range");
    let calls = metric_def("tools.calls");
    let p95 = calls
        .values
        .iter()
        .position(|value| value.name.as_str() == "duration_ms_p95")
        .expect("tools.calls has a p95");
    let query = MetricQuery {
        group_by: Some(Box::new([column("harness"), column("tool")])),
        ..metric_query(week, None, &[])
    };
    let answered: Vec<String> = run(&ch, tenant, &calls, &query)
        .iter()
        .map(|row| {
            let [Some(harness), Some(tool)] = &row.dimensions[..] else {
                panic!("a harness and a tool: {row:?}");
            };
            let p95 = row.values[p95].expect("timed calls");
            format!("{harness}\t{tool}\t{p95}")
        })
        .collect();
    assert_eq!(thresholds.len(), 2, "both tools have 20 timed calls");
    assert_eq!(thresholds, answered);
}
