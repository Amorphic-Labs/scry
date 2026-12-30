//! Tests of the pipeline-health metrics against ClickHouse
//! (`just test-int scry-feature-pipeline-health`). Each test makes random tenants.

use chrono::{DateTime, Utc};
use scry_query::test_util::{column, metric_query};
use scry_query::{CompiledQuery, MetricDef, MetricQuery, MetricRow, TimeRange, unlinked_rows_sql};
use scry_schema::TenantId;
use scry_store::core_migrations;
use scry_store::test_util::{
    Bound, DedicatedDatabase, Filter, HttpClickHouse as ClickHouse, MetricFixture, MetricPushdown,
    Pushdown, ReadCount, assert_additive, assert_column_types, assert_filters_reach_the_reads,
    assert_metrics_read_only_their_tenant, id_literal as id, random,
};

/// `text`, an RFC 3339 time.
fn at(text: &str) -> DateTime<Utc> {
    text.parse().expect("an RFC 3339 time")
}

/// The range the fixture's counts fall in, but for two just outside it.
fn range() -> TimeRange {
    TimeRange::new(at("2026-01-01T00:00:00Z"), at("2026-01-01T02:00:00Z")).expect("a valid range")
}

/// The range counts [`write_counts`] writes: (`event_id`, `ts`, then `stream`, `record_kind`,
/// `mapped_count`, `duplicate_count`, `skipped_count_by_rule`, `unmapped_count`,
/// `malformed_count` and `flagged_count_by_flag` as SQL).
const COUNTS: [(u32, &str, &str); 13] = [
    // Four tool results, two flagged, then two more, both flagged, an hour later.
    (
        1,
        "2026-01-01 00:10:00",
        "'claude-code.otel', 'tool_result', 3, 1, {}, 0, 0, {'redacted_tool_details': 2}",
    ),
    (
        2,
        "2026-01-01 01:30:00",
        "'claude-code.otel', 'tool_result', 2, 0, {}, 0, 0, {'redacted_tool_details': 2}",
    ),
    // A malformed tool result is one the harness sent too: one flagged beside two that are not,
    // then one flagged alone.
    (
        3,
        "2026-01-01 00:40:00",
        "'claude-code.otel', 'tool_result', 2, 0, {}, 0, 1, {'redacted_tool_details': 1}",
    ),
    (
        4,
        "2026-01-01 00:50:00",
        "'claude-code.otel', 'tool_result', 0, 0, {}, 0, 1, {'redacted_tool_details': 1}",
    ),
    // Five Claude Code prompts, one flagged, and three Codex prompts, all flagged.
    (
        5,
        "2026-01-01 00:10:00",
        "'claude-code.otel', 'user_prompt', 0, 0, {'transcript_copy': 4}, 1, 0, \
         {'redacted_prompts': 1}",
    ),
    (
        6,
        "2026-01-01 00:20:00",
        "'codex.otel', 'codex.user_prompt', 0, 0, {'copy': 3}, 0, 0, {'redacted_prompts': 3}",
    ),
    // Four requests and one body, then one request and three bodies an hour later.
    (
        7,
        "2026-01-01 00:10:00",
        "'claude-code.otel', 'api_request', 4, 0, {}, 0, 0, {}",
    ),
    (
        8,
        "2026-01-01 00:10:00",
        "'claude-code.otel', 'api_request_body', 0, 0, {'transcript_copy': 1}, 0, 0, {}",
    ),
    (
        9,
        "2026-01-01 01:30:00",
        "'claude-code.otel', 'api_request', 1, 0, {}, 0, 0, {}",
    ),
    (
        10,
        "2026-01-01 01:30:00",
        "'claude-code.otel', 'api_request_body', 0, 0, {'transcript_copy': 3}, 0, 0, {}",
    ),
    // Codex has neither setting, so its tool results count nowhere.
    (
        11,
        "2026-01-01 00:30:00",
        "'codex.otel', 'codex.tool_result', 2, 0, {}, 0, 0, {}",
    ),
    // Outside the half-open range: at `to`, and just before `from`.
    (
        12,
        "2026-01-01 02:00:00",
        "'claude-code.otel', 'tool_result', 5, 0, {}, 0, 0, {'redacted_tool_details': 5}",
    ),
    (
        13,
        "2025-12-31 23:59:59.999999999",
        "'claude-code.otel', 'api_request', 5, 0, {}, 0, 0, {}",
    ),
];

/// Writes [`COUNTS`] as `tenant`'s, then a count a month earlier of every kind a metric reads, in
/// a part of its own, which only a read by `ts_idx` skips: a part of other kinds alone would be
/// skipped by the primary key's `stream` and `record_kind` first.
fn write_counts(ch: &ClickHouse, tenant: TenantId) {
    let insert = |rows: Vec<String>| {
        ch.run(
            &format!(
                "INSERT INTO core_pipeline_range (tenant_id, event_id, ts, stream, record_kind, \
                 mapped_count, duplicate_count, skipped_count_by_rule, unmapped_count, \
                 malformed_count, flagged_count_by_flag) VALUES {}",
                rows.join(", ")
            ),
            &[],
        );
    };
    insert(
        COUNTS
            .iter()
            .map(|&(n, ts, rest)| format!("('{tenant}', {}, '{ts}', {rest})", id(n)))
            .collect(),
    );
    insert(
        [
            ("claude-code.otel", "tool_result"),
            ("claude-code.otel", "user_prompt"),
            ("codex.otel", "codex.user_prompt"),
            ("claude-code.otel", "api_request"),
            ("claude-code.otel", "api_request_body"),
        ]
        .into_iter()
        .zip(14..)
        .map(|((stream, kind), n)| {
            format!(
                "('{tenant}', {}, '2025-12-01 00:00:00', '{stream}', '{kind}', 1, 0, {{}}, 0, 0, {{}})",
                id(n)
            )
        })
        .collect(),
    );
    // A transcript's unmapped kind under a stated version, and its oversized placeholders, which
    // have no kind.
    ch.run(
        &format!(
            "INSERT INTO core_pipeline_range (tenant_id, event_id, ts, stream, harness_version, \
             record_kind, unmapped_count, oversized_count) VALUES \
             ('{tenant}', {}, '2026-01-01 00:15:00', 'claude-code.transcript', '2.1.318', \
              'attachment', 3, 0), \
             ('{tenant}', {}, '2026-01-01 00:05:00', 'claude-code.transcript', '2.1.318', '', 0, 2)",
            id(20),
            id(21)
        ),
        &[],
    );
}

/// Writes `tenant`'s sessions: an original before the range, its fork in range, two forks in
/// range whose originals scry never captured, one of them under another tenant's original, a
/// third after the range, and a subagent whose parent is missing, which is no fork.
fn write_sessions(ch: &ClickHouse, tenant: TenantId) {
    let other = ch.new_tenant();
    let session = |tenant: TenantId, n: u32, ts: &str, parent: &str, relation: &str| {
        format!(
            "('{tenant}', {}, '{ts}', 'claude-code.transcript', 'claude-code', {parent}, {relation})",
            id(n)
        )
    };
    let (none, fork) = ("NULL", "'fork'");
    let rows = [
        session(tenant, 31, "2025-12-01 00:00:00", none, none),
        session(tenant, 32, "2026-01-01 00:30:00", &id(31), fork),
        session(tenant, 33, "2026-01-01 00:40:00", &id(99), fork),
        session(tenant, 34, "2026-01-01 01:40:00", &id(98), fork),
        session(other, 98, "2025-12-01 00:00:00", none, none),
        session(tenant, 35, "2026-01-01 03:00:00", &id(97), fork),
        session(tenant, 36, "2026-01-01 00:50:00", &id(96), "'subagent'"),
    ];
    ch.run(
        &format!(
            "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness, \
             parent_session_id, relation) VALUES {}",
            rows.join(", ")
        ),
        &[],
    );
}

/// Writes `tenant`'s model calls, each with a facet but the ones named for lacking one. Claude
/// Code: a call with its facet, one without, and one just before the range's end whose facet came
/// just after it. Codex, with no tier links, as in a live session: a session whose two calls of a
/// model have one facet of it between them, one with a call and no facet, one whose only facet is
/// of another model, one whose call and facet name no model, and one whose facet was stored after
/// the range. Then a call after the range
/// without a facet, and a call of a harness with no OTel facets.
fn write_calls(ch: &ClickHouse, tenant: TenantId) {
    let call = |n: u32, ts: &str, stream: &str, version: &str, session: u32, model: &str| {
        format!(
            "('{tenant}', {}, '{ts}', '{stream}', '{version}', {}, {model})",
            id(n),
            id(session)
        )
    };
    let (claude_code, codex) = ("claude-code.transcript", "codex.rollout");
    let (cc_version, codex_version) = ("2.1.318", "0.166.0");
    let (gpt, mini, none) = ("'gpt-5.5'", "'gpt-5.4-mini'", "NULL");
    let calls = [
        call(41, "2026-01-01 00:10:00", claude_code, cc_version, 59, none),
        call(42, "2026-01-01 00:20:00", claude_code, cc_version, 59, none),
        call(
            47,
            "2026-01-01 01:59:59.9",
            claude_code,
            cc_version,
            59,
            none,
        ),
        call(43, "2026-01-01 00:30:00", codex, codex_version, 60, gpt),
        call(44, "2026-01-01 01:30:00", codex, codex_version, 60, gpt),
        call(48, "2026-01-01 00:45:00", codex, codex_version, 61, gpt),
        call(49, "2026-01-01 00:50:00", codex, codex_version, 62, gpt),
        call(50, "2026-01-01 00:55:00", codex, codex_version, 63, none),
        call(57, "2026-01-01 01:55:00", codex, codex_version, 65, gpt),
        call(45, "2026-01-01 02:30:00", claude_code, cc_version, 59, none),
        call(46, "2026-01-01 00:30:00", "synthetic.calls", "1", 64, none),
    ];
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, harness_version, \
             session_id, requested_model) VALUES {}",
            calls.join(", ")
        ),
        &[],
    );
    let facet = |n: u32, ts: &str, stream: &str, session: u32, model: &str| {
        format!(
            "('{tenant}', {}, '{ts}', '{stream}', {}, {model})",
            id(n),
            id(session)
        )
    };
    let facets = [
        facet(41, "2026-01-01 00:10:01", "claude-code.otel", 59, none),
        facet(47, "2026-01-01 02:00:00.5", "claude-code.otel", 59, none),
        facet(53, "2026-01-01 00:30:01", "codex.otel", 60, gpt),
        facet(55, "2026-01-01 00:50:01", "codex.otel", 62, mini),
        facet(56, "2026-01-01 00:55:01", "codex.otel", 63, none),
        facet(58, "2026-01-01 02:00:01", "codex.otel", 65, gpt),
    ];
    ch.run(
        &format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
             requested_model) VALUES {}",
            facets.join(", ")
        ),
        &[],
    );
}

/// The host most of [`write_points`]'s points come from.
const HOST: &str = "00000000-0000-0000-0000-000000000009";

/// The other host [`write_points`] writes points of.
const OTHER_HOST: &str = "00000000-0000-0000-0000-000000000008";

/// A point [`write_points`] writes.
struct Point {
    /// The number its event id derives from.
    event: u32,
    ts: &'static str,
    host: &'static str,
    metric: &'static str,
    /// A cumulative sum's series start; `None` for a gauge.
    series_start: Option<&'static str>,
    value: f64,
    /// Its attributes' keys and values; `None` where it has fewer.
    attributes: [Option<(&'static str, &'static str)>; 2],
}

