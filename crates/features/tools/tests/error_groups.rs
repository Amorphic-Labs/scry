//! Tests of the error groups read against ClickHouse (`just test-int scry-feature-tools`). Each
//! test makes random tenants.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use scry_feature_tools::{
    ERROR_GROUPS_MAX, ErrorGroupList, ErrorGroupRow, FailureKind, PROBE_COMMANDS, ProbeCount,
    RefusalRule, error_groups,
};
use scry_query::TimeRange;
use scry_schema::{SessionId, TenantId, ToolCategory, ToolKind};
use scry_store::test_util::{HttpClickHouse as ClickHouse, id_literal as id};

/// A time on 2026-01-01 at `minute` past midnight, as a ClickHouse literal.
fn t(minute: u32) -> String {
    format!("'2026-01-01 00:{minute:02}:00'")
}

fn instant(text: &str) -> DateTime<Utc> {
    text.parse().expect("an RFC 3339 time")
}

/// 2026-01-01 at `minute` past midnight.
fn at(minute: u32) -> DateTime<Utc> {
    instant(&format!("2026-01-01T00:{minute:02}:00Z"))
}

/// The fixtures' range: midnight to 00:50 on 2026-01-01.
fn range() -> TimeRange {
    TimeRange::new(at(0), at(50)).expect("a valid range")
}

/// `n`'s id as the API spells it.
fn hex(n: u32) -> String {
    format!("{n:032x}")
}

/// The groups of `tenant` over the range, each without its `id`, which hashes the key, once the
/// read's ids, its probes' included, are checked unique.
fn groups(ch: &ClickHouse, tenant: TenantId, is_actionable_only: bool) -> ErrorGroupList {
    let rows = ch
        .reading(tenant)
        .fetch_rows(&error_groups(range(), is_actionable_only, None));
    let ids: HashSet<_> = rows.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(ids.len(), rows.len(), "an id names more than one row");
    let mut list = ErrorGroupList::from_read(rows);
    for group in &mut list.groups {
        group.id.clear();
    }
    list
}

/// Writes `tenant`'s failures: two failed requests of one fingerprint (7) in two sessions and a
/// try with none; a failed `Bash` call (fingerprint 8) with its message's template; a failed
/// hook (fingerprint 9); a failed Codex `shell` call's item (fingerprint 10); and a failed request
/// of fingerprint 7 before the range.
fn write_failures(ch: &ClickHouse, tenant: TenantId) {
    let (one, two) = (id(100), id(200));
    let statements = [
        format!(
            "INSERT INTO core_error (tenant_id, event_id, ts, stream, session_id, class, \
             http_status, api_error_code, error_fingerprint) VALUES \
             ('{tenant}', {}, {m5}, 'claude-code.otel', {one}, 'rate_limit', 429, 'rate_limit_error', 7), \
             ('{tenant}', {}, {m25}, 'claude-code.otel', {two}, 'rate_limit', 429, 'rate_limit_error', 7), \
             ('{tenant}', {}, {m26}, 'claude-code.otel', {two}, 'overloaded', 529, NULL, NULL), \
             ('{tenant}', {}, '2025-12-31 23:00:00', 'claude-code.otel', {one}, 'rate_limit', 429, \
              'rate_limit_error', 7)",
            id(1),
            id(2),
            id(3),
            id(4),
            m5 = t(5),
            m25 = t(25),
            m26 = t(26),
        ),
        format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, start_time, stream, session_id, \
             name, kind) VALUES \
             ('{tenant}', {}, {m10}, {m10}, 'claude-code.transcript', {one}, 'Bash', 'builtin'), \
             ('{tenant}', {}, {m29}, {m29}, 'codex.rollout', {two}, 'shell', 'builtin')",
            id(10),
            id(30),
            m10 = t(10),
            m29 = t(29),
        ),
        format!(
            "INSERT INTO core_codex_tool_call_item (tenant_id, event_id, ts, stream, session_id, \
             end_time, status, exit_code, error_fingerprint) VALUES \
             ('{tenant}', {}, {m30}, 'codex.rollout', {two}, {m30}, 'error', 127, 10)",
            id(30),
            m30 = t(30),
        ),
        format!(
            "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, \
             end_time, status, exit_code, error_fingerprint) VALUES \
             ('{tenant}', {}, {m11}, 'claude-code.transcript', {one}, {m11}, 'error', 1, 8)",
            id(10),
            m11 = t(11),
        ),
        format!(
            "INSERT INTO core_content_errors (tenant_id, event_id, ts, stream, session_id, \
             message_template) VALUES \
             ('{tenant}', {}, {m11}, 'claude-code.transcript', {one}, 'command failed: <path>')",
            id(10),
            m11 = t(11),
        ),
        format!(
            "INSERT INTO core_hook_run (tenant_id, event_id, ts, start_time, stream, session_id, \
             event, status, exit_code, error_fingerprint) VALUES \
             ('{tenant}', {}, {m15}, {m15}, 'claude-code.hook', {one}, 'PreToolUse', 'error', 2, 9)",
            id(20),
            m15 = t(15),
        ),
    ];
    for statement in statements {
        ch.run(&statement, &[]);
    }
}

