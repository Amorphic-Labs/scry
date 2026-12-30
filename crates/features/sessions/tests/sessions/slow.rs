//! Canonical slow classification from synthetic, versioned stored facts.

use scry_feature_sessions::{SlowTagRow, slow_tags};
use scry_query::{CALL_LINES_CONSUMER, CALL_LINES_VERSION};

use super::*;

/// Stores one session's model timings and steps; display spans deliberately last one second.
fn store_models(
    ch: &ClickHouse,
    tenant: TenantId,
    session_n: u32,
    ts: &str,
    calls: &[(u32, &str, &str, Option<u64>)],
) {
    let ts_ns = chrono::NaiveDateTime::parse_from_str(ts, "%Y-%m-%d %H:%M:%S")
        .expect("a fixture time")
        .and_utc()
        .timestamp_nanos_opt()
        .expect("a supported fixture time");
    let mut params = vec![("slow_ts_ns".to_owned(), ts_ns.to_string())];
    let mut lines = Vec::new();
    let mut steps = Vec::new();
    for (index, &(n, stream, model, duration)) in calls.iter().enumerate() {
        params.extend([
            (format!("slow_call_{index}"), event(n).to_string()),
            (format!("slow_stream_{index}"), stream.to_owned()),
            (format!("slow_model_{index}"), model.to_owned()),
            (
                format!("slow_has_duration_{index}"),
                duration.is_some().to_string(),
            ),
            (
                format!("slow_duration_ms_{index}"),
                duration.unwrap_or_default().to_string(),
            ),
        ]);
        lines.push(format!(
            "({{tenant_id:UUID}}, unhex({{session:String}}), unhex({{slow_call_{index}:String}}), \
             1, {{linker_version:UInt32}}, {{generation:UInt64}}, \
             fromUnixTimestamp64Nano({{slow_ts_ns:Int64}}, 'UTC'), {{slow_stream_{index}:String}}, \
             {{slow_model_{index}:String}}, if({{slow_has_duration_{index}:Bool}}, \
                toNullable({{slow_duration_ms_{index}:UInt64}}), NULL))"
        ));
        steps.push(format!(
            "({{tenant_id:UUID}}, unhex({{session:String}}), {{linker_version:UInt32}}, \
             {{generation:UInt64}}, unhex({{slow_call_{index}:String}}), \
             fromUnixTimestamp64Nano({{slow_ts_ns:Int64}}, 'UTC'), {{slow_stream_{index}:String}}, \
             'llm_call', fromUnixTimestamp64Nano({{slow_ts_ns:Int64}}, 'UTC') - INTERVAL 1 SECOND, \
             fromUnixTimestamp64Nano({{slow_ts_ns:Int64}}, 'UTC'), 'unknown', 0)"
        ));
    }
    let params: Vec<_> = params
        .iter()
        .map(|(name, value)| (name.as_str(), value.clone()))
        .collect();
    let lines = lines.join(", ");
    ch.store_session_batch(
        tenant,
        session(session_n),
        (CALL_LINES_CONSUMER, CALL_LINES_VERSION),
        &format!(
            "INSERT INTO core_llm_call_line (tenant_id, session_id, llm_call_id, line, \
             linker_version, generation, ts, stream, call_model, duration_ms) VALUES {lines}"
        ),
        &params,
    );
    let steps = steps.join(", ");
    ch.store_session_batch(
        tenant,
        session(session_n),
        (SESSION_STEPS_CONSUMER, SESSION_STEPS_VERSION),
        &format!(
            "INSERT INTO core_session_step (tenant_id, session_id, linker_version, generation, \
             event_id, ts, stream, kind, start, end, status, failed_attempt_count) VALUES {steps}"
        ),
        &params,
    );
}

fn tags(ch: &ClickHouse, tenant: TenantId, session_n: u32) -> Vec<SlowTagRow> {
    ch.reading(tenant)
        .fetch_rows(&slow_tags(tenant, session(session_n)))
}