impl Point {
    /// The point as `tenant`'s row of [`write_points`]'s insert.
    fn row(&self, tenant: TenantId) -> String {
        let Self {
            event,
            ts,
            host,
            metric,
            series_start,
            value,
            attributes,
        } = self;
        let (temporality, start) = series_start.map_or_else(
            || ("NULL", "NULL".to_owned()),
            |start| ("'cumulative'", format!("'{start}'")),
        );
        let attributes = attributes
            .iter()
            .flatten()
            .map(|(key, attribute)| format!("'{key}', '{attribute}'"))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "('{tenant}', {}, '{ts}', '{host}', 'scry.agent', '{metric}', {temporality}, {}, \
             {start}, {value}, map({attributes}))",
            id(*event),
            series_start.is_some()
        )
    }
}

/// The metrics' names.
const DISK: &str = "scry.agent.state_disk_free_bytes";
const DATA_DISK: &str = "scry.agent.data_disk_free_bytes";
const QUEUE: &str = "otelcol_exporter_queue_size";
const DROPPED: &str = "scry.agent.dropped_records";
const REFUSED: &str = "scry.agent.refused_records";
const HELD: &str = "scry.agent.held_records";
const TAGGED: &str = "scry.agent.tagged_values";
const DISTINCT_TAGGED: &str = "scry.agent.distinct_tagged_values";
const SUPPRESSED: &str = "scry.agent.suppressed_values";
const FAILED_PASSES: &str = "scry.server.loop_failed_passes";
const MEMORY: &str = "scry.server.clickhouse_memory_bytes";
const MEMORY_LIMIT: &str = "scry.server.clickhouse_memory_limit_bytes";
const PATCH_BYTES_MAX: &str = "scry.server.clickhouse_patch_bytes_max";
const PATCH_LIMIT: &str = "scry.server.clickhouse_patch_limit_bytes";

/// A reading of `metric`, a gauge with no attribute, from `host`.
const fn reading(
    metric: &'static str,
    event: u32,
    ts: &'static str,
    host: &'static str,
    value: f64,
) -> Point {
    Point {
        event,
        ts,
        host,
        metric,
        series_start: None,
        value,
        attributes: [None; 2],
    }
}

/// A reading of `host`'s state disk.
const fn disk(event: u32, ts: &'static str, host: &'static str, value: f64) -> Point {
    reading(DISK, event, ts, host, value)
}

/// [`HOST`]'s count of `loop_name`'s failed passes in a row.
const fn failed_passes(event: u32, ts: &'static str, loop_name: &'static str, value: f64) -> Point {
    Point {
        event,
        ts,
        host: HOST,
        metric: FAILED_PASSES,
        series_start: None,
        value,
        attributes: [Some(("loop", loop_name)), None],
    }
}

/// A cumulative count of [`HOST`]'s refusals of `signal` since [`RUN`].
const fn refusals(event: u32, ts: &'static str, signal: &'static str, value: f64) -> Point {
    Point {
        event,
        ts,
        host: HOST,
        metric: REFUSED,
        series_start: Some(RUN),
        value,
        attributes: [Some(("signal", signal)), None],
    }
}

/// The cursor loops [`POINTS`] counts failed passes of.
const LOGS_CURSOR: &str = "claude-code.otel v3 raw_otel_logs live";
const CALLS_CURSOR: &str = "tools v1 core_llm_call backfill";

/// A size of [`HOST`]'s collector queue of `data_type`.
const fn queue(event: u32, ts: &'static str, data_type: &'static str, value: f64) -> Point {
    Point {
        event,
        ts,
        host: HOST,
        metric: QUEUE,
        series_start: None,
        value,
        attributes: [Some(("data_type", data_type)), None],
    }
}

/// A cumulative count of `host`'s drops of `reason` since `series_start`.
const fn drops(
    event: u32,
    ts: &'static str,
    host: &'static str,
    series_start: &'static str,
    reason: &'static str,
    value: f64,
) -> Point {
    Point {
        event,
        ts,
        host,
        metric: DROPPED,
        series_start: Some(series_start),
        value,
        attributes: [Some(("reason", reason)), None],
    }
}

/// A cumulative count of `host`'s held records since `series_start`.
const fn held(
    event: u32,
    ts: &'static str,
    host: &'static str,
    series_start: &'static str,
    value: f64,
) -> Point {
    Point {
        event,
        ts,
        host,
        metric: HELD,
        series_start: Some(series_start),
        value,
        attributes: [None; 2],
    }
}

/// A cumulative count of `host`'s secret values of `rule` in `metric` since `series_start`.
const fn values(
    metric: &'static str,
    event: u32,
    ts: &'static str,
    host: &'static str,
    series_start: &'static str,
    rule: &'static str,
    value: f64,
) -> Point {
    Point {
        event,
        ts,
        host,
        metric,
        series_start: Some(series_start),
        value,
        attributes: [Some(("rule", rule)), None],
    }
}

/// A gauge of `host`'s distinct tagged values of `rule`.
const fn distinct_values(
    event: u32,
    ts: &'static str,
    host: &'static str,
    rule: &'static str,
    value: f64,
) -> Point {
    Point {
        event,
        ts,
        host,
        metric: DISTINCT_TAGGED,
        series_start: None,
        value,
        attributes: [Some(("rule", rule)), None],
    }
}

/// When the agents' run before the range started; every reason of a run shares its start.
const RUN: &str = "2025-12-31 23:00:00";

/// When [`HOST`]'s agent restarted in range.
const RESTART: &str = "2026-01-01 00:30:00";

/// Disk readings: three from [`HOST`] in range, one from [`OTHER_HOST`], and one at the range's
/// end. Queue sizes: two of the logs queue, one each of the metrics and traces queues. Drops of
/// [`HOST`]'s run before the range: of `too_large`, with a point before the range, then from its
/// restart in range; and of `state_disk_full`. Then [`OTHER_HOST`]'s `too_large` of a run that
/// started at the same time. Two data disk readings; refusals of logs with a point before the
/// range, and of metrics; a cursor's failed passes that rose to 3 and another's at 0;
/// ClickHouse's memory in two reports with its cap and a third without one; ClickHouse's patch
/// bytes in two reports with its cap and a third without one; held records of
/// [`HOST`]'s run before the range, with a point before the range, then from its restart, and of
/// [`OTHER_HOST`]'s run; [`HOST`]'s tagged values of `github-pat`, with a point before the range,
/// and of `generic-api-key`, and its suppressed values; and distinct tagged values of
/// `github-pat`, [`HOST`]'s rising to 2 before its restart and starting again at 1, and
/// [`OTHER_HOST`]'s.
const POINTS: [Point; 49] = [
    disk(70, "2026-01-01 00:10:00", HOST, 5e9),
    disk(71, "2026-01-01 00:20:00", HOST, 2e9),
    disk(72, "2026-01-01 01:30:00", HOST, 3e9),
    disk(73, "2026-01-01 00:30:00", OTHER_HOST, 9e9),
    disk(74, "2026-01-01 02:00:00", HOST, 1.0),
    queue(75, "2026-01-01 00:10:00", "logs", 12.0),
    queue(76, "2026-01-01 00:20:00", "logs", 85.0),
    queue(77, "2026-01-01 00:15:00", "metrics", 3.0),
    queue(78, "2026-01-01 01:30:00", "traces", 7.0),
    drops(79, "2025-12-31 23:50:00", HOST, RUN, "too_large", 2.0),
    drops(80, "2026-01-01 00:10:00", HOST, RUN, "too_large", 5.0),
    drops(81, "2026-01-01 00:20:00", HOST, RUN, "too_large", 6.0),
    drops(82, "2026-01-01 00:40:00", HOST, RESTART, "too_large", 1.0),
    drops(83, "2026-01-01 01:40:00", HOST, RESTART, "too_large", 4.0),
    drops(84, "2026-01-01 00:05:00", HOST, RUN, "state_disk_full", 3.0),
    drops(85, "2026-01-01 00:15:00", OTHER_HOST, RUN, "too_large", 1.0),
    reading(DATA_DISK, 100, "2026-01-01 00:10:00", HOST, 4e9),
    reading(DATA_DISK, 101, "2026-01-01 00:50:00", HOST, 1.5e9),
    refusals(102, "2025-12-31 23:50:00", "logs", 2.0),
    refusals(103, "2026-01-01 00:10:00", "logs", 5.0),
    refusals(104, "2026-01-01 01:20:00", "logs", 9.0),
    refusals(105, "2026-01-01 00:30:00", "metrics", 4.0),
    failed_passes(106, "2026-01-01 00:10:00", LOGS_CURSOR, 0.0),
    failed_passes(107, "2026-01-01 00:20:00", LOGS_CURSOR, 3.0),
    failed_passes(108, "2026-01-01 00:20:00", CALLS_CURSOR, 0.0),
    reading(MEMORY, 109, "2026-01-01 00:10:00", HOST, 3e9),
    reading(MEMORY_LIMIT, 110, "2026-01-01 00:10:00", HOST, 4e9),
    reading(MEMORY, 111, "2026-01-01 00:20:00", HOST, 1e9),
    reading(MEMORY_LIMIT, 112, "2026-01-01 00:20:00", HOST, 4e9),
    reading(MEMORY, 113, "2026-01-01 00:30:00", HOST, 3.9e9),
    reading(MEMORY, 114, "2026-01-01 01:30:00", OTHER_HOST, 1e9),
    reading(PATCH_BYTES_MAX, 185, "2026-01-01 00:10:00", HOST, 6e9),
    reading(PATCH_LIMIT, 186, "2026-01-01 00:10:00", HOST, 3e10),
    reading(PATCH_BYTES_MAX, 187, "2026-01-01 00:20:00", HOST, 1.5e10),
    reading(PATCH_LIMIT, 188, "2026-01-01 00:20:00", HOST, 3e10),
    reading(PATCH_BYTES_MAX, 189, "2026-01-01 00:30:00", HOST, 2.9e10),
    held(156, "2025-12-31 23:50:00", HOST, RUN, 1.0),
    held(157, "2026-01-01 00:10:00", HOST, RUN, 2.0),
    held(158, "2026-01-01 00:40:00", HOST, RESTART, 1.0),
    held(159, "2026-01-01 00:20:00", OTHER_HOST, RUN, 1.0),
    values(
        TAGGED,
        176,
        "2025-12-31 23:50:00",
        HOST,
        RUN,
        "github-pat",
        2.0,
    ),
    values(
        TAGGED,
        177,
        "2026-01-01 00:10:00",
        HOST,
        RUN,
        "github-pat",
        5.0,
    ),
    values(
        TAGGED,
        178,
        "2026-01-01 00:20:00",
        HOST,
        RUN,
        "github-pat",
        9.0,
    ),
    values(
        TAGGED,
        179,
        "2026-01-01 00:05:00",
        HOST,
        RUN,
        "generic-api-key",
        3.0,
    ),
    values(
        SUPPRESSED,
        180,
        "2026-01-01 00:10:00",
        HOST,
        RUN,
        "generic-api-key",
        4.0,
    ),
    distinct_values(181, "2026-01-01 00:10:00", HOST, "github-pat", 1.0),
    distinct_values(182, "2026-01-01 00:20:00", HOST, "github-pat", 2.0),
    distinct_values(183, "2026-01-01 00:40:00", HOST, "github-pat", 1.0),
    distinct_values(184, "2026-01-01 00:15:00", OTHER_HOST, "github-pat", 3.0),
];