/// A group of `write_failures`', with no program, rule or id.
fn written(
    fingerprint: u64,
    kind: FailureKind,
    harness: &str,
    minutes: (u32, u32),
    session: u32,
    event: u32,
) -> ErrorGroupRow {
    ErrorGroupRow {
        id: String::new(),
        is_probe: false,
        fingerprint,
        kind,
        harness: harness.parse().expect("a harness"),
        class: None,
        http_status: None,
        api_error_code: None,
        exit_code: None,
        tool: None,
        program: None,
        subcommand: None,
        refusal_rule: None,
        tool_kind: None,
        tool_category: None,
        hook_event: None,
        message_template: None,
        failure_count: 1,
        session_count: 1,
        max_in_session: 1,
        first_seen_at: at(minutes.0),
        last_seen_at: at(minutes.1),
        representative_session_id: hex(session).parse().expect("a session id"),
        representative_event_id: hex(event).parse().expect("an event id"),
    }
}

#[test]
#[ignore = "needs the services"]
fn error_groups_gather_each_fingerprints_failures_newest_first() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_failures(&ch, tenant);
    // Another tenant's failures never count.
    write_failures(&ch, ch.new_tenant());

    let list = groups(&ch, tenant, false);
    assert_eq!(
        list.groups,
        [
            ErrorGroupRow {
                exit_code: Some(127),
                tool: Some("shell".to_owned()),
                tool_kind: Some(ToolKind::Builtin),
                ..written(10, FailureKind::ToolCall, "codex", (30, 30), 200, 30)
            },
            ErrorGroupRow {
                class: Some("rate_limit".to_owned()),
                http_status: Some(429),
                api_error_code: Some("rate_limit_error".to_owned()),
                failure_count: 2,
                session_count: 2,
                ..written(7, FailureKind::Request, "claude-code", (5, 25), 200, 2)
            },
            ErrorGroupRow {
                exit_code: Some(2),
                hook_event: Some("PreToolUse".to_owned()),
                ..written(9, FailureKind::HookRun, "claude-code", (15, 15), 100, 20)
            },
            ErrorGroupRow {
                exit_code: Some(1),
                tool: Some("Bash".to_owned()),
                tool_kind: Some(ToolKind::Builtin),
                message_template: Some("command failed: <path>".to_owned()),
                ..written(8, FailureKind::ToolCall, "claude-code", (11, 11), 100, 10)
            },
        ]
    );
    assert!(!list.is_truncated);
    assert_eq!(list.probe_counts, []);

    // Some sessions' groups hold their failures alone.
    let [one, two, none] = [100, 200, 300].map(|n| hex(n).parse().expect("a session id"));
    let counts = |sessions: &[SessionId]| {
        let rows = ch
            .reading(tenant)
            .fetch_rows(&error_groups(range(), false, Some(sessions)));
        rows.iter()
            .map(|row| (row.fingerprint, row.failure_count, row.session_count))
            .collect::<Vec<_>>()
    };
    assert_eq!(counts(&[two]), [(10, 1, 1), (7, 1, 1)]);
    assert!(counts(&[one, two]).contains(&(7, 2, 2)));
    assert_eq!(counts(&[none]), []);
    assert_eq!(counts(&[]), []);
}