#[test]
#[ignore = "needs the services"]
fn model_slow_tags_use_other_sessions_canonical_timings_across_harnesses() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let baselines: Vec<_> = (0..20)
        .flat_map(|n| {
            let stream = if n < 10 {
                "claude-code.transcript"
            } else {
                "codex.rollout"
            };
            [
                (9000 + n, stream, "shared'quoted", Some(100)),
                (9100 + n, stream, "zero", Some(0)),
            ]
        })
        .chain((0..19).map(|n| (9200 + n, "codex.rollout", "sparse", Some(1))))
        .collect();
    store_models(&ch, tenant, 90, "2026-10-31 12:00:00", &baselines);
    let edge: Vec<_> = (0..20)
        .map(|n| (8900 + n, "codex.rollout", "edge", Some(100)))
        .collect();
    store_models(&ch, tenant, 89, "2026-10-25 00:00:00", &edge);
    let old: Vec<_> = (0..20)
        .map(|n| (8800 + n, "codex.rollout", "old", Some(1)))
        .collect();
    store_models(&ch, tenant, 88, "2026-10-24 23:59:59", &old);
    store_models(
        &ch,
        tenant,
        91,
        "2026-11-01 00:00:00",
        &[
            (9300, "codex.rollout", "shared'quoted", Some(100)),
            (9301, "claude-code.transcript", "shared'quoted", Some(101)),
            (9302, "claude-code.transcript", "zero", Some(0)),
            (9303, "claude-code.transcript", "sparse", Some(100)),
            (9304, "claude-code.transcript", "shared'quoted", None),
            (9305, "claude-code.transcript", "missing", Some(100)),
            (9306, "codex.rollout", "edge", Some(101)),
            (9307, "codex.rollout", "old", Some(101)),
        ],
    );
    ch.store_slow_thresholds(tenant);
    let steps = ch.fetch_rows(&step_page(tenant, session(91), None, 10));
    assert_eq!(steps.len(), 8);
    assert_eq!(steps[0].start, at("2026-10-31T23:59:59Z"));
    let expected: Vec<_> = [
        (9300, 100.0, 0),
        (9301, 100.0, 1),
        (9302, 0.0, 0),
        (9306, 100.0, 1),
    ]
    .map(|(n, threshold_ms, is_slow)| SlowTagRow {
        id: event(n),
        day: at("2026-11-01T00:00:00Z").date_naive(),
        threshold_ms,
        samples: 20,
        is_slow,
    })
    .into();
    // Displayed spans start the day before, and cannot move the baseline to it.
    assert_eq!(tags(&ch, tenant, 91), expected);
    // Another session's read tags only its own calls, and none of them has a baseline on its day.
    assert_eq!(tags(&ch, tenant, 90), []);
    // A newer empty baseline batch hides the old population from the day's next thresholds.
    ch.store_session_batch(
        tenant,
        session(90),
        (CALL_LINES_CONSUMER, CALL_LINES_VERSION),
        "SELECT 1",
        &[],
    );
    ch.store_session_batch(
        tenant,
        session(89),
        (CALL_LINES_CONSUMER, CALL_LINES_VERSION),
        "SELECT 1",
        &[],
    );
    ch.store_slow_thresholds(tenant);
    assert_eq!(tags(&ch, tenant, 91), []);
}

