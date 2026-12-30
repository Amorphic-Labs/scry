//! Tests of attention's reads against ClickHouse (`just test-int scry-feature-attention`). Each
//! test makes random tenants.

use chrono::{DateTime, Utc};
use scry_feature_attention::{inbox_sessions, open_wait_links_sql, open_waits};
use scry_query::{CompiledQuery, TenantCondition, TimeRange};
use scry_schema::{SessionId, TenantId, ToolKind, WaitKind};
use scry_store::test_util::{
    HttpClickHouse as ClickHouse, assert_reads_apply_skip_index, id_literal as id,
};

/// A time on 2026-01-01 at `minute` past midnight, as a ClickHouse literal.
fn t(minute: u32) -> String {
    format!("'2026-01-01 00:{minute:02}:00'")
}

fn instant(text: &str) -> DateTime<Utc> {
    text.parse().expect("an RFC 3339 time")
}

/// When the fixtures read their open waits: 00:50 on 2026-01-01.
fn now() -> DateTime<Utc> {
    instant("2026-01-01T00:50:00Z")
}

/// The fixtures' range: midnight to 00:50 on 2026-01-01.
fn range() -> TimeRange {
    TimeRange::new(
        instant("2026-01-01T00:00:00Z"),
        instant("2026-01-01T00:50:00Z"),
    )
    .expect("a valid range")
}

/// `n`'s id as the API spells it.
fn hex(n: u32) -> String {
    format!("{n:032x}")
}

/// The links of `write_waits`: the wait linkers', Claude Code's on turn 110 and Codex's on
/// session 200, and an unrelated linker's on those units and on Claude Code session 100, its batch
/// on turn 110 newer than the wait linker's.
fn wait_links_insert(tenant: TenantId) -> String {
    let (cc, codex) = (id(100), id(200));
    format!(
        "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, \
         unit_version, unit_digest, kind, child_event_id, parent_event_id) VALUES \
         ('{tenant}', 'claude-code.wait', 1, {turn}, 1, 1, {turn}, 'batch', {turn}, NULL), \
         ('{tenant}', 'claude-code.wait', 1, {turn}, 1, 1, {turn}, 'end_of', {}, {}), \
         ('{tenant}', 'claude-code.wait', 1, {turn}, 1, 1, {turn}, 'parent_tool_call', {}, {}), \
         ('{tenant}', 'codex.tools.waits', 1, {codex}, 1, 1, {codex}, 'batch', {codex}, NULL), \
         ('{tenant}', 'codex.tools.waits', 1, {codex}, 1, 1, {codex}, 'end_of', {}, {}), \
         ('{tenant}', 'codex.tools.waits', 1, {codex}, 1, 1, {codex}, 'parent_tool_call', {}, {}), \
         ('{tenant}', 'other.linker', 1, {turn}, 2, 1, {turn}, 'batch', {turn}, NULL), \
         ('{tenant}', 'other.linker', 1, {turn}, 2, 1, {turn}, 'end_of', {}, {}), \
         ('{tenant}', 'other.linker', 1, {turn}, 2, 1, {turn}, 'parent_tool_call', {}, {}), \
         ('{tenant}', 'other.linker', 1, {cc}, 1, 1, {cc}, 'batch', {cc}, NULL), \
         ('{tenant}', 'other.linker', 1, {cc}, 1, 1, {cc}, 'parent_tool_call', {}, {}), \
         ('{tenant}', 'other.linker', 1, {codex}, 1, 1, {codex}, 'batch', {codex}, NULL), \
         ('{tenant}', 'other.linker', 1, {codex}, 1, 1, {codex}, 'parent_tool_call', {}, {})",
        id(91),
        id(1),
        id(8),
        id(21),
        id(92),
        id(10),
        id(5),
        id(22),
        id(60),
        id(61),
        id(62),
        id(20),
        id(63),
        id(20),
        id(64),
        id(21),
        turn = id(110),
    )
}