#[test]
#[ignore = "needs the services"]
fn a_range_with_more_groups_than_the_list_reads_one_more_to_say_so() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    // More groups than the read takes, room for every probe's row included, so a read with no
    // limit returns too many.
    let read_max = ERROR_GROUPS_MAX + PROBE_COMMANDS.len() + 1;
    let past_the_read = u64::try_from(read_max).expect("a small cap") + 10;
    ch.run(
        &format!(
            "INSERT INTO core_error (tenant_id, event_id, ts, stream, session_id, class, \
             error_fingerprint) SELECT '{tenant}', unhex(leftPad(hex(number + 1000), 32, '0')), \
             {m5}, 'claude-code.otel', {session}, 'rate_limit', number + 1000 \
             FROM numbers({past_the_read})",
            m5 = t(5),
            session = id(100),
        ),
        &[],
    );

    let rows = ch
        .reading(tenant)
        .fetch_rows(&error_groups(range(), false, None));
    assert_eq!(rows.len(), read_max);
    let list = ErrorGroupList::from_read(rows);
    assert_eq!(
        (list.groups.len(), list.is_truncated),
        (ERROR_GROUPS_MAX, true)
    );
}

#[test]
#[ignore = "needs the services"]
fn each_tool_of_a_fingerprint_is_its_own_group_with_its_latest_failure_as_representative() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_failures(&ch, tenant);
    ch.run(&format!(
        "INSERT INTO core_tool_call (tenant_id,event_id,session_id,ts,start_time,stream,name,kind,category) VALUES \
         ('{tenant}',{lower},{two},{at},{at},'claude-code.transcript','Read','builtin','file_read'), \
         ('{tenant}',{winner},{two},{at},{at},'claude-code.transcript','Bash','builtin','shell'), \
         ('{tenant}',{winner},{one},{at},{at},'claude-code.transcript','Write','builtin','file_write')",
        lower=id(31),winner=id(32),one=id(100),two=id(200),at=t(11)), &[]);
    ch.run(&format!(
        "INSERT INTO core_tool_call_end (tenant_id,event_id,session_id,ts,end_time,stream,status,exit_code,error_fingerprint) VALUES \
         ('{tenant}',{lower},{two},{at},{at},'claude-code.transcript','error',1,8), \
         ('{tenant}',{winner},{two},{at},{at},'claude-code.transcript','error',1,8), \
         ('{tenant}',{winner},{one},{at},{at},'claude-code.transcript','error',1,8)",
        lower=id(31),winner=id(32),one=id(100),two=id(200),at=t(11)), &[]);
    ch.run(&format!(
        "INSERT INTO core_codex_tool_call_item (tenant_id,event_id,session_id,ts,end_time,stream,status,exit_code,error_fingerprint) VALUES \
         ('{tenant}',{winner},{two},{at},{at},'claude-code.transcript','error',2,8)",
        winner=id(32),two=id(200),at=t(11)), &[]);

    let list = groups(&ch, tenant, false);
    let of_tool = |tool: &str| {
        list.groups
            .iter()
            .find(|group| group.fingerprint == 8 && group.tool.as_deref() == Some(tool))
            .unwrap_or_else(|| panic!("{tool}'s group"))
    };
    let bash = of_tool("Bash");
    // `Bash` 10 in session 100, and 32's end and item in session 200.
    assert_eq!(
        (bash.failure_count, bash.session_count, bash.max_in_session),
        (3, 2, 2)
    );
    assert_eq!(bash.representative_session_id.to_string(), hex(200));
    assert_eq!(bash.representative_event_id.to_string(), hex(32));
    // Event 32's end and item rows tie on time, event and session; the end row's table sorts
    // after the item's, so its exit code is the representative's on every read.
    assert_eq!(bash.exit_code, Some(1));
    assert_eq!(bash.tool_kind, Some(ToolKind::Builtin));
    assert_eq!(bash.tool_category, Some(ToolCategory::Shell));
    assert_eq!(of_tool("Read").failure_count, 1);
    assert_eq!(of_tool("Write").failure_count, 1);
}