#[test]
#[ignore = "needs the services"]
fn model_slow_tags_keep_tenants_and_empty_current_headers_apart() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let other = ch.new_tenant();
    let baseline: Vec<_> = (0..20)
        .map(|n| (9400 + n, "codex.rollout", "same", Some(100)))
        .collect();
    store_models(&ch, other, 94, "2026-10-31 12:00:00", &baseline);
    store_models(
        &ch,
        tenant,
        95,
        "2026-11-01 00:00:00",
        &[(9500, "codex.rollout", "same", Some(101))],
    );
    ch.store_slow_thresholds(tenant);
    ch.store_slow_thresholds(other);
    assert_eq!(
        tags(&ch, tenant, 95),
        [],
        "another tenant's baseline is unavailable"
    );
    store_models(&ch, tenant, 94, "2026-10-31 12:00:00", &baseline);
    store_models(
        &ch,
        other,
        95,
        "2026-11-01 00:00:00",
        &[(9500, "codex.rollout", "same", Some(0))],
    );
    ch.store_slow_thresholds(tenant);
    ch.store_slow_thresholds(other);
    let tag = tags(&ch, tenant, 95);
    assert_eq!(tag.len(), 1);
    assert_eq!(
        (tag[0].threshold_ms, tag[0].samples, tag[0].is_slow),
        (100.0, 20, 1)
    );
    // The step batch can still exist after the independent call-line consumer removes its rows.
    ch.store_session_batch(
        tenant,
        session(95),
        (CALL_LINES_CONSUMER, CALL_LINES_VERSION),
        "SELECT 1",
        &[],
    );
    assert_eq!(tags(&ch, tenant, 95), []);
    ch.store_session_batch(
        tenant,
        session(95),
        (SESSION_STEPS_CONSUMER, SESSION_STEPS_VERSION),
        "SELECT 1",
        &[],
    );
    assert_eq!(ch.fetch_rows(&step_page(tenant, session(95), None, 10)), []);
}

fn store_tool_baseline(
    ch: &ClickHouse,
    tenant: TenantId,
    stream: &str,
    name: &str,
    first_id: u32,
    count: u32,
    duration_ms: u64,
) {
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "bound ClickHouse placeholders, not Rust formatting arguments"
    )]
    ch.run(
        "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, \
             start_time, end_time, name, kind, status) SELECT {slow_tenant:UUID}, \
             toFixedString(unhex(leftPad(hex(number + {slow_first:UInt32}), 32, '0')), 16), \
             t, {slow_stream:String}, unhex({slow_session:String}), t, \
             t + toIntervalMillisecond({slow_duration_ms:UInt64}), {slow_name:String}, \
             'builtin', 'unknown' FROM numbers({slow_count:UInt32}) AS sequence CROSS JOIN \
             (SELECT toDateTime64('2026-10-31 12:00:00', 9, 'UTC') AS t) AS clock",
        &[
            ("slow_tenant", tenant.to_string()),
            ("slow_first", first_id.to_string()),
            ("slow_stream", stream.to_owned()),
            ("slow_session", session(96).to_string()),
            ("slow_duration_ms", duration_ms.to_string()),
            ("slow_name", name.to_owned()),
            ("slow_count", count.to_string()),
        ],
    );
}

fn store_evaluated_tools(ch: &ClickHouse, tenant: TenantId) {
    for (n, name, end_ms) in [
        (9900, "Bash'quoted", Some(2000)),
        (9901, "Bash'quoted", Some(500)),
        (9902, "Read", Some(2500)),
        (9903, "Bash'quoted", None),
    ] {
        #[expect(
            clippy::literal_string_with_formatting_args,
            reason = "bound ClickHouse placeholders, not Rust formatting arguments"
        )]
        ch.run(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, start_time, \
             end_time, name, kind, status) SELECT {slow_tenant:UUID}, unhex({slow_call:String}), \
             t, 'claude-code.transcript', unhex({slow_session:String}), t, \
             if({slow_has_end:Bool}, t + toIntervalMillisecond({slow_end_ms:UInt64}), NULL), \
             {slow_name:String}, 'builtin', 'unknown' FROM \
             (SELECT toDateTime64('2026-11-01 00:00:00', 9, 'UTC') AS t)",
            &[
                ("slow_tenant", tenant.to_string()),
                ("slow_call", event(n).to_string()),
                ("slow_session", session(99).to_string()),
                ("slow_has_end", end_ms.is_some().to_string()),
                ("slow_end_ms", end_ms.unwrap_or_default().to_string()),
                ("slow_name", name.to_owned()),
            ],
        );
    }
}