/// The model calls of `write_waits`: a call after a wait of its turn or session closes it; the
/// rest, before or at a wait's start or in another session, leave it open.
fn model_calls_insert(tenant: TenantId) -> String {
    let (cc, codex, answered) = (id(100), id(200), id(500));
    format!(
        "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, stream, session_id, \
         turn_id) VALUES \
         ('{tenant}', {}, {m18}, {m18}, 'claude-code.transcript', {cc}, {}), \
         ('{tenant}', {}, {m20}, {m20}, 'claude-code.transcript', {cc}, {}), \
         ('{tenant}', {}, {m31}, {m31}, 'claude-code.transcript', {cc}, {}), \
         ('{tenant}', {}, {m38}, {m38}, 'codex.rollout', {codex}, {}), \
         ('{tenant}', {}, {m45}, {m45}, 'codex.rollout', {}, {}), \
         ('{tenant}', {}, {m46}, {m46}, 'codex.rollout', {answered}, {})",
        id(31),
        id(120),
        id(36),
        id(120),
        id(32),
        id(130),
        id(33),
        id(210),
        id(34),
        id(300),
        id(310),
        id(35),
        id(510),
        m18 = t(18),
        m20 = t(20),
        m31 = t(31),
        m38 = t(38),
        m45 = t(45),
        m46 = t(46),
    )
}

/// Writes `tenant`'s waits. Claude Code session 100, its turns 110 to 140, and Codex sessions 200,
/// 400 and 500:
/// - wait 1 in turn 110, ended through its `end_of` link: closed;
/// - wait 2 in turn 120 on the `Bash` call 20, with model calls of its turn before it and at its
///   own start: open;
/// - wait 3 in turn 130, with a model call of its turn after it: answered, closed;
/// - wait 4, a question in turn 140, ended under its own id: closed;
/// - wait 5, Codex's, keyed on its session alone, with a model call of its session before it and
///   one of another session after it, on the `exec_command` call 22 its session's
///   `parent_tool_call` link names: open;
/// - wait 6, Codex's in session 400, 24 hours and 10 minutes before `now()`: past the backstop;
/// - wait 7, Codex's in session 400, 23 hours and 50 minutes before `now()`: open;
/// - wait 8 in turn 110, on the `Read` call 21 its turn's `parent_tool_call` link names: open;
/// - wait 9, Codex's in session 500, with a model call of its session after it: answered, closed;
/// - wait 10, Codex's in session 200, with no model call after it, ended by the end 92 its
///   session's `end_of` link names: closed.
///
/// An unrelated linker's newer batch on turn 110, with links that name no wait or wait end as
/// their child, hides none of the wait linker's links.
fn write_waits(ch: &ClickHouse, tenant: TenantId) {
    let (cc, codex, idle, answered) = (id(100), id(200), id(400), id(500));
    let statements = [
        format!(
            "INSERT INTO core_wait (tenant_id, event_id, ts, start_time, stream, session_id, \
             turn_id, kind, parent_event_id) VALUES \
             ('{tenant}', {}, {m10}, {m10}, 'claude-code.hook', {cc}, {}, 'permission', NULL), \
             ('{tenant}', {}, {m20}, {m20}, 'claude-code.hook', {cc}, {}, 'permission', {}), \
             ('{tenant}', {}, {m30}, {m30}, 'claude-code.hook', {cc}, {}, 'permission', NULL), \
             ('{tenant}', {}, {m35}, {m35}, 'claude-code.hook', {cc}, {}, 'user_input', NULL), \
             ('{tenant}', {}, {m40}, {m40}, 'codex.hook', {codex}, NULL, 'permission', NULL), \
             ('{tenant}', {}, '2025-12-31 00:40:00', '2025-12-31 00:40:00', 'codex.hook', \
              {idle}, NULL, 'permission', NULL), \
             ('{tenant}', {}, '2025-12-31 01:00:00', '2025-12-31 01:00:00', 'codex.hook', \
              {idle}, NULL, 'permission', NULL), \
             ('{tenant}', {}, {m42}, {m42}, 'claude-code.hook', {cc}, {}, 'permission', NULL), \
             ('{tenant}', {}, {m44}, {m44}, 'codex.hook', {answered}, NULL, 'permission', NULL), \
             ('{tenant}', {}, {m41}, {m41}, 'codex.hook', {codex}, NULL, 'permission', NULL)",
            id(1),
            id(110),
            id(2),
            id(120),
            id(20),
            id(3),
            id(130),
            id(4),
            id(140),
            id(5),
            id(6),
            id(7),
            id(8),
            id(110),
            id(9),
            id(10),
            m10 = t(10),
            m20 = t(20),
            m30 = t(30),
            m35 = t(35),
            m40 = t(40),
            m41 = t(41),
            m42 = t(42),
            m44 = t(44),
        ),
        format!(
            "INSERT INTO core_wait_end (tenant_id, event_id, ts, stream, session_id, turn_id, \
             end_time, status) VALUES \
             ('{tenant}', {}, {m11}, 'claude-code.otel', {cc}, {}, {m11}, 'ok'), \
             ('{tenant}', {}, {m36}, 'claude-code.hook', {cc}, {}, {m36}, 'ok'), \
             ('{tenant}', {}, {m43}, 'codex.hook', {codex}, NULL, {m43}, 'ok')",
            id(91),
            id(110),
            id(4),
            id(140),
            id(92),
            m11 = t(11),
            m36 = t(36),
            m43 = t(43),
        ),
        wait_links_insert(tenant),
        format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, start_time, stream, session_id, \
             turn_id, name, kind) VALUES \
             ('{tenant}', {}, {m19}, {m19}, 'claude-code.transcript', {cc}, {}, 'Bash', 'builtin'), \
             ('{tenant}', {}, {m41}, {m41}, 'claude-code.transcript', {cc}, {}, 'Read', 'builtin'), \
             ('{tenant}', {}, {m39}, {m39}, 'codex.rollout', {codex}, NULL, 'exec_command', \
              'builtin')",
            id(20),
            id(120),
            id(21),
            id(110),
            id(22),
            m19 = t(19),
            m39 = t(39),
            m41 = t(41),
        ),
        model_calls_insert(tenant),
    ];
    for statement in statements {
        ch.run(&statement, &[]);
    }
}