/// A failed shell call: its event, session, stream, exit code, fingerprint and stages, the stages
/// a ClickHouse literal.
type ShellFailure<'a> = (u32, u32, &'a str, Option<i32>, u64, &'a str);

/// Writes `tenant`'s failed shell `calls`, each at 00:`event`.
fn write_shell_failures(ch: &ClickHouse, tenant: TenantId, calls: &[ShellFailure<'_>]) {
    for &(event, session, stream, exit_code, fingerprint, stages) in calls {
        let exit_code = exit_code.map_or_else(|| "NULL".to_owned(), |code| code.to_string());
        ch.run(
            &format!(
                "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, \
                 end_time, status, exit_code, error_fingerprint) VALUES \
                 ('{tenant}', {event_id}, {ts}, '{stream}', {session_id}, {ts}, 'error', \
                  {exit_code}, {fingerprint})",
                event_id = id(event),
                session_id = id(session),
                ts = t(event),
            ),
            &[],
        );
        ch.run(
            &format!(
                "INSERT INTO core_tool_call_shell (tenant_id, event_id, ts, stream, session_id, \
                 parse_status, stages) VALUES \
                 ('{tenant}', {event_id}, {ts}, '{stream}', {session_id}, 'clean', {stages})",
                event_id = id(event),
                session_id = id(session),
                ts = t(event),
            ),
            &[],
        );
    }
}

#[test]
#[ignore = "needs the services"]
fn a_shell_failure_is_grouped_by_its_first_stage_that_isnt_plumbing_else_its_last_known_one() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_shell_failures(
        &ch,
        tenant,
        &[
            (
                1,
                300,
                "codex.rollout",
                Some(2),
                20,
                "[('cd', NULL), ('cargo', 'test'), ('tail', NULL)]",
            ),
            (
                2,
                300,
                "codex.rollout",
                Some(2),
                20,
                "[(NULL, NULL), ('cargo', 'test')]",
            ),
            (
                3,
                300,
                "codex.rollout",
                Some(2),
                20,
                "[('cd', NULL), ('cat', NULL)]",
            ),
            (
                4,
                300,
                "codex.rollout",
                Some(2),
                20,
                "[('rg', NULL), ('head', NULL)]",
            ),
            (5, 300, "codex.rollout", Some(2), 20, "[(NULL, NULL)]"),
            (6, 300, "codex.rollout", Some(2), 20, "[]"),
        ],
    );

    let list = groups(&ch, tenant, false);
    let mut keys: Vec<_> = list
        .groups
        .iter()
        .map(|group| {
            (
                group.program.as_deref(),
                group.subcommand.as_deref(),
                group.failure_count,
            )
        })
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            // A stage with no known program, and no stages at all.
            (None, None, 2),
            (Some("cargo"), Some("test"), 2),
            (Some("cat"), None, 1),
            (Some("rg"), None, 1),
        ]
    );
    assert_eq!(
        list.groups
            .iter()
            .find(|group| group.program.as_deref() == Some("cargo"))
            .map(ErrorGroupRow::title),
        Some("cargo test exited 2".to_owned())
    );
}