/// The names of the server's report of scry's parts and stores, and of the collector's export
/// failures.
const PART_CPU: &str = "scry.server.part_cpu_cores";
const PART_MEMORY: &str = "scry.server.part_memory_bytes";
const PART_MEMORY_LIMIT: &str = "scry.server.part_memory_limit_bytes";
const PART_UNREAD: &str = "scry.server.part_unread";
const CLICKHOUSE_DISK: &str = "scry.server.clickhouse_disk_bytes";
const POSTGRES_DISK: &str = "scry.server.postgres_bytes";
const PARTS: &str = "scry.server.clickhouse_parts";
const MERGES: &str = "scry.server.clickhouse_merges";
const POOL_CONNECTIONS: &str = "scry.server.postgres_pool_connections";
const POOL_MAX: &str = "scry.server.postgres_pool_max";
const LOGS_FAILED: &str = "otelcol_exporter_send_failed_log_records";
const METRICS_FAILED: &str = "otelcol_exporter_send_failed_metric_points";
const SPANS_FAILED: &str = "otelcol_exporter_send_failed_spans";

/// [`HOST`]'s reading of `metric` of `part`.
const fn part_reading(
    metric: &'static str,
    event: u32,
    ts: &'static str,
    part: &'static str,
    value: f64,
) -> Point {
    Point {
        event,
        ts,
        host: HOST,
        metric,
        series_start: None,
        value,
        attributes: [Some(("part", part)), None],
    }
}

/// [`HOST`]'s report that couldn't read `part`, for `reason`.
const fn unread(event: u32, ts: &'static str, part: &'static str, reason: &'static str) -> Point {
    Point {
        event,
        ts,
        host: HOST,
        metric: PART_UNREAD,
        series_start: None,
        value: 1.0,
        attributes: [Some(("part", part)), Some(("reason", reason))],
    }
}

/// [`HOST`]'s reading of the bytes of ClickHouse's `layer` on disk.
const fn layer_disk(event: u32, ts: &'static str, layer: &'static str, value: f64) -> Point {
    Point {
        event,
        ts,
        host: HOST,
        metric: CLICKHOUSE_DISK,
        series_start: None,
        value,
        attributes: [Some(("layer", layer)), None],
    }
}

/// A cumulative count of [`HOST`]'s collector's records of `sum` that its `clickhouse` exporter
/// failed to send since [`RUN`].
const fn export_failures(event: u32, ts: &'static str, sum: &'static str, value: f64) -> Point {
    Point {
        event,
        ts,
        host: HOST,
        metric: sum,
        series_start: Some(RUN),
        value,
        attributes: [Some(("exporter", "clickhouse")), None],
    }
}

/// The server's report of scry's parts: scry's cores twice and ClickHouse's once; scry's memory
/// twice, ClickHouse's with its limit and the collector's without one; Postgres unread twice
/// and the collector once. Its stores: ClickHouse's raw layer twice and its other two layers
/// once, and Postgres's size; ClickHouse's parts and merges twice each; and the pool's
/// connections and maximum twice each. Then the collector's failed logs, with a point before the
/// range, and its failed metric points and spans, so each signal's read has rows to plan.
const PART_POINTS: [Point; 29] = [
    part_reading(PART_CPU, 115, "2026-01-01 00:10:00", "scry", 0.25),
    part_reading(PART_CPU, 116, "2026-01-01 00:20:00", "scry", 0.75),
    part_reading(PART_CPU, 117, "2026-01-01 00:10:00", "clickhouse", 1.5),
    part_reading(PART_MEMORY, 118, "2026-01-01 00:10:00", "scry", 1e8),
    part_reading(PART_MEMORY, 119, "2026-01-01 00:20:00", "scry", 3e8),
    part_reading(PART_MEMORY, 120, "2026-01-01 00:10:00", "clickhouse", 2e9),
    part_reading(
        PART_MEMORY_LIMIT,
        121,
        "2026-01-01 00:10:00",
        "clickhouse",
        4e9,
    ),
    part_reading(PART_MEMORY, 122, "2026-01-01 00:10:00", "collector", 5e7),
    unread(123, "2026-01-01 00:10:00", "postgres", "no_cgroup"),
    unread(124, "2026-01-01 00:20:00", "postgres", "no_cgroup"),
    unread(125, "2026-01-01 00:20:00", "collector", "not_running"),
    layer_disk(126, "2026-01-01 00:10:00", "raw", 5e9),
    layer_disk(127, "2026-01-01 00:20:00", "raw", 6e9),
    layer_disk(128, "2026-01-01 00:10:00", "core", 1e9),
    layer_disk(129, "2026-01-01 00:10:00", "content", 2e9),
    reading(POSTGRES_DISK, 130, "2026-01-01 00:10:00", HOST, 3e8),
    reading(PARTS, 131, "2026-01-01 00:10:00", HOST, 120.0),
    reading(PARTS, 132, "2026-01-01 00:20:00", HOST, 150.0),
    reading(MERGES, 133, "2026-01-01 00:10:00", HOST, 2.0),
    reading(MERGES, 134, "2026-01-01 00:20:00", HOST, 1.0),
    reading(POOL_CONNECTIONS, 135, "2026-01-01 00:10:00", HOST, 5.0),
    reading(POOL_CONNECTIONS, 136, "2026-01-01 00:20:00", HOST, 7.0),
    reading(POOL_MAX, 137, "2026-01-01 00:10:00", HOST, 20.0),
    reading(POOL_MAX, 138, "2026-01-01 00:20:00", HOST, 20.0),
    export_failures(139, "2025-12-31 23:50:00", LOGS_FAILED, 2.0),
    export_failures(140, "2026-01-01 00:10:00", LOGS_FAILED, 5.0),
    export_failures(141, "2026-01-01 00:20:00", LOGS_FAILED, 6.0),
    export_failures(142, "2026-01-01 00:10:00", METRICS_FAILED, 1.0),
    export_failures(143, "2026-01-01 00:30:00", SPANS_FAILED, 3.0),
];

/// The names of the server's report of ingest lag.
const LAG_P50: &str = "scry.server.ingest_lag_p50_ms";
const LAG_P95: &str = "scry.server.ingest_lag_p95_ms";
const LAG_RECORDS: &str = "scry.server.ingest_records";

/// [`HOST`]'s point of `metric` of the ingest lag of `stream` in `table`.
const fn lag(
    metric: &'static str,
    event: u32,
    ts: &'static str,
    (stream, table): (&'static str, &'static str),
    value: f64,
) -> Point {
    Point {
        event,
        ts,
        host: HOST,
        metric,
        series_start: None,
        value,
        attributes: [Some(("stream", stream)), Some(("table", table))],
    }
}

/// The streams and raw tables [`LAG_POINTS`] reports the lag of.
const CLAUDE_LOGS: (&str, &str) = ("claude-code.otel", "raw_otel_logs");
const CLAUDE_TRACES: (&str, &str) = ("claude-code.otel", "raw_otel_traces");
const CODEX_LOGS: (&str, &str) = ("codex.otel", "raw_otel_logs");

/// The server's reports of ingest lag: Claude Code's logs twice, its spans once in the same
/// report as its first, and Codex's logs once in the next hour.
const LAG_POINTS: [Point; 12] = [
    lag(LAG_P50, 144, "2026-01-01 00:10:00", CLAUDE_LOGS, 120.0),
    lag(LAG_P95, 145, "2026-01-01 00:10:00", CLAUDE_LOGS, 900.0),
    lag(LAG_RECORDS, 146, "2026-01-01 00:10:00", CLAUDE_LOGS, 40.0),
    lag(LAG_P50, 147, "2026-01-01 00:10:00", CLAUDE_TRACES, 300.0),
    lag(LAG_P95, 148, "2026-01-01 00:10:00", CLAUDE_TRACES, 500.0),
    lag(LAG_RECORDS, 149, "2026-01-01 00:10:00", CLAUDE_TRACES, 2.0),
    lag(LAG_P50, 150, "2026-01-01 00:20:00", CLAUDE_LOGS, 80.0),
    lag(LAG_P95, 151, "2026-01-01 00:20:00", CLAUDE_LOGS, 1500.0),
    lag(LAG_RECORDS, 152, "2026-01-01 00:20:00", CLAUDE_LOGS, 10.0),
    lag(LAG_P50, 153, "2026-01-01 01:30:00", CODEX_LOGS, 50.0),
    lag(LAG_P95, 154, "2026-01-01 01:30:00", CODEX_LOGS, 70.0),
    lag(LAG_RECORDS, 155, "2026-01-01 01:30:00", CODEX_LOGS, 5.0),
];

/// Writes [`POINTS`], [`PART_POINTS`] and [`LAG_POINTS`] as `tenant`'s points of scry's own
/// metrics, and another tenant's `too_large` count of [`HOST`]'s run just before the range, which
/// `tenant`'s next point must not follow.
fn write_points(ch: &ClickHouse, tenant: TenantId) {
    let other = drops(86, "2025-12-31 23:55:00", HOST, RUN, "too_large", 0.0).row(ch.new_tenant());
    let rows: Vec<String> = POINTS
        .iter()
        .chain(&PART_POINTS)
        .chain(&LAG_POINTS)
        .map(|point| point.row(tenant))
        .chain([other])
        .collect();
    ch.run(
        &format!(
            "INSERT INTO core_scry_metric (tenant_id, event_id, ts, host, stream, metric, \
             temporality, is_monotonic, series_start, value, metric_attributes) VALUES {}",
            rows.join(", ")
        ),
        &[],
    );
}

/// Writes `tenant`'s compactions and OTel calls. Session 90 compacted before the range and twice
/// in it, its first two compactions each after an OTel call and its third after only a
/// transcript call; session 91's compaction has no call of its tenant's, only another tenant's,
/// and session 92's call came after its compaction. Session 94's only call came before its
/// compaction before the range, so its compaction in range has none; session 95's first
/// compaction, in range, follows a call, and session 96's call came before the range but after
/// its compaction before the range, so its compaction in range has one. A Codex compaction and
/// one after the range have no call either.
fn write_compactions(ch: &ClickHouse, tenant: TenantId) {
    let row_of = |tenant: TenantId, n: u32, ts: &str, stream: &str, version: &str, session| {
        format!(
            "('{tenant}', {}, '{ts}', '{stream}', '{version}', {})",
            id(n),
            id(session)
        )
    };
    let row = |n, ts, stream, version, session| row_of(tenant, n, ts, stream, version, session);
    let (transcript, otel) = ("claude-code.transcript", "claude-code.otel");
    let compactions = [
        row(100, "2025-12-31 23:30:00", transcript, "2.1.318", 90),
        row(101, "2026-01-01 00:20:00", transcript, "2.1.318", 90),
        row(102, "2026-01-01 00:50:00", transcript, "2.1.318", 90),
        row(103, "2026-01-01 01:10:00", transcript, "2.1.320", 91),
        row(104, "2026-01-01 01:20:00", transcript, "2.1.320", 92),
        row(105, "2026-01-01 00:30:00", "codex.rollout", "0.166.0", 93),
        row(106, "2026-01-01 02:30:00", transcript, "2.1.320", 91),
        row(107, "2025-12-31 23:30:00", transcript, "2.1.318", 94),
        row(108, "2026-01-01 00:20:00", transcript, "2.1.318", 94),
        row(109, "2026-01-01 00:30:00", transcript, "2.1.318", 95),
        row(117, "2025-12-31 23:00:00", transcript, "2.1.318", 96),
        row(118, "2026-01-01 00:10:00", transcript, "2.1.318", 96),
    ];
    ch.run(
        &format!(
            "INSERT INTO core_compaction (tenant_id, event_id, ts, stream, harness_version, \
             session_id) VALUES {}",
            compactions.join(", ")
        ),
        &[],
    );
    let calls = [
        row(110, "2025-12-31 23:29:00", otel, "2.1.318", 90),
        row(111, "2026-01-01 00:15:00", otel, "2.1.318", 90),
        row(112, "2026-01-01 00:40:00", transcript, "2.1.318", 90),
        row(113, "2026-01-01 01:25:00", otel, "2.1.320", 92),
        row_of(
            ch.new_tenant(),
            114,
            "2026-01-01 01:05:00",
            otel,
            "2.1.320",
            91,
        ),
        row(115, "2025-12-31 23:29:00", otel, "2.1.318", 94),
        row(116, "2026-01-01 00:25:00", otel, "2.1.318", 95),
        row(119, "2025-12-31 23:45:00", otel, "2.1.318", 96),
    ];
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, harness_version, \
             session_id) VALUES {}",
            calls.join(", ")
        ),
        &[],
    );
}