#[test]
#[ignore = "needs the services"]
fn a_wait_is_open_until_its_end_or_a_later_call_of_its_turn_or_session() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_waits(&ch, tenant);
    // Another tenant's open wait never shows.
    write_waits(&ch, ch.new_tenant());

    let open: Vec<_> = ch
        .fetch_rows(&open_waits(tenant, now()).expect("a valid range"))
        .into_iter()
        .map(|row| {
            (
                row.wait_id.to_string(),
                row.turn_id.map(|turn| turn.to_string()),
                row.harness.to_string(),
                row.kind,
                row.tool,
                row.tool_kind,
            )
        })
        .collect();
    assert_eq!(
        open,
        [
            (
                hex(7),
                None,
                "codex".to_owned(),
                WaitKind::Permission,
                None,
                None,
            ),
            (
                hex(2),
                Some(hex(120)),
                "claude-code".to_owned(),
                WaitKind::Permission,
                Some("Bash".to_owned()),
                Some(ToolKind::Builtin),
            ),
            (
                hex(5),
                None,
                "codex".to_owned(),
                WaitKind::Permission,
                Some("exec_command".to_owned()),
                Some(ToolKind::Builtin),
            ),
            (
                hex(8),
                Some(hex(110)),
                "claude-code".to_owned(),
                WaitKind::Permission,
                Some("Read".to_owned()),
                Some(ToolKind::Builtin),
            ),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn every_read_of_the_wait_links_looks_their_units_up() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_waits(&ch, tenant);

    // `open_waits` holds the links in a scalar, which ClickHouse evaluates while planning, so
    // its own plan lists no read of `core_link`; this explains the links that scalar holds.
    let links = CompiledQuery::<()>::over(
        range(),
        format!("SELECT kind FROM ({})", open_wait_links_sql()),
        vec![TenantCondition::param(tenant)],
    );
    // The links sort by linker before unit, so a read keeps to the key only when it names both.
    let plan = ch.reading(tenant).explain(&links);
    assert!(plan.contains("(linker in 2-element set)"), "{plan}");
    assert_reads_apply_skip_index(&plan, "core_link", "unit_idx");
}

#[test]
#[ignore = "needs the services"]
fn an_open_wait_is_an_urgent_item_about_its_session_and_tool() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    write_waits(&ch, tenant);

    let items: Vec<_> = ch
        .fetch_rows(&open_waits(tenant, now()).expect("a valid range"))
        .iter()
        .map(|row| {
            let item = row.to_inbox_item();
            (
                item.fingerprint.to_string(),
                item.subjects()
                    .map(|subject| subject.to_string())
                    .collect::<Vec<_>>(),
                item.title.to_string(),
                item.is_urgent,
            )
        })
        .collect();
    assert_eq!(
        items,
        [
            (
                format!("attention.wait:{}", hex(7)),
                vec![format!("session:{}", hex(400))],
                "A permission prompt waits".to_owned(),
                true,
            ),
            (
                format!("attention.wait:{}", hex(2)),
                vec![
                    "tool:claude-code/Bash".to_owned(),
                    format!("session:{}", hex(100))
                ],
                "Bash waits for permission".to_owned(),
                true,
            ),
            (
                format!("attention.wait:{}", hex(5)),
                vec![
                    "tool:codex/exec_command".to_owned(),
                    format!("session:{}", hex(200))
                ],
                "exec_command waits for permission".to_owned(),
                true,
            ),
            (
                format!("attention.wait:{}", hex(8)),
                vec![
                    "tool:claude-code/Read".to_owned(),
                    format!("session:{}", hex(100))
                ],
                "Read waits for permission".to_owned(),
                true,
            ),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_session_is_labelled_by_its_title_folder_and_branch() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    ch.run(
        &format!(
            "INSERT INTO core_session (tenant_id, event_id, ts, stream, native_id, harness, cwd, \
             git_branch) VALUES \
             ('{tenant}', {s}, {m}, 'claude-code.transcript', 'native', 'claude-code', \
              '/work/repo', 'feat/x'), \
             ('{tenant}', {antigravity}, {m}, 'antigravity.transcript', 'native', 'antigravity', \
              NULL, NULL)",
            s = id(100),
            antigravity = id(300),
            m = t(1),
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_session_event (tenant_id, event_id, ts, stream, session_id, kind, \
             title) VALUES \
             ('{tenant}', {}, {m}, 'claude-code.transcript', {}, 'ai-title', 'Fix the build')",
            id(101),
            id(100),
            m = t(2),
        ),
        &[],
    );
    // Session 200 has stored facts alone, as a Codex session with no rollout; session 300's own row
    // never states its folder, as Antigravity's.
    ch.run(
        &format!(
            "INSERT INTO core_session_fact (tenant_id, session_id, root_session_id, harness, cwd, \
             start) VALUES ('{tenant}', {codex}, {codex}, 'codex', '/work/notes', {m}), \
             ('{tenant}', {antigravity}, {antigravity}, 'antigravity', '/work/site', {m})",
            codex = id(200),
            antigravity = id(300),
            m = t(1),
        ),
        &[],
    );
    let sessions: Vec<SessionId> = [hex(100), hex(200), hex(300), hex(999)]
        .iter()
        .map(|text| text.parse().expect("a session id"))
        .collect();

    let labels: Vec<_> = ch
        .fetch_rows(&inbox_sessions(tenant, &sessions))
        .into_iter()
        .map(|row| {
            (
                row.id.to_string(),
                row.harness.to_string(),
                row.title,
                row.cwd,
                row.git_branch,
            )
        })
        .collect();
    // A session scry holds no row for has no label.
    assert_eq!(
        labels,
        [
            (
                hex(100),
                "claude-code".to_owned(),
                Some("Fix the build".to_owned()),
                Some("/work/repo".to_owned()),
                Some("feat/x".to_owned()),
            ),
            (
                hex(200),
                "codex".to_owned(),
                None,
                Some("/work/notes".to_owned()),
                None,
            ),
            (
                hex(300),
                "antigravity".to_owned(),
                None,
                Some("/work/site".to_owned()),
                None,
            ),
        ]
    );
}