#[test]
#[ignore = "needs the services"]
fn a_line_ending_in_a_probe_that_exits_1_is_counted_apart_from_the_groups() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_shell_failures(
        &ch,
        tenant,
        &[
            (
                1,
                300,
                "codex.rollout",
                Some(1),
                21,
                "[('cd', NULL), ('rg', NULL)]",
            ),
            (2, 301, "codex.rollout", Some(1), 21, "[('rg', NULL)]"),
            (
                3,
                300,
                "claude-code.transcript",
                Some(1),
                22,
                "[('git', 'grep')]",
            ),
            (4, 300, "codex.rollout", Some(1), 21, "[('[', NULL)]"),
            // Not probes: a real error's code, a probe before the last stage, a `git`
            // subcommand off the list, and no exit code.
            (5, 300, "codex.rollout", Some(2), 23, "[('rg', NULL)]"),
            (
                6,
                300,
                "codex.rollout",
                Some(1),
                21,
                "[('rg', NULL), ('wc', NULL)]",
            ),
            (7, 300, "codex.rollout", Some(1), 21, "[('git', 'push')]"),
            (8, 300, "codex.rollout", None, 24, "[('rg', NULL)]"),
            (14, 300, "codex.rollout", Some(1), 21, "[('git', 'pull')]"),
        ],
    );

    let list = groups(&ch, tenant, false);
    let probe = |program: &str, subcommand: Option<&str>, failure_count| ProbeCount {
        program: program.to_owned(),
        subcommand: subcommand.map(str::to_owned),
        exit_code: 1,
        failure_count,
    };
    assert_eq!(
        list.probe_counts,
        [
            probe("rg", None, 2),
            probe("[", None, 1),
            probe("git", Some("grep"), 1)
        ]
    );
    let mut grouped: Vec<_> = list
        .groups
        .iter()
        .map(|group| (group.title(), group.failure_count))
        .collect();
    grouped.sort_unstable();
    assert_eq!(
        grouped,
        [
            ("git pull exited 1".to_owned(), 1),
            ("git push exited 1".to_owned(), 1),
            ("rg exited 1".to_owned(), 1),
            ("rg exited 2".to_owned(), 1),
            ("rg failed".to_owned(), 1),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::too_many_lines,
    reason = "one fixture failure per refusal text"
)]
fn a_harness_refusal_rule_is_one_group_whatever_command_it_refused() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let refusals = [
        (
            1,
            30,
            "claude-code.transcript",
            "Blocked: sleep <num> followed by: tail <num> <path>. To wait for a condition, use Monitor",
        ),
        (
            2,
            31,
            "claude-code.transcript",
            "Blocked: standalone sleep <num>. To wait for a condition, use Monitor",
        ),
        (
            3,
            32,
            "claude-code.transcript",
            "This session is isolated in the worktree <path>, but this command runs sed with a value computed at runtime",
        ),
        (
            4,
            33,
            "claude-code.transcript",
            "This agent is isolated in the worktree <path>, but this command is too complex to verify",
        ),
        (
            5,
            34,
            "claude-code.transcript",
            "File content (<num> tokens) exceeds maximum allowed tokens (<num>). Use offset and limit parameters",
        ),
        // Another harness's text is never Claude Code's refusal.
        (
            6,
            35,
            "codex.rollout",
            "Blocked: sleep <num> followed by: tail <num> <path>",
        ),
    ];
    write_shell_failures(
        &ch,
        tenant,
        &refusals.map(|(event, fingerprint, stream, _)| {
            (
                event,
                300 + event,
                stream,
                None,
                fingerprint,
                "[('sleep', NULL), ('tail', NULL)]",
            )
        }),
    );
    // A refused line that ends in a probe and exited 1 is the refusal's, not a probe.
    let refused_probe = (
        7,
        36,
        "claude-code.transcript",
        "Blocked: sleep <num> followed by: rg <path>. To wait for a condition, use Monitor",
    );
    write_shell_failures(
        &ch,
        tenant,
        &[(
            refused_probe.0,
            300 + refused_probe.0,
            refused_probe.2,
            Some(1),
            refused_probe.1,
            "[('sleep', NULL), ('rg', NULL)]",
        )],
    );
    for (event, _, stream, template) in refusals.into_iter().chain([refused_probe]) {
        ch.run(
            &format!(
                "INSERT INTO core_content_errors (tenant_id, event_id, ts, stream, session_id, \
                 message_template) VALUES ('{tenant}', {}, {}, '{stream}', {}, {{template:String}})",
                id(event),
                t(event),
                id(300 + event),
            ),
            &[("template", template.to_owned())],
        );
    }

    let list = groups(&ch, tenant, false);
    let mut rules: Vec<_> = list
        .groups
        .iter()
        .map(|group| {
            (
                group.refusal_rule.map(RefusalRule::as_str),
                group.failure_count,
                group.program.clone(),
            )
        })
        .collect();
    rules.sort_unstable();
    assert_eq!(
        rules,
        [
            // Codex's `sleep … tail` line, by its last stage.
            (None, 1, Some("tail".to_owned())),
            (Some("claude_code.read_size_limit"), 1, None),
            (Some("claude_code.sleep_blocker"), 3, None),
            (Some("claude_code.worktree_isolation"), 2, None),
        ]
    );
    assert_eq!(list.probe_counts, []);
}