#[test]
#[ignore = "needs the services"]
fn tool_slow_tags_keep_latest_ends_permission_time_and_native_tool_scope() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    store_tool_baseline(
        &ch,
        tenant,
        "claude-code.transcript",
        "Bash'quoted",
        9600,
        20,
        2000,
    );
    store_tool_baseline(&ch, tenant, "codex.rollout", "Bash'quoted", 9700, 20, 10000);
    store_tool_baseline(&ch, tenant, "claude-code.transcript", "Read", 9800, 19, 1);
    store_evaluated_tools(&ch, tenant);
    // Both recorded ends outrank the call's own end; the latest end, not any end, must win.
    let tool_params = [
        ("slow_tenant", tenant.to_string()),
        ("slow_call", event(9901).to_string()),
        ("slow_session", session(99).to_string()),
    ];
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "bound ClickHouse placeholders, not Rust formatting arguments"
    )]
    ch.run(
        "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, end_time, status) \
         SELECT {slow_tenant:UUID}, unhex({slow_call:String}), t, 'claude-code.otel', \
         unhex({slow_session:String}), t + toIntervalMillisecond(ms), 'unknown' \
         FROM (SELECT toDateTime64('2026-11-01 00:00:00', 9, 'UTC') AS t) AS clock \
         CROSS JOIN (SELECT arrayJoin([1000, 2500]) AS ms) AS ends",
        &tool_params,
    );
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "bound ClickHouse placeholders, not Rust formatting arguments"
    )]
    ch.run(
        "INSERT INTO core_claude_code_span (tenant_id, event_id, ts, stream, session_id, kind, \
         trace_id, span_id, parent_span_id, start_time, end_time, step_event_id) VALUES \
         ({slow_tenant:UUID}, unhex({slow_span:String}), '2026-11-01 00:00:00', \
          'claude-code.otel', unhex({slow_session:String}), 'claude_code.tool', \
          '0af7651916cd43dd8448eb211c80319c', '00000000000000d1', NULL, \
          '2026-11-01 00:00:00', toDateTime64('2026-11-01 00:00:00', 9, 'UTC') \
          + INTERVAL 2500 MILLISECOND, unhex({slow_call:String})), \
         ({slow_tenant:UUID}, unhex({slow_wait_span:String}), '2026-11-01 00:00:00', \
          'claude-code.otel', unhex({slow_session:String}), 'claude_code.tool.blocked_on_user', \
          '0af7651916cd43dd8448eb211c80319c', '00000000000000e1', '00000000000000d1', \
          '2026-11-01 00:00:00', toDateTime64('2026-11-01 00:00:00', 9, 'UTC') \
          + INTERVAL 1 SECOND, NULL)",
        &[
            tool_params[0].clone(),
            tool_params[1].clone(),
            tool_params[2].clone(),
            ("slow_span", event(9910).to_string()),
            ("slow_wait_span", event(9911).to_string()),
        ],
    );
    store_steps(&ch, tenant, session(96));
    store_steps(&ch, tenant, session(99));
    ch.store_slow_thresholds(tenant);
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "bound ClickHouse placeholders, not Rust formatting arguments"
    )]
    let permission_ms = ch.run(
        "SELECT max(permission_check_ms) FROM core_session_step \
         WHERE tenant_id = {slow_tenant:UUID} AND event_id = unhex({slow_call:String})",
        &tool_params,
    );
    assert_eq!(permission_ms.trim(), "1000");
    let steps = ch.fetch_rows(&step_page(tenant, session(99), None, 10));
    assert_eq!(steps.len(), 4);
    let actual = tags(&ch, tenant, 99);
    assert_eq!(
        actual
            .iter()
            .map(|tag| (tag.id, tag.threshold_ms, tag.samples, tag.is_slow))
            .collect::<Vec<_>>(),
        [(event(9900), 2000.0, 20, 0), (event(9901), 2000.0, 20, 1),]
    );
    // A tool the newest header removed loses its tag.
    ch.store_session_batch(
        tenant,
        session(99),
        (SESSION_STEPS_CONSUMER, SESSION_STEPS_VERSION),
        "SELECT 1",
        &[],
    );
    assert_eq!(tags(&ch, tenant, 99), []);
}