/// Writes `tenant` one unlinked row of each edge kind a core table tells in the range, and rows
/// that don't count: a session its unit's newest batch links, though an older batch left another
/// unlinked, one after the range, an attempt a call after the range names, a wait that names its
/// tool call, and a wait's end under the id of a wait that started before the range.
fn write_unlinked_rows(ch: &ClickHouse, tenant: TenantId) {
    let insert = |table: &str, columns: &str, rows: &[String]| {
        ch.run(
            &format!(
                "INSERT INTO {table} (tenant_id, event_id, ts, {columns}) VALUES {}",
                rows.join(", ")
            ),
            &[],
        );
    };
    let row = |n: u32, ts: &str, rest: &str| format!("('{tenant}', {}, '{ts}', {rest})", id(n));
    let below = |parent: u32| format!("{}, NULL", id(parent));
    insert(
        "core_session",
        "parent_session_id, root_session_id",
        &[
            row(160, "2026-01-01 00:10:00", &below(169)),
            row(161, "2026-01-01 00:20:00", &below(169)),
            row(162, "2026-01-01 02:30:00", &below(169)),
        ],
    );
    // Session 169's first batch linked 160 and 161, its newest only 161.
    for (generation, children) in [(1, [160, 161].as_slice()), (2, &[161])] {
        let link = |kind: &str, child: String, parent: &str| {
            format!(
                "('{tenant}', 'claude-code.root', 1, {}, {generation}, {generation}, {}, '{kind}', \
                 {child}, {parent})",
                id(169),
                id(generation)
            )
        };
        let rows: Vec<String> = std::iter::once(link("batch", id(0), "NULL"))
            .chain(
                children
                    .iter()
                    .map(|&child| link("root_session", id(child), &id(169))),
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
    }
    insert(
        "core_claude_code_api_request",
        "session_id",
        &[
            row(163, "2026-01-01 00:30:00", &id(170)),
            row(164, "2026-01-01 00:30:00", &id(170)),
        ],
    );
    insert(
        "core_llm_call",
        "stream, session_id, claude_code_api_request_id",
        &[
            row(
                165,
                "2026-01-01 02:10:00",
                &format!("'claude-code.transcript', {}, {}", id(170), id(164)),
            ),
            row(
                166,
                "2026-01-01 01:10:00",
                &format!("'claude-code.otel', {}, NULL", id(171)),
            ),
        ],
    );
    insert(
        "core_codex_llm_call_span",
        "stream",
        &[row(167, "2026-01-01 00:15:00", "'codex.otel'")],
    );
    insert(
        "core_llm_call_otel",
        "stream",
        &[row(168, "2026-01-01 00:15:00", "'codex.otel'")],
    );
    insert(
        "core_tool_call",
        "parent_event_id, native_id",
        &[row(172, "2026-01-01 00:15:00", "NULL, 'exec-1'")],
    );
    insert(
        "core_wait",
        "parent_event_id",
        &[
            row(173, "2025-12-31 23:50:00", &id(172)),
            row(175, "2026-01-01 00:45:00", &id(172)),
        ],
    );
    insert(
        "core_wait_end",
        "stream",
        &[
            row(173, "2026-01-01 00:50:00", "'codex.rollout'"),
            row(174, "2026-01-01 01:00:00", "'codex.rollout'"),
        ],
    );
}

/// Writes `tenant` the requests of six sessions whose tail hashes resolve or don't: session 180's
/// request names a linked run, the same run past an attachment, a blob and a hash nothing holds;
/// 181's a hash while a turn before it waits for its batch; 182's a hash after a line marked over
/// the read bound; 183's a hash of a run whose first line has no run hash of its own; 184's a run
/// whose first line is linked and the same run past a line linked to none; 186's a whole run whose
/// only line comes after the request; and 180's again after the range.
fn write_unresolved_tail_hashes(ch: &ClickHouse, tenant: TenantId) {
    let hash = |n: u8| format!("unhex(repeat('{n:02x}', 32))");
    let run = |sql: String| ch.run(&sql, &[]);
    let attempt = |n: u32, ts: &str, session: u32, tail: &[u8]| {
        let tail: Vec<String> = tail.iter().map(|&n| hash(n)).collect();
        format!(
            "('{tenant}', {}, '{ts}', {}, 1000, [{}])",
            id(n),
            id(session),
            tail.join(", ")
        )
    };
    run(format!(
        "INSERT INTO core_claude_code_api_request \
         (tenant_id, event_id, ts, session_id, source_offset, tail) VALUES {}",
        [
            attempt(190, "2026-01-01 00:30:00", 180, &[1, 2, 3, 8]),
            attempt(191, "2026-01-01 00:40:00", 181, &[4]),
            attempt(192, "2026-01-01 00:50:00", 182, &[5]),
            attempt(193, "2026-01-01 01:00:00", 183, &[6]),
            attempt(195, "2026-01-01 01:10:00", 184, &[9, 10]),
            attempt(196, "2026-01-01 01:20:00", 186, &[11]),
            attempt(194, "2026-01-01 02:30:00", 180, &[7]),
        ]
        .join(", ")
    ));
    let message_with = |n: u32, session: u32, turn: u32, offset: u64, attributes: &str| {
        format!(
            "('{tenant}', {}, '2026-01-01 00:10:00', {}, {}, {offset}, 'user', {attributes})",
            id(n),
            id(session),
            id(turn)
        )
    };
    let message = |n, session, turn, offset| message_with(n, session, turn, offset, "map()");
    run(format!(
        "INSERT INTO core_message \
         (tenant_id, event_id, ts, session_id, turn_id, source_offset, role, attributes) VALUES {}",
        [
            message(210, 180, 200, 100),
            message_with(
                215,
                180,
                200,
                105,
                "map('claude-code.attachment_type', 'date')",
            ),
            message(216, 180, 200, 110),
            message(211, 181, 201, 50),
            message(212, 182, 202, 60),
            message(213, 183, 203, 70),
            message(214, 183, 203, 65),
            message(217, 184, 204, 10),
            message(218, 184, 204, 20),
            message(219, 184, 204, 30),
            message(221, 186, 205, 2000),
        ]
        .join(", ")
    ));
    // Turn 201 has no batch yet.
    let link = |turn: u32, kind: &str, child: &str, parent: &str, hash: &str| {
        format!(
            "('{tenant}', 'claude-code.run_hash', 1, {}, 1, 1, {}, '{kind}', {child}, {parent}, \
             {hash})",
            id(turn),
            id(turn)
        )
    };
    run(format!(
        "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, \
         unit_version, unit_digest, kind, child_event_id, parent_event_id, hash) VALUES {}",
        [
            link(200, "batch", &id(0), "NULL", "NULL"),
            link(200, "run_hash", &id(210), "NULL", &hash(1)),
            link(200, "run_start", &id(210), &id(210), "NULL"),
            link(200, "run_hash", &id(216), "NULL", &hash(8)),
            link(200, "run_start", &id(216), &id(210), "NULL"),
            link(202, "batch", &id(0), "NULL", "NULL"),
            link(202, "run_hash_bound", &id(212), "NULL", "NULL"),
            link(203, "batch", &id(0), "NULL", "NULL"),
            link(203, "run_hash", &id(213), "NULL", &hash(6)),
            link(203, "run_start", &id(213), &id(214), "NULL"),
            link(204, "batch", &id(0), "NULL", "NULL"),
            link(204, "run_hash", &id(217), "NULL", &hash(9)),
            link(204, "run_start", &id(217), &id(217), "NULL"),
            link(204, "run_hash", &id(219), "NULL", &hash(10)),
            link(204, "run_start", &id(219), &id(217), "NULL"),
            link(205, "batch", &id(0), "NULL", "NULL"),
            link(205, "run_hash", &id(221), "NULL", &hash(11)),
            link(205, "run_start", &id(221), &id(221), "NULL"),
        ]
        .join(", ")
    ));
    run(format!(
        "INSERT INTO core_claude_code_request_part \
         (tenant_id, event_id, ts, session_id, kind, hash) VALUES \
         ('{tenant}', {}, '2026-01-01 00:10:00', {}, 'blob', {})",
        id(220),
        id(180),
        hash(2)
    ));
}

#[test]
#[ignore = "needs the services"]
fn a_tail_hash_counts_as_unresolved_unless_a_blob_or_a_whole_run_before_the_request_holds_it() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_unresolved_tail_hashes(&ch, tenant);
    // Session 180's third hash, 183's, whose run's first line has no run hash, 184's second,
    // whose run holds a line linked to none before it, and 186's, whose only line comes after the
    // request; 181's while its earlier turn waits; 182's after the marked line; never 180's runs,
    // the one past an attachment included, its blob, or its request after the range, nor 184's
    // first.
    assert_eq!(
        ch.reading(tenant).fetch_rows(
            &metric_def("pipeline.unresolved_tail_hashes")
                .compile(&grouped(&["reason"]))
                .expect("compiles")
                .query
        ),
        [
            totals_row(&[Some("not_found")], 4, &[Some(4.0)]),
            totals_row(&[Some("over_bound")], 1, &[Some(1.0)]),
            totals_row(&[Some("pending")], 1, &[Some(1.0)]),
        ]
    );
}

/// Writes `tenant` Claude Code calls whose requests Claude Code recorded or didn't: call 250 names a
/// stored record; 251 none, from a version before records; 252 a record no row holds, in session
/// 261, a fork; 253 one in session 260, no fork; 254 a record stored in session 263, whose own
/// call 257 names it too; 255 a Codex call with none; 256 none after the range; and 258, a
/// compaction's call from the OTel stream, none.
fn write_unrecorded_requests(ch: &ClickHouse, tenant: TenantId) {
    let (transcript, otel, rollout) = (
        "claude-code.transcript",
        "claude-code.otel",
        "codex.rollout",
    );
    // Each call's id, start, stream, version, session and the record it names, if any.
    let calls = [
        (250, "00:10", transcript, "2.1.318", 260, Some(270)),
        (251, "00:20", transcript, "2.1.296", 260, None),
        (252, "00:30", transcript, "2.1.318", 261, Some(272)),
        (253, "00:40", transcript, "2.1.318", 260, Some(273)),
        (254, "00:50", transcript, "2.1.318", 260, Some(274)),
        (255, "01:00", rollout, "0.166.0", 262, None),
        (256, "02:30", transcript, "2.1.296", 260, None),
        (257, "01:05", transcript, "2.1.318", 263, Some(274)),
        (258, "01:10", otel, "2.1.318", 260, None),
    ];
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, harness_version, \
             session_id, claude_code_api_request_id) VALUES {}",
            calls
                .map(|(n, at, stream, version, session, record)| {
                    format!(
                        "('{tenant}', {}, '2026-01-01 {at}:00', '{stream}', '{version}', {}, {})",
                        id(n),
                        id(session),
                        record.map_or_else(|| "NULL".to_owned(), id)
                    )
                })
                .join(", ")
        ),
        &[],
    );
    let attempt = |n: u32, session: u32| {
        format!(
            "('{tenant}', {}, '2026-01-01 00:05:00', {}, 1000, [])",
            id(n),
            id(session)
        )
    };
    ch.run(
        &format!(
            "INSERT INTO core_claude_code_api_request \
             (tenant_id, event_id, ts, session_id, source_offset, tail) VALUES {}",
            [attempt(270, 260), attempt(274, 263)].join(", ")
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness, \
             parent_session_id, relation) VALUES \
             ('{tenant}', {}, '2025-12-31 00:00:00', 'claude-code.transcript', 'claude-code', \
             NULL, NULL), \
             ('{tenant}', {}, '2025-12-31 00:00:00', 'claude-code.transcript', 'claude-code', \
             {}, 'fork')",
            id(260),
            id(261),
            id(260)
        ),
        &[],
    );
}