#[test]
#[ignore = "needs the services"]
fn the_actionable_list_keeps_requests_hooks_and_repeated_tool_failures() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    // A request (7), a hook (9) and three one-off tool failures (8, 10 and `Read`'s below).
    write_failures(&ch, tenant);
    write_shell_failures(
        &ch,
        tenant,
        &[
            // Three in one session.
            (1, 300, "codex.rollout", Some(101), 40, "[('boat', NULL)]"),
            (2, 300, "codex.rollout", Some(101), 40, "[('boat', NULL)]"),
            (3, 300, "codex.rollout", Some(101), 40, "[('boat', NULL)]"),
            // One in each of five sessions.
            (
                4,
                301,
                "codex.rollout",
                Some(143),
                41,
                "[('entire', 'graph')]",
            ),
            (
                5,
                302,
                "codex.rollout",
                Some(143),
                41,
                "[('entire', 'graph')]",
            ),
            (
                6,
                303,
                "codex.rollout",
                Some(143),
                41,
                "[('entire', 'graph')]",
            ),
            (
                7,
                304,
                "codex.rollout",
                Some(143),
                41,
                "[('entire', 'graph')]",
            ),
            (
                8,
                305,
                "codex.rollout",
                Some(143),
                41,
                "[('entire', 'graph')]",
            ),
            // Twice in each of two sessions: not enough either way.
            (12, 306, "codex.rollout", Some(1), 42, "[('python3', NULL)]"),
            (13, 306, "codex.rollout", Some(1), 42, "[('python3', NULL)]"),
            (14, 307, "codex.rollout", Some(1), 42, "[('python3', NULL)]"),
            (16, 307, "codex.rollout", Some(1), 42, "[('python3', NULL)]"),
            // One in each of four sessions, one short.
            (18, 308, "codex.rollout", Some(2), 44, "[('make', NULL)]"),
            (19, 309, "codex.rollout", Some(2), 44, "[('make', NULL)]"),
            (21, 310, "codex.rollout", Some(2), 44, "[('make', NULL)]"),
            (22, 311, "codex.rollout", Some(2), 44, "[('make', NULL)]"),
            // A probe, counted whatever the filter.
            (17, 307, "codex.rollout", Some(1), 43, "[('rg', NULL)]"),
        ],
    );

    let all = groups(&ch, tenant, false);
    let actionable = groups(&ch, tenant, true);
    let mut fingerprints: Vec<_> = actionable
        .groups
        .iter()
        .map(|group| group.fingerprint)
        .collect();
    fingerprints.sort_unstable();
    assert_eq!(fingerprints, [7, 9, 40, 41]);
    assert_eq!(all.groups.len(), 8);
    assert_eq!(actionable.probe_counts, all.probe_counts);
    assert_eq!(actionable.probe_counts.len(), 1);
}