#[test]
#[ignore = "needs the services"]
fn a_call_counts_as_unrecorded_by_why_its_request_record_is_missing() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_unrecorded_requests(&ch, tenant);
    // 251 names no record; 252's record is missing in a fork, and 253's and 254's elsewhere, 254's
    // being another session's; never 250 or 257, whose records their sessions hold, the Codex
    // call, 256, after the range, or the compaction's call 258.
    assert_eq!(
        ch.reading(tenant).fetch_rows(
            &metric_def("pipeline.unrecorded_requests")
                .compile(&grouped(&["reason", "harness_version"]))
                .expect("compiles")
                .query
        ),
        [
            totals_row(&[Some("fork"), Some("2.1.318")], 1, &[Some(1.0)]),
            totals_row(&[Some("no_record"), Some("2.1.296")], 1, &[Some(1.0)]),
            totals_row(&[Some("unexplained"), Some("2.1.318")], 2, &[Some(2.0)]),
        ]
    );
}

/// Writes `tenant` five turns whose raw lines the link loop marked: turn 240's read again for a
/// gap, 241's for a line of unknown length at its newer batch, after an older batch's gap, 242's
/// after the range, and 243's for another record at a message's offset.
fn write_raw_line_read_fallbacks(ch: &ClickHouse, tenant: TenantId) {
    let run = |sql: String| ch.run(&sql, &[]);
    let message = |n: u32, ts: &str, turn: u32| {
        format!("('{tenant}', {}, '{ts}', {}, {})", id(n), id(n), id(turn))
    };
    run(format!(
        "INSERT INTO core_message (tenant_id, event_id, ts, session_id, turn_id) VALUES {}",
        [
            message(230, "2026-01-01 00:10:00", 240),
            message(231, "2026-01-01 00:20:00", 241),
            message(232, "2026-01-01 02:30:00", 242),
            message(233, "2026-01-01 00:30:00", 243),
        ]
        .join(", ")
    ));
    let link = |turn: u32, generation: u64, kind: &str, child: u32| {
        format!(
            "('{tenant}', 'claude-code.run_hash', 1, {}, {generation}, 1, {}, '{kind}', {})",
            id(turn),
            id(turn),
            id(child)
        )
    };
    run(format!(
        "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, \
         unit_version, unit_digest, kind, child_event_id) VALUES {}",
        [
            link(240, 1, "batch", 0),
            link(240, 1, "raw_lines_not_contiguous", 230),
            link(241, 1, "batch", 0),
            link(241, 1, "raw_lines_not_contiguous", 231),
            link(241, 2, "batch", 0),
            link(241, 2, "raw_lines_length_unknown", 231),
            link(242, 1, "batch", 0),
            link(242, 1, "raw_lines_not_contiguous", 232),
            link(243, 1, "batch", 0),
            link(243, 1, "raw_line_record_mismatch", 233),
        ]
        .join(", ")
    ));
}

#[test]
#[ignore = "needs the services"]
fn a_raw_line_read_taken_again_counts_by_its_current_marks_reason() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_raw_line_read_fallbacks(&ch, tenant);
    // Turn 240's gap, 241's newer batch's unknown length and 243's record mismatch; never 241's
    // older batch or 242.
    assert_eq!(
        ch.reading(tenant).fetch_rows(
            &metric_def("pipeline.raw_line_read_fallbacks")
                .compile(&grouped(&["reason"]))
                .expect("compiles")
                .query
        ),
        [
            totals_row(&[Some("length_unknown")], 1, &[Some(1.0)]),
            totals_row(&[Some("not_contiguous")], 1, &[Some(1.0)]),
            totals_row(&[Some("record_mismatch")], 1, &[Some(1.0)]),
        ]
    );
}

/// The metric `id`, as the registry holds it.
fn metric_def(id: &str) -> MetricDef {
    let id = id.parse().expect("a valid metric id");
    scry_feature_pipeline_health::metrics()
        .find(|def| def.id == id)
        .expect("pipeline-health defines it")
}

/// A row of `start` for `harness`.
fn row(start: &str, harness: &str, samples: u64, value: f64) -> MetricRow {
    MetricRow {
        start: at(start),
        dimensions: Box::new([Some(harness.to_owned())]),
        samples,
        values: Box::new([Some(value)]),
    }
}

/// A totals row of the range's start with `dimensions`, `samples` and `values`.
fn totals_row(dimensions: &[Option<&str>], samples: u64, values: &[Option<f64>]) -> MetricRow {
    MetricRow {
        start: range().start(),
        dimensions: dimensions.iter().map(|d| d.map(str::to_owned)).collect(),
        samples,
        values: values.into(),
    }
}

/// `query` over [`range`], as totals grouped by `group_by`.
fn grouped(group_by: &[&str]) -> MetricQuery {
    MetricQuery {
        group_by: Some(group_by.iter().map(|name| column(name)).collect()),
        ..metric_query(range(), None, &[])
    }
}

#[test]
#[ignore = "needs the services"]
fn each_record_counts_once_under_its_outcome() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_counts(&ch, tenant);
    let run = |id: &str, query: MetricQuery| {
        ch.reading(tenant)
            .fetch_rows(&metric_def(id).compile(&query).expect("compiles").query)
    };

    // Six outcomes; a rule's skips split by rule; a sample per range row, outcome and rule.
    assert_eq!(
        run("pipeline.record_outcomes", grouped(&["outcome"])),
        [
            totals_row(&[Some("duplicate")], 1, &[Some(1.0)]),
            totals_row(&[Some("malformed")], 2, &[Some(2.0)]),
            totals_row(&[Some("mapped")], 6, &[Some(14.0)]),
            totals_row(&[Some("oversized")], 1, &[Some(2.0)]),
            totals_row(&[Some("skipped")], 4, &[Some(11.0)]),
            totals_row(&[Some("unmapped")], 2, &[Some(4.0)]),
        ]
    );
    assert_eq!(
        run(
            "pipeline.record_outcomes",
            grouped(&["outcome", "skip_rule"])
        )
        .into_iter()
        .filter(|row| row.dimensions[0].as_deref() == Some("skipped"))
        .map(|row| (row.dimensions[1].clone(), row.values[0]))
        .collect::<Vec<_>>(),
        [
            (Some("copy".to_owned()), Some(3.0)),
            (Some("transcript_copy".to_owned()), Some(8.0)),
        ]
    );

    // Unmapped records per stream and stated version, and the malformed ones, which state none.
    assert_eq!(
        run("pipeline.unmapped", grouped(&["stream", "harness_version"])),
        [
            totals_row(&[Some("claude-code.otel"), None], 1, &[Some(1.0)]),
            totals_row(
                &[Some("claude-code.transcript"), Some("2.1.318")],
                1,
                &[Some(3.0)]
            ),
        ]
    );
    assert_eq!(
        run("pipeline.malformed", grouped(&["record_kind"])),
        [totals_row(&[Some("tool_result")], 2, &[Some(2.0)])]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_fork_counts_as_orphaned_only_while_its_tenant_has_no_original() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_sessions(&ch, tenant);
    let query = metric_query(range(), None, &[]);
    // The fork of 31 has its original, though it started before the range; the forks of 99 and
    // 98 have none in the tenant; 97's fork is after the range, and 96's child is no fork.
    assert_eq!(
        ch.reading(tenant).fetch_rows(
            &metric_def("pipeline.orphan_forks")
                .compile(&query)
                .expect("compiles")
                .query
        ),
        [row("2026-01-01T00:00:00Z", "claude-code", 2, 2.0)]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_call_counts_as_without_a_facet_only_when_no_otel_record_reached_it() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_calls(&ch, tenant);
    let query = grouped(&["harness", "harness_version"]);
    // Claude Code's 42; Codex's 48, whose session has no facet, and 49, whose session's facet is
    // of another model. Never 47, whose facet came after the range; 43 and 44, whose session has
    // a facet of their model, though only one; 50, whose session's facet names no model either; a
    // harness that sends no facets; or a call after the range.
    assert_eq!(
        ch.reading(tenant).fetch_rows(
            &metric_def("pipeline.calls_without_otel_facet")
                .compile(&query)
                .expect("compiles")
                .query
        ),
        [
            totals_row(&[Some("claude-code"), Some("2.1.318")], 1, &[Some(1.0)]),
            totals_row(&[Some("codex"), Some("0.166.0")], 2, &[Some(2.0)]),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_row_counts_as_unlinked_until_its_units_newest_batch_links_it() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_unlinked_rows(&ch, tenant);
    // Session 160, which only an older batch linked; never 161, which the newest links, 162,
    // after the range, attempt 164, which call 165 names after the range, wait 175, which names
    // its tool call, or end 173, under the id of its wait, which started before the range.
    let one = |kind| totals_row(&[Some(kind)], 1, &[Some(1.0)]);
    assert_eq!(
        ch.reading(tenant).fetch_rows(
            &metric_def("pipeline.unlinked_rows")
                .compile(&grouped(&["kind"]))
                .expect("compiles")
                .query
        ),
        [
            one("attempt_of"),
            one("end_of"),
            one("parent_tool_call"),
            one("root_session"),
            one("span_of"),
            one("summary_of"),
            one("tier_of"),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn the_unlinked_rows_join_holds_only_the_links_of_the_ranges_rows() {
    const UNRELATED_UNITS: u32 = 200;
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_unlinked_rows(&ch, tenant);
    // Link history of units that link no row of the range: a batch and a link each.
    ch.run(
        &format!(
            "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, \
             unit_version, unit_digest, kind, child_event_id, parent_event_id) \
             SELECT '{tenant}', 'claude-code.root', 1, unit, 1, 1, unit, kind, child, parent \
             FROM (SELECT unhex(leftPad(hex(1000 + number), 32, '0')) AS unit, \
                     unhex(leftPad(hex(100000 + number), 32, '0')) AS session \
                   FROM numbers({UNRELATED_UNITS})) \
             ARRAY JOIN ['batch', 'root_session'] AS kind, [unit, session] AS child, \
                [NULL, unit] AS parent"
        ),
        &[],
    );

    // The join's link side holds far fewer rows than the tenant's current links, so a cap
    // below them refuses a read that holds them all.
    let cap = UNRELATED_UNITS / 2;
    let query = CompiledQuery::<()>::over(
        range(),
        format!(
            "SELECT kind, count() FROM ({}) GROUP BY kind ORDER BY kind \
             SETTINGS max_rows_in_join = {cap}, join_overflow_mode = 'throw'",
            unlinked_rows_sql()
        ),
        Vec::new(),
    );
    assert_eq!(
        ch.reading(tenant).fetch(&query),
        [
            "attempt_of\t1",
            "end_of\t1",
            "parent_tool_call\t1",
            "root_session\t1",
            "span_of\t1",
            "summary_of\t1",
            "tier_of\t1",
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn each_metric_counts_its_kinds_records_and_none_of_a_harness_without_its_setting() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_counts(&ch, tenant);
    let reader = ch.reading(tenant);
    let run = |id: &str, query: MetricQuery| {
        reader.fetch_rows(&metric_def(id).compile(&query).expect("compiles").query)
    };
    let start = "2026-01-01T00:00:00Z";
    let (cc, codex) = ("claude-code", "codex");

    // Every tool result is a sample, malformed ones too, and Codex, which has no such setting,
    // has no series.
    assert_eq!(
        run(
            "pipeline.redacted_tool_details",
            metric_query(range(), None, &[])
        ),
        [row(start, cc, 10, 6.0)]
    );
    assert_eq!(
        run(
            "pipeline.redacted_prompts",
            metric_query(range(), None, &[])
        ),
        [row(start, cc, 5, 1.0), row(start, codex, 3, 3.0)]
    );

    // Five requests less four bodies over the range; the bodies are no samples.
    let bodies = "pipeline.missing_request_bodies";
    assert_eq!(
        run(bodies, metric_query(range(), None, &[])),
        [row(start, cc, 5, 1.0)]
    );
    // Hourly, the second hour's one request less three bodies is floored at 0.
    let hourly = MetricQuery {
        group_by: Some(Box::new([column("harness")])),
        ..metric_query(range(), Some("1h"), &[])
    };
    assert_eq!(
        run(bodies, hourly),
        [
            row(start, cc, 4, 3.0),
            row("2026-01-01T01:00:00Z", cc, 1, 0.0)
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn body_logging_uses_the_sessions_window_even_across_hourly_batches() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let other = ch.new_tenant();
    let insert = |owner: TenantId, n, session, ts: &str, kind: &str, count: u32| {
        ch.run(
            &format!(
                "INSERT INTO core_pipeline_range (tenant_id, event_id, session_id, ts, stream, \
                 record_kind, mapped_count) VALUES \
                 ('{owner}', {}, {}, '{ts}', 'claude-code.otel', '{kind}', {count})",
                id(n),
                id(session),
            ),
            &[],
        );
    };
    // A lone completion exactly at the start has a body just outside the range.
    insert(tenant, 1, 1, "2025-12-31 23:59:59", "api_request_body", 1);
    insert(tenant, 2, 1, "2026-01-01 00:00:00", "api_request", 1);
    // One session crosses the hourly boundary, another has no body within an hour of
    // its newest request. A different tenant's body and a body at the end cannot mask it.
    insert(tenant, 3, 2, "2026-01-01 00:59:59", "api_request_body", 3);
    insert(tenant, 4, 2, "2026-01-01 01:00:01", "api_request", 3);
    insert(tenant, 5, 3, "2025-12-31 23:58:00", "api_request_body", 1);
    insert(tenant, 6, 3, "2026-01-01 01:01:00", "api_request", 2);
    insert(other, 7, 3, "2026-01-01 01:00:00", "api_request_body", 2);
    insert(tenant, 8, 3, "2026-01-01 02:00:00", "api_request_body", 1);
    let metric = "pipeline.requests_without_body_logging";
    let hourly = MetricQuery {
        group_by: Some(Box::new([column("harness")])),
        ..metric_query(range(), Some("1h"), &[])
    };
    assert_eq!(
        ch.reading(tenant)
            .fetch_rows(&metric_def(metric).compile(&hourly).expect("compiles").query),
        [
            row("2026-01-01T00:00:00Z", "claude-code", 1, 0.0),
            row("2026-01-01T01:00:00Z", "claude-code", 5, 2.0)
        ]
    );
    assert_eq!(
        totals(&ch, tenant, metric, &["harness"]),
        [row("2026-01-01T00:00:00Z", "claude-code", 6, 2.0)]
    );
}

#[test]
#[ignore = "needs the services"]
fn body_logging_checks_the_first_body_in_a_batch_at_the_cutoff() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    // Each session completes one request at :20. Only the first body batch spans
    // :25. The second starts exactly at the cutoff and the third falls after it.
    let insert = |session, first: &str, last: &str, count: u32| {
        ch.run(
            &format!(
                "INSERT INTO core_pipeline_range (tenant_id, event_id, session_id, ts, first_ts, \
                 stream, record_kind, mapped_count) VALUES \
                 ('{tenant}', {}, {}, '2026-01-01 00:20:00', NULL, 'claude-code.otel', 'api_request', 1), \
                 ('{tenant}', {}, {}, '{last}', {first}, 'claude-code.otel', 'api_request_body', {count})",
                id(session),
                id(session),
                id(session + 10),
                id(session),
            ),
            &[],
        );
    };
    let query = metric_query(
        TimeRange::new(at("2026-01-01T00:00:00Z"), at("2026-01-01T00:25:00Z")).expect("valid"),
        None,
        &[],
    );
    let compiled = metric_def("pipeline.requests_without_body_logging")
        .compile(&MetricQuery {
            group_by: Some(Box::new([column("harness")])),
            ..query
        })
        .expect("compiles");
    let check = |samples, missing| {
        assert_eq!(
            ch.reading(tenant).fetch_rows(&compiled.query),
            [row("2026-01-01T00:00:00Z", "claude-code", samples, missing)]
        );
    };
    insert(1, "'2026-01-01 00:10:00'", "2026-01-01 00:30:00", 2);
    insert(2, "'2026-01-01 00:25:00'", "2026-01-01 00:30:00", 2);
    insert(3, "'2026-01-01 00:26:00'", "2026-01-01 00:30:00", 2);
    insert(4, "'2026-01-01 00:10:00'", "2026-01-01 00:10:00", 1);
    check(4, 2.0);
    // Of batches written before first_ts, only a multi-record batch in the
    // cutoff hour could contain an earlier body.
    insert(5, "NULL", "2026-01-01 00:30:00", 2);
    insert(6, "NULL", "2026-01-01 00:30:00", 1);
    insert(7, "NULL", "2026-01-01 01:00:00", 2);
    check(7, 4.0);
}

/// Claude request durations, including an impossible duration and a call at the
/// excluded endpoint that shares the stale body's session.
fn write_body_logging_calls(ch: &ClickHouse, tenant: TenantId) {
    const CALLS: &str = "INSERT INTO core_llm_call_otel \
        (tenant_id, event_id, session_id, ts, stream, duration_ms) VALUES \
        ({tenant:UUID}, 'long', 'long', '2026-01-01 00:20:00', 'claude-code.otel', 7200000), \
        ({tenant:UUID}, 'stale', 'stale', '2026-01-01 00:20:00', 'claude-code.otel', 7200000), \
        ({tenant:UUID}, 'huge', 'huge', '2026-01-01 00:20:00', 'claude-code.otel', 18446744073709551615), \
        ({tenant:UUID}, 'early', 'pair', '2026-01-01 00:05:00', 'claude-code.otel', 3000000), \
        ({tenant:UUID}, 'later', 'pair', '2026-01-01 00:20:00', 'claude-code.otel', 1000), \
        ({tenant:UUID}, 'edge', 'edge', '2026-01-01 00:20:00.0009', 'claude-code.otel', 7200000), \
        ({tenant:UUID}, 'outside', 'stale', '2026-01-01 02:00:00', 'claude-code.otel', 13201001)";
    ch.run(CALLS, &[("tenant", tenant.to_string())]);
}

#[test]
#[ignore = "needs the services"]
fn body_logging_counts_requests_without_a_session_as_one_group_per_tenant() {
    const COUNTS: &str = "INSERT INTO core_pipeline_range \
        (tenant_id, event_id, session_id, ts, stream, record_kind, mapped_count) VALUES \
        ({tenant:UUID}, 'a', NULL, '2026-01-01 00:20:00', 'claude-code.otel', 'api_request', 2), \
        ({tenant:UUID}, 'b', 'named', '2026-01-01 00:20:00', 'claude-code.otel', 'api_request', 1), \
        ({tenant:UUID}, 'c', 'long', '2025-12-31 22:20:00', 'claude-code.otel', 'api_request_body', 1), \
        ({other:UUID}, 'd', NULL, '2026-01-01 00:19:00', 'claude-code.otel', 'api_request_body', 1)";
    const BODY: &str = "INSERT INTO core_pipeline_range \
        (tenant_id, event_id, session_id, ts, stream, record_kind, mapped_count) VALUES \
        ({tenant:UUID}, 'e', NULL, '2026-01-01 00:19:00', 'claude-code.otel', 'api_request_body', 1)";
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let owners = [
        ("tenant", tenant.to_string()),
        ("other", ch.new_tenant().to_string()),
    ];
    let metric = "pipeline.requests_without_body_logging";
    let check = |missing| {
        assert_eq!(
            totals(&ch, tenant, metric, &["harness"]),
            [row("2026-01-01T00:00:00Z", "claude-code", 3, missing)]
        );
    };

    // The long call keeps the earlier-body lookup nonempty for requests without a session.
    write_body_logging_calls(&ch, tenant);
    ch.run(COUNTS, &owners);
    check(3.0);

    // A body without a session clears only the two requests in the same group.
    ch.run(BODY, &[("tenant", tenant.to_string())]);
    check(1.0);
}

#[test]
#[ignore = "needs the services"]
fn body_logging_checks_when_long_requests_started() {
    const OTHER_CALL: &str = "INSERT INTO core_llm_call_otel (tenant_id, event_id, session_id, ts, stream, duration_ms) \
         VALUES ({other:UUID}, 'other', 'stale', '2026-01-01 00:20:00', 'claude-code.otel', 7201001)";
    const SESSION_COUNTS: &str = "INSERT INTO core_pipeline_range \
         (tenant_id, event_id, session_id, ts, stream, record_kind, mapped_count) VALUES \
         ({tenant:UUID}, 'a', 'long', '2026-01-01 00:20:00', 'claude-code.otel', 'api_request', 1), \
         ({tenant:UUID}, 'b', 'stale', '2026-01-01 00:20:00', 'claude-code.otel', 'api_request', 1), \
         ({tenant:UUID}, 'c', 'huge', '2026-01-01 00:20:00', 'claude-code.otel', 'api_request', 1), \
         ({tenant:UUID}, 'd', 'pair', '2026-01-01 00:20:00', 'claude-code.otel', 'api_request', 2), \
         ({tenant:UUID}, 'e', 'edge', '2026-01-01 00:20:00.0009', 'claude-code.otel', 'api_request', 1), \
         ({other:UUID}, 'f', 'stale', '2025-12-31 22:20:00', 'claude-code.otel', 'api_request_body', 1), \
         ({tenant:UUID}, 'g', 'stale', '2025-12-31 22:19:58.999', 'claude-code.otel', 'api_request_body', 1), \
         ({tenant:UUID}, 'h', 'huge', '2025-12-31 22:20:00', 'claude-code.otel', 'api_request_body', 1), \
         ({tenant:UUID}, 'i', 'edge', '2025-12-31 22:19:59.0001', 'claude-code.otel', 'api_request_body', 1)";
    const BODIES: &str = "INSERT INTO core_pipeline_range \
         (tenant_id, event_id, session_id, ts, stream, record_kind, mapped_count) VALUES \
         ({tenant:UUID}, 'j', 'long', '2025-12-31 22:19:59.900', 'claude-code.otel', 'api_request_body', 1), \
         ({tenant:UUID}, 'k', 'pair', '2025-12-31 23:14:59', 'claude-code.otel', 'api_request_body', 1)";

    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let owners = [
        ("tenant", tenant.to_string()),
        ("other", ch.new_tenant().to_string()),
    ];
    let metric = "pipeline.requests_without_body_logging";
    let check = |missing| {
        assert_eq!(
            totals(&ch, tenant, metric, &["harness"]),
            [row("2026-01-01T00:00:00Z", "claude-code", 6, missing)]
        );
    };
    // Neither another tenant's duration nor its body should excuse this tenant's stale
    // body. Even 800 microseconds outside the allowance is too far.
    write_body_logging_calls(&ch, tenant);
    ch.run(OTHER_CALL, &owners);
    ch.run(SESSION_COUNTS, &owners);
    check(6.0);

    // One body is 100 ms early. The other is exactly one second early,
    // before the lookback for the later of the two requests in that session.
    ch.run(BODIES, &owners);
    check(3.0);
}

/// `id` over [`range`] for `tenant`, as totals grouped by `group_by`.
fn totals(ch: &ClickHouse, tenant: TenantId, id: &str, group_by: &[&str]) -> Vec<MetricRow> {
    ch.reading(tenant).fetch_rows(
        &metric_def(id)
            .compile(&grouped(group_by))
            .expect("compiles")
            .query,
    )
}

#[test]
#[ignore = "needs the services"]
fn a_disk_reads_its_least_free_space_and_a_queue_its_fullest_size() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_points(&ch, tenant);
    // Never the reading at the range's end.
    assert_eq!(
        totals(
            &ch,
            tenant,
            "pipeline.agent_state_disk_free_bytes",
            &["host"]
        ),
        [
            totals_row(&[Some(OTHER_HOST)], 1, &[Some(9e9)]),
            totals_row(&[Some(HOST)], 3, &[Some(2e9)]),
        ]
    );
    assert_eq!(
        totals(&ch, tenant, "pipeline.data_disk_free_bytes", &["host"]),
        [totals_row(&[Some(HOST)], 2, &[Some(1.5e9)])]
    );
    assert_eq!(
        totals(&ch, tenant, "pipeline.collector_queue_size", &["data_type"]),
        [
            totals_row(&[Some("logs")], 2, &[Some(85.0)]),
            totals_row(&[Some("metrics")], 1, &[Some(3.0)]),
            totals_row(&[Some("traces")], 1, &[Some(7.0)]),
        ]
    );
    assert_eq!(
        totals(&ch, tenant, "pipeline.collector_queue_size", &[]),
        [totals_row(&[], 4, &[Some(85.0)])]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_drop_counts_its_series_increase_and_a_restart_counts_from_zero() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_points(&ch, tenant);
    // `too_large`: 5 less the 2 before the range, then 1 more, then 1 and 3 more after the
    // restart, and the other host's 1 since its run started. `state_disk_full`: 3 since the run
    // started, which its first point counts.
    assert_eq!(
        totals(&ch, tenant, "pipeline.agent_dropped_records", &["reason"]),
        [
            totals_row(&[Some("state_disk_full")], 1, &[Some(3.0)]),
            totals_row(&[Some("too_large")], 5, &[Some(9.0)]),
        ]
    );
    let hourly = MetricQuery {
        group_by: Some(Box::new([])),
        ..metric_query(range(), Some("1h"), &[("reason", "too_large")])
    };
    assert_eq!(
        ch.reading(tenant).fetch_rows(
            &metric_def("pipeline.agent_dropped_records")
                .compile(&hourly)
                .expect("compiles")
                .query
        ),
        [
            MetricRow {
                start: at("2026-01-01T00:00:00Z"),
                dimensions: Box::new([]),
                samples: 4,
                values: Box::new([Some(6.0)]),
            },
            MetricRow {
                start: at("2026-01-01T01:00:00Z"),
                dimensions: Box::new([]),
                samples: 1,
                values: Box::new([Some(3.0)]),
            },
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_held_record_counts_its_series_increase_by_host() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_points(&ch, tenant);
    // [`HOST`]: 2 less the 1 before the range, then 1 after the restart. [`OTHER_HOST`]: 1 since
    // its run started.
    assert_eq!(
        totals(&ch, tenant, "pipeline.agent_held_records", &["host"]),
        [
            totals_row(&[Some(OTHER_HOST)], 1, &[Some(1.0)]),
            totals_row(&[Some(HOST)], 2, &[Some(2.0)]),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn tagged_and_suppressed_values_count_their_series_increase_by_rule() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_points(&ch, tenant);
    // `github-pat`: 5 less the 2 before the range, then 4 more. `generic-api-key`: 3 since the
    // run started.
    assert_eq!(
        totals(&ch, tenant, "pipeline.agent_tagged_values", &["rule"]),
        [
            totals_row(&[Some("generic-api-key")], 1, &[Some(3.0)]),
            totals_row(&[Some("github-pat")], 2, &[Some(7.0)]),
        ]
    );
    assert_eq!(
        totals(&ch, tenant, "pipeline.agent_suppressed_values", &["rule"]),
        [totals_row(&[Some("generic-api-key")], 1, &[Some(4.0)])]
    );
}

#[test]
#[ignore = "needs the services"]
fn distinct_tagged_values_read_the_most_each_host_reached() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_points(&ch, tenant);
    assert_eq!(
        totals(
            &ch,
            tenant,
            "pipeline.agent_distinct_tagged_values",
            &["host"]
        ),
        [
            totals_row(&[Some(OTHER_HOST)], 1, &[Some(3.0)]),
            totals_row(&[Some(HOST)], 3, &[Some(2.0)]),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_refusal_counts_its_series_increase_by_signal() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_points(&ch, tenant);
    // Logs: 5 less the 2 before the range, then 4 more. Metrics: 4 since the run started.
    assert_eq!(
        totals(&ch, tenant, "pipeline.agent_refusals", &["signal"]),
        [
            totals_row(&[Some("logs")], 2, &[Some(7.0)]),
            totals_row(&[Some("metrics")], 1, &[Some(4.0)]),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_loop_reads_its_most_failed_passes_and_clickhouse_its_largest_shares_of_its_caps() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_points(&ch, tenant);
    assert_eq!(
        totals(&ch, tenant, "pipeline.loop_failures", &["loop"]),
        [
            totals_row(&[Some(LOGS_CURSOR)], 2, &[Some(3.0)]),
            totals_row(&[Some(CALLS_CURSOR)], 1, &[Some(0.0)]),
        ]
    );
    // 3 of 4 GB, then 1 of 4; a report without the cap reads as none.
    assert_eq!(
        totals(&ch, tenant, "pipeline.clickhouse_memory_share", &[]),
        [totals_row(&[], 2, &[Some(0.75)])]
    );
    // 6 of 30 GB, then 15 of 30, half the cap; a report without the cap reads as none.
    assert_eq!(
        totals(&ch, tenant, "pipeline.clickhouse_patch_share", &[]),
        [totals_row(&[], 2, &[Some(0.5)])]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_part_reads_its_mean_cores_its_most_memory_and_limit_and_its_unread_reports() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_points(&ch, tenant);
    assert_eq!(
        totals(&ch, tenant, "pipeline.part_cpu", &["part"]),
        [
            totals_row(&[Some("clickhouse")], 1, &[Some(1.5)]),
            totals_row(&[Some("scry")], 2, &[Some(0.5)]),
        ]
    );
    // A container's limit is a sample of its own; scry and the collector have none.
    assert_eq!(
        totals(&ch, tenant, "pipeline.part_memory", &["part"]),
        [
            totals_row(&[Some("clickhouse")], 2, &[Some(2e9), Some(4e9)]),
            totals_row(&[Some("collector")], 1, &[Some(5e7), None]),
            totals_row(&[Some("scry")], 2, &[Some(3e8), None]),
        ]
    );
    assert_eq!(
        totals(&ch, tenant, "pipeline.part_unread", &["part", "reason"]),
        [
            totals_row(&[Some("collector"), Some("not_running")], 1, &[Some(1.0)]),
            totals_row(&[Some("postgres"), Some("no_cgroup")], 2, &[Some(2.0)]),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_store_reads_its_most_bytes_by_layer_and_its_parts_merges_and_connections() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_points(&ch, tenant);
    assert_eq!(
        totals(&ch, tenant, "pipeline.store_disk", &["store", "layer"]),
        [
            totals_row(&[Some("clickhouse"), Some("content")], 1, &[Some(2e9)]),
            totals_row(&[Some("clickhouse"), Some("core")], 1, &[Some(1e9)]),
            totals_row(&[Some("clickhouse"), Some("raw")], 2, &[Some(6e9)]),
            totals_row(&[Some("postgres"), None], 1, &[Some(3e8)]),
        ]
    );
    assert_eq!(
        totals(&ch, tenant, "pipeline.clickhouse_parts", &[]),
        [totals_row(&[], 4, &[Some(150.0), Some(2.0)])]
    );
    assert_eq!(
        totals(&ch, tenant, "pipeline.postgres_pool", &[]),
        [totals_row(&[], 4, &[Some(7.0), Some(20.0)])]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_collector_export_failure_counts_its_series_increase_by_signal() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_points(&ch, tenant);
    // Logs: 5 less the 2 before the range, then 1 more. Metric points and spans: 1 and 3 since
    // the collector started.
    assert_eq!(
        totals(
            &ch,
            tenant,
            "pipeline.collector_export_failures",
            &["signal"]
        ),
        [
            totals_row(&[Some("logs")], 2, &[Some(4.0)]),
            totals_row(&[Some("metrics")], 1, &[Some(1.0)]),
            totals_row(&[Some("spans")], 1, &[Some(3.0)]),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn ingest_lag_reads_its_worst_report_and_adds_its_records() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_points(&ch, tenant);
    // Each report's three points are samples of their own.
    assert_eq!(
        totals(&ch, tenant, "pipeline.ingest_lag", &["stream", "table"]),
        [
            totals_row(
                &[Some(CLAUDE_LOGS.0), Some(CLAUDE_LOGS.1)],
                6,
                &[Some(120.0), Some(1500.0), Some(50.0)]
            ),
            totals_row(
                &[Some(CLAUDE_TRACES.0), Some(CLAUDE_TRACES.1)],
                3,
                &[Some(300.0), Some(500.0), Some(2.0)]
            ),
            totals_row(
                &[Some(CODEX_LOGS.0), Some(CODEX_LOGS.1)],
                3,
                &[Some(50.0), Some(70.0), Some(5.0)]
            ),
        ]
    );
    // With no group-by, the worst across streams and tables.
    assert_eq!(
        totals(&ch, tenant, "pipeline.ingest_lag", &[]),
        [totals_row(
            &[],
            12,
            &[Some(300.0), Some(1500.0), Some(57.0)]
        )]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_drop_reads_one_earlier_point_of_a_series_however_long_it_ran() {
    // A series that reported its cumulative count every 10 s for about 230 days before the
    // range, then 3 more drops in it: read within the test user's memory cap. A database of the
    // test's own drops its rows when the test ends.
    const EARLIER_POINTS: u32 = 2_000_000;
    let tenant: TenantId = format!("{:032x}", random()).parse().expect("a UUID");
    let database = DedicatedDatabase::new("drop-history");
    let ch = ClickHouse::migrated((*database).clone(), &[core_migrations()], tenant);
    let (start, before_range) = ("2025-05-01 00:00:00", "2025-12-31 23:59:50");
    ch.run(
        &format!(
            "INSERT INTO core_scry_metric (tenant_id, event_id, ts, host, stream, metric, \
             temporality, is_monotonic, series_start, value, metric_attributes) \
             SELECT '{tenant}', unhex(leftPad(hex(number + 1000), 32, '0')), \
                toDateTime64('{before_range}', 9, 'UTC') - toIntervalSecond(10 * number), \
                '{HOST}', 'scry.agent', '{DROPPED}', 'cumulative', true, '{start}', \
                {EARLIER_POINTS} - number, map('reason', 'too_large') \
             FROM numbers({EARLIER_POINTS})"
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_scry_metric (tenant_id, event_id, ts, host, stream, metric, \
             temporality, is_monotonic, series_start, value, metric_attributes) VALUES \
             ('{tenant}', {}, '2026-01-01 00:00:10', '{HOST}', 'scry.agent', '{DROPPED}', \
              'cumulative', true, '{start}', {}, map('reason', 'too_large'))",
            id(1),
            EARLIER_POINTS + 3
        ),
        &[],
    );
    assert_eq!(
        totals(&ch, tenant, "pipeline.agent_dropped_records", &["reason"]),
        [totals_row(&[Some("too_large")], 1, &[Some(3.0)])]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_compaction_counts_when_no_otel_call_came_since_its_sessions_previous_one() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_compactions(&ch, tenant);
    // Session 90's third compaction, sessions 91's and 92's in range, and session 94's second,
    // whose session's call came before its first; never session 90's second, session 95's
    // first, session 96's in range, whose call came before the range, the Codex one or the one
    // after the range.
    assert_eq!(
        totals(
            &ch,
            tenant,
            "pipeline.compactions_without_otel_call",
            &["harness", "harness_version"]
        ),
        [
            totals_row(&[Some("claude-code"), Some("2.1.318")], 2, &[Some(2.0)]),
            totals_row(&[Some("claude-code"), Some("2.1.320")], 2, &[Some(2.0)]),
        ]
    );
}

/// A metric with the fixture that writes its rows and what its plan must show.
struct Fixture {
    id: &'static str,
    write: fn(&ClickHouse, TenantId),
    pushdown: Pushdown,
}

/// A metric over the range counts, which it reads alone, by when they were counted.
const fn over_counts(id: &'static str) -> Fixture {
    Fixture {
        id,
        write: write_counts,
        pushdown: Pushdown {
            reads: &[("core_pipeline_range", Bound::SkipIndex("ts_idx"))],
            tenant_only: &[],
            filter: Some(Filter {
                dimension: "harness",
                value: "claude-code",
                column: "harness",
            }),
        },
    }
}

/// A gauge of scry's own points, which it reads by the range alone, filtered to the value
/// `value` of `dimension`, which it reads from `column`.
const fn over_points(
    id: &'static str,
    dimension: &'static str,
    value: &'static str,
    column: &'static str,
) -> Fixture {
    Fixture {
        id,
        write: write_points,
        pushdown: Pushdown {
            reads: &[("core_scry_metric", Bound::Range)],
            tenant_only: &[],
            filter: Some(Filter {
                dimension,
                value,
                column,
            }),
        },
    }
}

/// A count over a cumulative sum of scry's own points, read by the range and its series' earlier
/// points by the metric.
const fn over_counter(id: &'static str) -> Fixture {
    Fixture {
        id,
        write: write_points,
        pushdown: Pushdown {
            // The points in range, and the earlier points of their series by the metric, since a
            // series can start any time before the range.
            reads: &[
                ("core_scry_metric", Bound::Range),
                ("core_scry_metric", Bound::Key("metric")),
            ],
            tenant_only: &[],
            // A filter on the attribute stops at the window that takes each point's previous
            // one, so it reaches neither read; both are bounded by the range or the metric all
            // the same.
            filter: None,
        },
    }
}

/// A fixture for every metric the feature defines.
static FIXTURES: [Fixture; 34] = [
    over_counts("pipeline.record_outcomes"),
    over_counts("pipeline.unmapped"),
    over_counts("pipeline.malformed"),
    Fixture {
        id: "pipeline.orphan_forks",
        write: write_sessions,
        pushdown: Pushdown {
            // The forks in range, and their originals by key, since one can start any time
            // before its fork.
            reads: &[
                ("core_session", Bound::Range),
                ("core_session", Bound::Key("event_id")),
            ],
            tenant_only: &[],
            filter: None,
        },
    },
    Fixture {
        id: "pipeline.calls_without_otel_facet",
        write: write_calls,
        pushdown: Pushdown {
            // The calls in range, Claude Code's facets by their call, and Codex's facets by their
            // calls' sessions.
            reads: &[
                ("core_llm_call", Bound::Range),
                ("core_llm_call_otel", Bound::Key("event_id")),
                ("core_llm_call_otel", Bound::Key("session_id")),
            ],
            tenant_only: &[],
            filter: Some(Filter {
                dimension: "harness",
                value: "claude-code",
                column: "stream",
            }),
        },
    },
    Fixture {
        id: "pipeline.unlinked_rows",
        write: write_unlinked_rows,
        pushdown: Pushdown {
            // Each kind's expected rows in range; the calls that name an attempt by the
            // attempts' sessions, and the waits under an end's id by the ends' ids.
            reads: &[
                ("core_session", Bound::Range),
                ("core_claude_code_api_request", Bound::Range),
                ("core_llm_call", Bound::Range),
                ("core_llm_call", Bound::Key("session_id")),
                ("core_codex_llm_call_span", Bound::Range),
                ("core_llm_call_otel", Bound::Range),
                ("core_tool_call", Bound::Range),
                ("core_wait", Bound::Range),
                ("core_wait", Bound::SkipIndex("event_id_idx")),
                ("core_wait_end", Bound::Range),
                ("core_link", Bound::Key("unit")),
            ],
            // A row's link sits in a unit its linker chose, which the row needn't name, so the
            // units are found by a read of the tenant's links by child.
            tenant_only: &["core_link"],
            filter: None,
        },
    },
    Fixture {
        id: "pipeline.unresolved_tail_hashes",
        write: write_unresolved_tail_hashes,
        pushdown: Pushdown {
            // The requests in range, then by their sessions the messages and the blobs' facts,
            // and the run-hash links by those sessions' turns.
            reads: &[
                ("core_claude_code_api_request", Bound::Range),
                ("core_message", Bound::Key("session_id")),
                ("core_link", Bound::Key("unit")),
                ("core_claude_code_request_part", Bound::Key("session_id")),
            ],
            tenant_only: &[],
            filter: None,
        },
    },
    Fixture {
        id: "pipeline.unrecorded_requests",
        write: write_unrecorded_requests,
        pushdown: Pushdown {
            // The calls in range, then by their sessions the records and the forks.
            reads: &[
                ("core_llm_call", Bound::Range),
                ("core_claude_code_api_request", Bound::Key("session_id")),
                ("core_session", Bound::Key("event_id")),
            ],
            tenant_only: &[],
            filter: None,
        },
    },
    Fixture {
        id: "pipeline.raw_line_read_fallbacks",
        write: write_raw_line_read_fallbacks,
        pushdown: Pushdown {
            // The messages in range, and the links by their turns.
            reads: &[
                ("core_message", Bound::Range),
                ("core_link", Bound::Key("unit")),
            ],
            tenant_only: &[],
            filter: None,
        },
    },
    Fixture {
        id: "pipeline.compactions_without_otel_call",
        write: write_compactions,
        pushdown: Pushdown {
            // The sessions that compacted in range, then by those sessions their compactions,
            // since the previous one can come any time before, and their OTel calls.
            reads: &[
                ("core_compaction", Bound::Range),
                ("core_compaction", Bound::Key("session_id")),
                ("core_llm_call", Bound::Key("session_id")),
            ],
            tenant_only: &[],
            // A version filter stops at the window that takes each compaction's previous one, so
            // it reaches no read; every read is bounded by the range or the sessions all the same.
            filter: None,
        },
    },
    over_counts("pipeline.redacted_tool_details"),
    over_counts("pipeline.redacted_prompts"),
    over_counts("pipeline.missing_request_bodies"),
    {
        let counts = over_counts("pipeline.requests_without_body_logging");
        Fixture {
            write: |ch, tenant| {
                write_counts(ch, tenant);
                write_body_logging_calls(ch, tenant);
            },
            pushdown: Pushdown {
                reads: &[
                    ("core_pipeline_range", Bound::SkipIndex("ts_idx")),
                    ("core_llm_call_otel", Bound::Range),
                ],
                ..counts.pushdown
            },
            ..counts
        }
    },
    over_points("pipeline.agent_state_disk_free_bytes", "host", HOST, "host"),
    over_counter("pipeline.agent_dropped_records"),
    over_counter("pipeline.agent_held_records"),
    over_counter("pipeline.agent_refusals"),
    over_counter("pipeline.agent_tagged_values"),
    over_points(
        "pipeline.agent_distinct_tagged_values",
        "rule",
        "github-pat",
        "rule",
    ),
    over_counter("pipeline.agent_suppressed_values"),
    over_points("pipeline.data_disk_free_bytes", "host", HOST, "host"),
    over_points(
        "pipeline.collector_queue_size",
        "data_type",
        "logs",
        "data_type",
    ),
    over_points("pipeline.loop_failures", "loop", LOGS_CURSOR, "loop"),
    over_points("pipeline.clickhouse_memory_share", "host", HOST, "host"),
    over_points("pipeline.clickhouse_patch_share", "host", HOST, "host"),
    over_points("pipeline.part_cpu", "part", "scry", "part"),
    over_points("pipeline.part_memory", "part", "scry", "part"),
    over_points("pipeline.part_unread", "reason", "no_cgroup", "reason"),
    over_points("pipeline.store_disk", "host", HOST, "host"),
    over_points("pipeline.clickhouse_parts", "host", HOST, "host"),
    over_points("pipeline.postgres_pool", "host", HOST, "host"),
    over_counter("pipeline.collector_export_failures"),
    over_points(
        "pipeline.ingest_lag",
        "stream",
        "claude-code.otel",
        "stream",
    ),
];

#[test]
fn every_metric_has_a_fixture() {
    let defined: Vec<String> = scry_feature_pipeline_health::metrics()
        .map(|def| def.id.to_string())
        .collect();
    let fixtures: Vec<&str> = FIXTURES.iter().map(|fixture| fixture.id).collect();
    assert_eq!(defined, fixtures);
}

#[test]
#[ignore = "needs the services"]
fn every_metric_outputs_the_types_its_definition_declares() {
    let ch = ClickHouse::connect();
    for def in scry_feature_pipeline_health::metrics() {
        assert_column_types(&ch, &def);
    }
}

#[test]
#[ignore = "needs the services"]
fn every_metric_adds_up_across_dimensions_and_buckets() {
    let ch = ClickHouse::connect();
    for fixture in &FIXTURES {
        let tenant = ch.new_tenant();
        (fixture.write)(&ch, tenant);
        assert_additive(&ch, &metric_def(fixture.id), tenant, range());
    }
}

#[test]
#[ignore = "needs the services"]
fn every_metric_limits_each_read_and_filters_its_samples_read() {
    let fixtures: Vec<_> = FIXTURES
        .iter()
        .map(|fixture| (metric_def(fixture.id), fixture))
        .collect();
    let metrics: Vec<_> = fixtures
        .iter()
        .map(|(def, fixture)| MetricPushdown {
            def,
            write: fixture.write,
            pushdown: &fixture.pushdown,
            read_count: ReadCount::Any,
        })
        .collect();
    assert_filters_reach_the_reads(&[core_migrations()], &metrics);
}

#[test]
#[ignore = "needs the services"]
fn every_metric_reads_only_its_tenant() {
    let fixtures: Vec<_> = FIXTURES
        .iter()
        .map(|fixture| (metric_def(fixture.id), fixture))
        .collect();
    let metrics: Vec<_> = fixtures
        .iter()
        .map(|(def, fixture)| MetricFixture {
            def,
            write: fixture.write,
        })
        .collect();
    assert_metrics_read_only_their_tenant(&[core_migrations()], range(), &metrics);
}
