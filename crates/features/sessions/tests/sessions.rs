//! The session list, trees, facts and search against the migrated stores
//! (`just test-int scry-feature-sessions`). Each test makes a random tenant, so tests share the
//! worktree's test database.

use std::fmt::Write as _;

use chrono::{DateTime, Utc};
use scry_feature_sessions::{
    ContentBlock, Cursor, FacetCount, FacetRow, MessageContent, Origin, PageTools, RootCursor,
    RootFilter, RootOrder, RootPage, RootSort, ShellStageRow, SortDirection, StepFacts, StepRow,
    StoredSessionRow, ThreadCursor, ToolResultContent, ToolResultRow, TranscriptExtentRow,
    TranscriptPage, call_costs, count_facets, named_sessions, normalizer_versions, root_facets,
    root_page as ordered_root_page, search_messages, session_facts_insert_sql, session_roots,
    step_page, stored_sessions, tool_call_ids, transcript_extent,
};
use scry_query::{
    SESSION_STEPS_CONSUMER, SESSION_STEPS_VERSION, SESSIONS_PARAM_SQL, SpendBasis, TimeRange,
    session_steps_insert_sql, sessions_param,
};
use scry_schema::{
    ARTIFACT_ROLE_ATTRIBUTE, Artifact, ArtifactRole, CompactionTrigger, EventId,
    GIT_REPOSITORY_URL_EVENT_KIND, HarnessKind, MessageRole, SESSION_FACTS_CONSUMER, SessionId,
    StepStatus, TenantId, ToolCategory, ToolKind, TurnStarter, WaitKind,
};
use scry_store::core_migrations;
use scry_store::test_util::{
    DedicatedDatabase, HttpClickHouse as ClickHouse, id_literal as id, site_tenant,
};

#[path = "sessions/slow.rs"]
mod slow;

#[path = "sessions/tool_content.rs"]
mod tool_content;

#[path = "sessions/list_contract.rs"]
mod list_contract;

#[path = "sessions/hot_reads.rs"]
mod hot_reads;

#[path = "sessions/first_prompt.rs"]
mod first_prompt;

fn at(text: &str) -> DateTime<Utc> {
    text.parse().expect("an RFC 3339 time")
}

/// `tenant`'s chronological, unpinned list, continued after the root `after` of its previous
/// page, used by existing start/id pagination cases.
fn chronological_page(
    tenant: TenantId,
    range: TimeRange,
    origin: Origin,
    filter: RootFilter,
    after: Option<&scry_feature_sessions::RootRow>,
    limit: u32,
) -> scry_query::CompiledQuery<scry_feature_sessions::RootRow> {
    let first = RootPage::first(
        range,
        origin,
        filter,
        RootOrder::default(),
        range.end(),
        limit,
    );
    let page = match after {
        Some(row) => {
            let cursor = row.cursor(&first, tenant);
            first
                .continued(cursor, tenant)
                .expect("a cursor of this list")
        }
        None => first,
    };
    ordered_root_page(page)
}

/// The instant `second` seconds past 01:00 on 2026-11-01.
fn instant(second: u32) -> DateTime<Utc> {
    at(&format!("2026-11-01T01:00:{second:02}Z"))
}

/// The instant as a ClickHouse Int64 parameter.
fn instant_ns(second: u32) -> String {
    instant(second)
        .timestamp_nanos_opt()
        .expect("a date in 2026 fits in nanoseconds")
        .to_string()
}

/// The same instant as ClickHouse SQL text.
fn sql_second(second: u32) -> String {
    format!("'2026-11-01 01:00:{second:02}'")
}

fn day() -> TimeRange {
    TimeRange::new(at("2026-11-01T00:00:00Z"), at("2026-11-02T00:00:00Z")).expect("a valid range")
}

/// The session id `n` stands for, as [`id`] writes it.
fn session(n: u32) -> SessionId {
    format!("{n:032x}").parse().expect("32 hex digits")
}

/// The message id `n` stands for, as [`id`] writes it.
fn message(n: u32) -> EventId {
    format!("{n:032x}").parse().expect("32 hex digits")
}

/// Stores the facts of every session of `tenant` as the startup's bulk store does, 400 sessions
/// per statement, as a version newer than any before, then reads the stored sessions of the trees
/// `roots` root.
fn store_and_read(ch: &ClickHouse, tenant: TenantId, roots: &[SessionId]) -> Vec<StoredSessionRow> {
    store_and_read_by(ch, tenant, roots, 400)
}

/// [`store_and_read`] with `per_statement` sessions per statement: 1 stores each session apart, as the link
/// loop's `core.session_facts` consumer settles it.
fn store_and_read_by(
    ch: &ClickHouse,
    tenant: TenantId,
    roots: &[SessionId],
    per_statement: usize,
) -> Vec<StoredSessionRow> {
    store_sessions(ch, tenant, per_statement);
    ch.fetch_rows(&stored_sessions(tenant, roots))
}

/// Stores the facts of every session of `tenant` that has a row or a stored one, `per_statement`
/// sessions per statement, as a version newer than any before. A session
/// whose rows are gone is stored deleted.
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
fn store_sessions(ch: &ClickHouse, tenant: TenantId, per_statement: usize) {
    let tenant_id = ("tenant_id", tenant.to_string());
    let sessions = ch.run(
        "SELECT lower(hex(event_id)) FROM core_session WHERE tenant_id = {tenant_id:UUID} \
         UNION DISTINCT SELECT lower(hex(event_id)) FROM core_session_billing \
            WHERE tenant_id = {tenant_id:UUID} \
         UNION DISTINCT SELECT lower(hex(session_id)) FROM core_session_fact \
            WHERE tenant_id = {tenant_id:UUID}",
        std::slice::from_ref(&tenant_id),
    );
    let sessions: Vec<SessionId> = sessions
        .lines()
        .map(|session| session.parse().expect("32 hex digits"))
        .collect();
    for chunk in sessions.chunks(per_statement) {
        store_listed(ch, tenant, chunk);
    }
}

/// Stores the facts of `tenant`'s `sessions` in one statement, as a version newer than any before,
/// as the link loop's `core.session_facts` consumer stores the sessions a new row queues, whether
/// or not they have a session row.
fn store_listed(ch: &ClickHouse, tenant: TenantId, sessions: &[SessionId]) {
    let generation = ch
        .run("SELECT toUInt64(toUnixTimestamp64Nano(now64(9)))", &[])
        .trim()
        .to_owned();
    ch.run(
        &session_facts_insert_sql(SESSIONS_PARAM_SQL),
        &[
            ("tenant_id", tenant.to_string()),
            ("sessions", sessions_param(sessions)),
            (
                "linker_version",
                scry_schema::SESSION_FACTS_VERSION.to_string(),
            ),
            ("generation", generation),
        ],
    );
}

/// Stores `tenant`'s call lines, then its sessions' facts, as the link loop does before the list
/// reads a session's models and calls.
fn settle_every_session(ch: &ClickHouse, tenant: TenantId) {
    ch.store_call_lines(tenant);
    store_sessions(ch, tenant, 400);
}

/// Inserts session `n` of `tenant` at `ts` from `stream`, below `parent`, naming `root`.
fn insert_session(
    ch: &ClickHouse,
    tenant: TenantId,
    n: u32,
    ts: &str,
    stream: &str,
    parent: Option<u32>,
    root: Option<u32>,
) {
    let nullable = |value: Option<u32>| value.map_or_else(|| "NULL".to_owned(), id);
    let harness = stream.split('.').next().expect("a harness prefix");
    ch.run(
        &format!(
            "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness, cwd, \
             parent_session_id, root_session_id) VALUES \
             ('{tenant}', {}, '{ts}', '{stream}', '{harness}', '/work/{harness}', {}, {})",
            id(n),
            nullable(parent),
            nullable(root)
        ),
        &[],
    );
}

/// Inserts `linker`'s newest link batch of `unit`, holding each (kind, child, parent) edge of
/// `edges`.
fn insert_links(
    ch: &ClickHouse,
    tenant: TenantId,
    linker: &str,
    unit: u32,
    edges: &[(&str, u32, u32)],
) {
    let unit = id(unit);
    let mut values =
        format!("('{tenant}', '{linker}', 1, {unit}, 1, 1, {unit}, 'batch', {unit}, NULL)");
    for &(kind, child, parent) in edges {
        write!(
            values,
            ", ('{tenant}', '{linker}', 1, {unit}, 1, 1, {unit}, '{kind}', {}, {})",
            id(child),
            id(parent)
        )
        .expect("writing to a String can't fail");
    }
    ch.run(
        &format!(
            "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, \
             unit_version, unit_digest, kind, child_event_id, parent_event_id) VALUES {values}"
        ),
        &[],
    );
}

/// Inserts the newest link batch for session `child`'s unit, naming `root` its tree's root.
fn insert_root_link(ch: &ClickHouse, tenant: TenantId, child: u32, root: u32) {
    insert_links(
        ch,
        tenant,
        "test.linker",
        child,
        &[("root_session", child, root)],
    );
}

/// Inserts session `n`'s billing facet from Codex's OTel at `ts`.
fn insert_billing(ch: &ClickHouse, tenant: TenantId, n: u32, ts: &str) {
    ch.run(
        &format!(
            "INSERT INTO core_session_billing (tenant_id, event_id, ts, stream, harness_version) \
             VALUES ('{tenant}', {}, '{ts}', 'codex.otel', '0.165.0')",
            id(n)
        ),
        &[],
    );
}

/// Inserts model call `call` of session `n` at `ts`, as Codex's OTel writes it: a call facet.
fn insert_call(ch: &ClickHouse, tenant: TenantId, call: u32, n: u32, ts: &str) {
    ch.run(
        &format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
             requested_model) VALUES ('{tenant}', {}, '{ts}', 'codex.otel', {}, 'gpt-5.5')",
            id(call),
            id(n)
        ),
        &[],
    );
}

/// Inserts the sessions the list test pages through.
fn insert_list_fixture(ch: &ClickHouse, tenant: TenantId) {
    // Roots 1 to 3 a person started; 4 a program, known only from Codex's OTel billing facet; 5
    // a subagent naming root 1; 6 a subagent whose root only its link names; 7 started the day
    // before; 8 a Codex conversation quit before its first prompt, known only from its billing
    // facet and with no call. Session 2's rollout also has a billing facet, which keeps it a
    // person's.
    let transcript = "claude-code.transcript";
    let sessions = [
        (1, "2026-11-01 01:00:00", transcript, None, None),
        (2, "2026-11-01 02:00:00", "codex.rollout", None, None),
        (3, "2026-11-01 03:00:00", transcript, None, None),
        (5, "2026-11-01 05:00:00", transcript, Some(1), Some(1)),
        (6, "2026-11-01 06:00:00", transcript, Some(5), None),
        (7, "2026-10-31 23:00:00", transcript, None, None),
    ];
    for (n, ts, stream, parent, root) in sessions {
        insert_session(ch, tenant, n, ts, stream, parent, root);
    }
    insert_root_link(ch, tenant, 6, 1);
    insert_billing(ch, tenant, 4, "2026-11-01 04:00:00");
    insert_call(ch, tenant, 401, 4, "2026-11-01 04:00:02");
    insert_billing(ch, tenant, 2, "2026-11-01 02:00:01");
    insert_billing(ch, tenant, 8, "2026-11-01 08:00:00");
    insert_end(ch, tenant, 3, "2026-11-01 03:30:00", "error");
}

#[test]
#[ignore = "needs the services"]
fn the_list_pages_roots_newest_first_and_keeps_children_and_background_runs_apart() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_list_fixture(&ch, tenant);
    settle_every_session(&ch, tenant);

    let first = ch.reading(tenant).fetch_rows(&chronological_page(
        tenant,
        day(),
        Origin::Person,
        RootFilter::default(),
        None,
        2,
    ));
    let ids =
        |rows: &[scry_feature_sessions::RootRow]| rows.iter().map(|row| row.id).collect::<Vec<_>>();
    assert_eq!(ids(&first), [session(3), session(2)]);
    let last = first.last().expect("a full page");
    let second = ch.reading(tenant).fetch_rows(&chronological_page(
        tenant,
        day(),
        Origin::Person,
        RootFilter::default(),
        Some(last),
        2,
    ));
    assert_eq!(ids(&second), [session(1)]);
    let background = ch.reading(tenant).fetch_rows(&chronological_page(
        tenant,
        day(),
        Origin::Background,
        RootFilter::default(),
        None,
        10,
    ));
    assert_eq!(ids(&background), [session(4)]);
    let headers = store_and_read(&ch, tenant, &[session(4), session(2)]);
    let marks: Vec<_> = headers
        .iter()
        .map(|header| (header.id, header.is_background, header.harness.clone()))
        .collect();
    assert_eq!(
        marks,
        [
            (session(2), false, HarnessKind::Codex),
            (session(4), true, HarnessKind::Codex),
        ]
    );

    let failed = RootFilter {
        statuses: vec![StepStatus::Error],
        ..RootFilter::default()
    };
    let codex = RootFilter {
        harnesses: vec![HarnessKind::Codex],
        ..RootFilter::default()
    };
    for (filter, expected) in [(failed, session(3)), (codex, session(2))] {
        assert_eq!(
            fetch_page_ids(&ch, tenant, Origin::Person, filter, None, 10),
            [expected]
        );
    }

    let facets =
        ch.reading(tenant)
            .fetch_rows(&root_facets(day(), Origin::Person, &RootFilter::default()));
    let facet = |harness: HarnessKind, status: StepStatus, cwd: &str| FacetRow {
        harness,
        status,
        cwd: cwd.to_owned(),
        model: String::new(),
        project: String::new(),
        session_count: 1,
    };
    assert_eq!(
        facets,
        [
            facet(
                HarnessKind::ClaudeCode,
                StepStatus::Error,
                "/work/claude-code"
            ),
            facet(
                HarnessKind::ClaudeCode,
                StepStatus::Unknown,
                "/work/claude-code"
            ),
            facet(HarnessKind::Codex, StepStatus::Unknown, "/work/codex"),
        ]
    );
    // The call-less conversation counts in no facet either.
    assert_eq!(
        ch.reading(tenant).fetch_rows(&root_facets(
            day(),
            Origin::Background,
            &RootFilter::default()
        )),
        [FacetRow {
            model: "gpt-5.5".to_owned(),
            ..facet(HarnessKind::Codex, StepStatus::Unknown, "")
        }]
    );
}

/// Inserts session `n`'s hook facet, which states `cwd` as its folder.
fn insert_hook(ch: &ClickHouse, tenant: TenantId, n: u32, ts: &str, cwd: &str) {
    ch.run(
        &format!(
            "INSERT INTO core_session_hook (tenant_id, event_id, ts, stream, cwd) \
             VALUES ('{tenant}', {}, '{ts}', 'codex.hook', '{cwd}')",
            id(n)
        ),
        &[],
    );
}

/// Inserts session `n`'s `git_repository_url` event `event` at `ts`, stating `remote`, as a
/// Claude Code `user_prompt` event writes it.
fn insert_remote(ch: &ClickHouse, tenant: TenantId, event: u32, n: u32, ts: &str, remote: &str) {
    ch.run(
        &format!(
            "INSERT INTO core_session_event (tenant_id, event_id, ts, stream, session_id, kind, \
             title) VALUES ('{tenant}', {}, '{ts}', 'claude-code.otel', {}, \
             '{GIT_REPOSITORY_URL_EVENT_KIND}', '{remote}')",
            id(event),
            id(n)
        ),
        &[],
    );
}

// A Claude Code session's remote is its OTel prompts' session event, beside its transcript's row,
// which keeps its folder. A run that kept no transcript has no row, so its event alone stores it
// deleted, never as a person's session.
#[test]
#[ignore = "needs the services"]
fn a_claude_code_session_reads_its_remote_from_its_session_event_beside_its_row() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_session(
        &ch,
        tenant,
        71,
        "2026-11-01 08:00:00",
        "claude-code.transcript",
        None,
        None,
    );
    // A resumed run that states another remote later doesn't replace the first.
    for (event, ts, repository) in [
        (7101, "2026-11-01 08:00:09", "other"),
        (7102, "2026-11-01 08:00:02", "notes"),
    ] {
        insert_remote(
            &ch,
            tenant,
            event,
            71,
            ts,
            &format!("https://github.com/acme/{repository}"),
        );
    }
    insert_remote(
        &ch,
        tenant,
        7201,
        72,
        "2026-11-01 09:00:00",
        "https://github.com/acme/notes",
    );
    store_listed(&ch, tenant, &[71, 72].map(session));

    let headers = ch.fetch_rows(&stored_sessions(tenant, &[session(71), session(72)]));
    let read: Vec<_> = headers
        .iter()
        .map(|header| {
            (
                header.id,
                header.cwd.as_deref(),
                header.git_repository_url.as_deref(),
                header.is_background,
            )
        })
        .collect();
    assert_eq!(
        read,
        [(
            session(71),
            Some("/work/claude-code"),
            Some("https://github.com/acme/notes"),
            false
        )]
    );
}

#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
fn a_sessions_folder_survives_missing_billing_or_rollout_metadata() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let ts = "2026-11-01 01:00:00";
    // Cross a missing rollout, a rollout with no folder and a complete rollout with each
    // combination of hooks and billing. Hooks alone don't establish a session.
    let mut expected = Vec::new();
    for n in 1..=12 {
        let has_rollout = n > 4;
        let has_folder = n > 8;
        let has_billing = n % 4 >= 2;
        let has_hook = n % 2 == 1;
        if has_folder {
            insert_session(&ch, tenant, n, ts, "codex.rollout", None, None);
        } else if has_rollout {
            ch.run(
                "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness) \
                 SELECT {tenant_id:UUID}, unhex({session:String}), \
                     fromUnixTimestamp64Nano({ts_ns:Int64}, 'UTC'), 'codex.rollout', 'codex'",
                &[
                    ("tenant_id", tenant.to_string()),
                    ("session", session(n).to_string()),
                    ("ts_ns", instant_ns(0)),
                ],
            );
        }
        if has_billing {
            insert_billing(&ch, tenant, n, ts);
        }
        if has_hook {
            insert_hook(&ch, tenant, n, ts, "/work/hook");
        }
        if has_rollout || has_billing {
            let cwd = if has_folder {
                Some("/work/codex")
            } else {
                has_hook.then_some("/work/hook")
            };
            expected.push((session(n), !has_rollout, cwd));
        }
    }
    let roots: Vec<_> = (1..=12).map(session).collect();
    store_listed(&ch, tenant, &roots);
    let headers = ch.fetch_rows(&stored_sessions(tenant, &roots));
    let actual: Vec<_> = headers
        .iter()
        .map(|row| (row.id, row.is_background, row.cwd.as_deref()))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
#[ignore = "needs the services"]
fn every_listed_session_reads_its_folder_from_its_rollout_else_its_hooks() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    // 61 a Codex run with no rollout, known from its billing facet, a call and its hooks; 62 a
    // person's with a rollout, whose hooks name another folder.
    insert_billing(&ch, tenant, 61, "2026-11-01 06:00:00");
    insert_call(&ch, tenant, 6101, 61, "2026-11-01 06:00:02");
    insert_hook(&ch, tenant, 61, "2026-11-01 06:00:00", "/work/background");
    insert_session(
        &ch,
        tenant,
        62,
        "2026-11-01 07:00:00",
        "codex.rollout",
        None,
        None,
    );
    insert_billing(&ch, tenant, 62, "2026-11-01 07:00:01");
    insert_hook(&ch, tenant, 62, "2026-11-01 07:00:00", "/work/elsewhere");
    settle_every_session(&ch, tenant);

    let facet = |cwd: &str, model: &str| FacetRow {
        harness: HarnessKind::Codex,
        status: StepStatus::Unknown,
        cwd: cwd.to_owned(),
        model: model.to_owned(),
        project: String::new(),
        session_count: 1,
    };
    assert_eq!(
        ch.reading(tenant).fetch_rows(&root_facets(
            day(),
            Origin::Background,
            &RootFilter::default()
        )),
        [facet("/work/background", "gpt-5.5")]
    );
    assert_eq!(
        ch.reading(tenant)
            .fetch_rows(&root_facets(day(), Origin::Person, &RootFilter::default())),
        [facet("/work/codex", "")]
    );
    let in_folder = |cwd: &str| RootFilter {
        cwds: vec![cwd.to_owned()],
        ..RootFilter::default()
    };
    let background = ch.reading(tenant).fetch_rows(&chronological_page(
        tenant,
        day(),
        Origin::Background,
        in_folder("/work/background"),
        None,
        10,
    ));
    assert_eq!(
        background.iter().map(|row| row.id).collect::<Vec<_>>(),
        [session(61)]
    );

    let headers = store_and_read(&ch, tenant, &[session(61), session(62)]);
    let folders: Vec<_> = headers
        .iter()
        .map(|header| (header.id, header.cwd.as_deref()))
        .collect();
    assert_eq!(
        folders,
        [
            (session(61), Some("/work/background")),
            (session(62), Some("/work/codex")),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_session_whose_rows_straddle_a_range_end_is_a_persons_listed_once_from_its_first_row() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    // Codex's OTel writes the billing facet seconds before the rollout's first line, here on
    // either side of midnight.
    insert_billing(&ch, tenant, 51, "2026-11-01 23:59:55");
    insert_session(
        &ch,
        tenant,
        51,
        "2026-11-02 00:00:03",
        "codex.rollout",
        None,
        None,
    );
    insert_call(&ch, tenant, 5101, 51, "2026-11-02 00:00:10");
    settle_every_session(&ch, tenant);
    let next_day = TimeRange::new(at("2026-11-02T00:00:00Z"), at("2026-11-03T00:00:00Z"))
        .expect("a valid range");

    let page = |range: TimeRange, origin: Origin| {
        ch.reading(tenant)
            .fetch_rows(&chronological_page(
                tenant,
                range,
                origin,
                RootFilter::default(),
                None,
                10,
            ))
            .iter()
            .map(|row| (row.id, row.start))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        page(day(), Origin::Person),
        [(session(51), at("2026-11-01T23:59:55Z"))]
    );
    assert_eq!(page(day(), Origin::Background), []);
    assert_eq!(page(next_day, Origin::Person), []);
    assert_eq!(page(next_day, Origin::Background), []);
}

/// Inserts model call `call` of session `n` at `ts` from Claude Code's transcript, run on `model`.
fn insert_claude_call(ch: &ClickHouse, tenant: TenantId, call: u32, n: u32, ts: &str, model: &str) {
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, \
             requested_model, served_model) VALUES \
             ('{tenant}', {}, '{ts}', 'claude-code.transcript', {}, '{model}', '{model}')",
            id(call),
            id(n)
        ),
        &[],
    );
}

/// Inserts session `n`'s end at `ts` with `status`.
fn insert_end(ch: &ClickHouse, tenant: TenantId, n: u32, ts: &str, status: &str) {
    ch.run(
        &format!(
            "INSERT INTO core_session_end (tenant_id, event_id, ts, session_id, end_time, status) \
             VALUES ('{tenant}', {}, '{ts}', {}, '{ts}', '{status}')",
            id(9000 + n),
            id(n)
        ),
        &[],
    );
}

/// The ids of the page of `tenant`'s roots of `origin` that `filter` keeps, in `day()`.
fn fetch_page_ids(
    ch: &ClickHouse,
    tenant: TenantId,
    origin: Origin,
    filter: RootFilter,
    after: Option<&scry_feature_sessions::RootRow>,
    limit: u32,
) -> Vec<SessionId> {
    ch.reading(tenant)
        .fetch_rows(&chronological_page(
            tenant,
            day(),
            origin,
            filter,
            after,
            limit,
        ))
        .iter()
        .map(|row| row.id)
        .collect()
}

/// Inserts the sessions of `the_list_keeps_and_counts_its_roots_by_their_stored_facts`.
fn insert_rules_fixture(ch: &ClickHouse, tenant: TenantId) {
    let transcript = "claude-code.transcript";
    // Roots 21 to 23 and Codex's 25 a person started; 24 a subagent of 21; 26 and 27 background
    // runs, 27 with no call; 28 a root whose rows go after it is stored; 29 started the day before.
    for (n, ts, stream, parent) in [
        (21, "2026-11-01 01:00:00", transcript, None),
        (22, "2026-11-01 02:00:00", transcript, None),
        (23, "2026-11-01 03:00:00", transcript, None),
        (24, "2026-11-01 05:00:00", transcript, Some(21)),
        (25, "2026-11-01 06:00:00", "codex.rollout", None),
        (28, "2026-11-01 09:00:00", transcript, None),
        (29, "2026-10-31 23:00:00", transcript, None),
    ] {
        insert_session(ch, tenant, n, ts, stream, parent, parent);
    }
    // 21 ran sonnet twice and opus once, so sonnet; its subagent ran opus, which isn't 21's; 25's
    // call is an OTel facet.
    for (call, n, ts, model) in [
        (2101, 21, "2026-11-01 01:00:01", "claude-sonnet-4-5"),
        (2102, 21, "2026-11-01 01:00:02", "claude-sonnet-4-5"),
        (2103, 21, "2026-11-01 01:00:03", "claude-opus-4-5"),
        (2401, 24, "2026-11-01 05:00:01", "claude-opus-4-5"),
        (2301, 23, "2026-11-01 03:00:01", "claude-opus-4-5"),
    ] {
        insert_claude_call(ch, tenant, call, n, ts, model);
    }
    insert_call(ch, tenant, 2501, 25, "2026-11-01 06:00:02");
    insert_billing(ch, tenant, 26, "2026-11-01 07:00:00");
    insert_call(ch, tenant, 2601, 26, "2026-11-01 07:00:02");
    insert_billing(ch, tenant, 27, "2026-11-01 08:00:00");
    // 21 ended ok and 25 in error; 22 ended in error but a turn started after, so that end isn't its
    // own and it reads unknown; 23 never ended.
    insert_end(ch, tenant, 21, "2026-11-01 01:30:00", "ok");
    insert_end(ch, tenant, 25, "2026-11-01 06:30:00", "error");
    insert_end(ch, tenant, 22, "2026-11-01 02:30:00", "error");
    ch.run(
        &format!(
            "INSERT INTO core_turn (tenant_id, event_id, ts, stream, session_id) VALUES \
             ('{tenant}', {}, '2026-11-01 02:45:00', '{transcript}', {})",
            id(2201),
            id(22)
        ),
        &[],
    );
}

/// Each filter of the rules fixture, alone and together, with the roots it keeps, newest first.
fn filter_cases() -> Vec<(RootFilter, Vec<u32>)> {
    vec![
        (
            RootFilter {
                harnesses: vec![HarnessKind::Codex],
                ..RootFilter::default()
            },
            vec![25],
        ),
        (
            RootFilter {
                harnesses: vec![HarnessKind::ClaudeCode],
                ..RootFilter::default()
            },
            vec![23, 22, 21],
        ),
        (
            RootFilter {
                statuses: vec![StepStatus::Unknown],
                ..RootFilter::default()
            },
            vec![23, 22],
        ),
        (
            RootFilter {
                statuses: vec![StepStatus::Ok, StepStatus::Error],
                ..RootFilter::default()
            },
            vec![25, 21],
        ),
        (
            RootFilter {
                models: vec!["claude-sonnet-4-5".to_owned()],
                ..RootFilter::default()
            },
            vec![21],
        ),
        (
            RootFilter {
                models: vec![String::new()],
                ..RootFilter::default()
            },
            vec![22],
        ),
        (
            RootFilter {
                cwds: vec!["/work/codex".to_owned()],
                ..RootFilter::default()
            },
            vec![25],
        ),
        (
            RootFilter {
                harnesses: vec![HarnessKind::ClaudeCode],
                statuses: vec![StepStatus::Unknown],
                models: vec!["claude-opus-4-5".to_owned()],
                ..RootFilter::default()
            },
            vec![23],
        ),
    ]
}

/// The facets of the rules fixture count each combination of values once per root, apart for each
/// origin, and each facet under the other facets' filters.
fn assert_rules_facets(ch: &ClickHouse, tenant: TenantId) {
    let facet = |harness, status, cwd: &str, model: &str| FacetRow {
        harness,
        status,
        cwd: cwd.to_owned(),
        model: model.to_owned(),
        project: String::new(),
        session_count: 1,
    };
    let facets =
        ch.reading(tenant)
            .fetch_rows(&root_facets(day(), Origin::Person, &RootFilter::default()));
    assert_eq!(
        facets,
        [
            facet(
                HarnessKind::ClaudeCode,
                StepStatus::Ok,
                "/work/claude-code",
                "claude-sonnet-4-5"
            ),
            facet(
                HarnessKind::ClaudeCode,
                StepStatus::Unknown,
                "/work/claude-code",
                ""
            ),
            facet(
                HarnessKind::ClaudeCode,
                StepStatus::Unknown,
                "/work/claude-code",
                "claude-opus-4-5"
            ),
            facet(
                HarnessKind::Codex,
                StepStatus::Error,
                "/work/codex",
                "gpt-5.5"
            ),
        ]
    );
    assert_eq!(
        ch.reading(tenant).fetch_rows(&root_facets(
            day(),
            Origin::Background,
            &RootFilter::default()
        )),
        [facet(
            HarnessKind::Codex,
            StepStatus::Unknown,
            "",
            "gpt-5.5"
        )]
    );
    let in_codex = RootFilter {
        harnesses: vec![HarnessKind::Codex],
        ..RootFilter::default()
    };
    let facets_in_codex = count_facets(&facets, &in_codex);
    let value_counts = |counts: &[FacetCount]| {
        counts
            .iter()
            .map(|count| (count.value.clone(), count.session_count))
            .collect::<Vec<_>>()
    };
    assert_eq!(facets_in_codex.session_count, 1);
    assert_eq!(
        value_counts(&facets_in_codex.harness),
        [("claude-code".to_owned(), 3), ("codex".to_owned(), 1)]
    );
    assert_eq!(
        value_counts(&facets_in_codex.status),
        [("error".to_owned(), 1)]
    );
}

/// The ids of the page of `tenant`'s people's roots with no filter, in `day()`.
fn fetch_person_page_ids(ch: &ClickHouse, tenant: TenantId) -> Vec<SessionId> {
    fetch_page_ids(ch, tenant, Origin::Person, RootFilter::default(), None, 10)
}

fn insert_tool_filter_fixture(ch: &ClickHouse, tenant: TenantId, other: TenantId) {
    for who in [tenant, other] {
        insert_list_fixture(ch, who);
        settle_every_session(ch, who);
    }
    // The tool ran in a child, outside the list's root-start range. Two matching calls still
    // select its root only once, and another tenant's identically named root has no effect.
    for (who, child) in [(tenant, 5), (other, 2)] {
        insert_links(ch, who, SESSION_STEPS_CONSUMER, child, &[]);
        for (step, kind, tool_kind, name, server, skill, agent, event, command) in [
            (501, "tool_call", "builtin", "Bash", "", "", "", "", ""),
            (502, "tool_call", "builtin", "Bash", "", "", "", "", ""),
            (
                503,
                "tool_call",
                "mcp",
                "mcp__example__read",
                "example",
                "",
                "",
                "",
                "",
            ),
            (504, "tool_call", "skill", "Skill", "", "review", "", "", ""),
            (
                505,
                "tool_call",
                "subagent",
                "Agent",
                "",
                "",
                "explorer",
                "",
                "",
            ),
            (
                506,
                "hook_run",
                "",
                "",
                "",
                "",
                "",
                "PreToolUse",
                "check: fast",
            ),
        ] {
            ch.run(
                &format!(
                    "INSERT INTO core_session_step (tenant_id, session_id, linker_version, \
                     generation, event_id, ts, start, stream, kind, tool_kind, name, server, \
                     skill_name, subagent_type, event, command, shell_stages) VALUES \
                     ('{who}', {}, 1, 1, {}, '2026-11-02 01:00:00', '2026-11-02 01:00:00', \
                      'claude-code.transcript', {{kind:String}}, {{tool_kind:String}}, \
                      {{name:String}}, {{server:String}}, {{skill:String}}, {{agent:String}}, \
                      {{event:String}}, {{command:String}}, [('git', 'status')])",
                    id(child),
                    id(step),
                ),
                &[
                    ("kind", kind.into()),
                    ("tool_kind", tool_kind.into()),
                    ("name", name.into()),
                    ("server", server.into()),
                    ("skill", skill.into()),
                    ("agent", agent.into()),
                    ("event", event.into()),
                    ("command", command.into()),
                ],
            );
        }
    }
}

#[test]
#[ignore = "needs the services"]
fn a_tool_filter_matches_children_once_and_only_the_newest_visible_steps_of_its_tenant() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let other = ch.new_tenant();
    insert_tool_filter_fixture(&ch, tenant, other);
    for selector in [
        "builtin:Bash",
        "shell:git",
        "shell:git status",
        "mcp:example",
        "skill:review",
        "subagent:explorer",
        "hook:PreToolUse",
        "hook:PreToolUse: check: fast",
    ] {
        let filter = RootFilter {
            tool: Some(selector.parse().expect("a tool selector")),
            ..RootFilter::default()
        };
        assert_eq!(
            fetch_page_ids(&ch, tenant, Origin::Person, filter.clone(), None, 1),
            [session(1)],
            "{selector}"
        );
        assert_eq!(
            fetch_page_ids(&ch, other, Origin::Person, filter.clone(), None, 1),
            [session(2)],
            "{selector}: a root's own step"
        );
        let rows = ch
            .reading(tenant)
            .fetch_rows(&root_facets(day(), Origin::Person, &filter));
        assert_eq!(count_facets(&rows, &filter).session_count, 1, "{selector}");
    }
    for selector in [
        "builtin:Read",
        "shell:rg",
        "shell:git commit",
        "mcp:another",
        "skill:another",
        "subagent:another",
        "hook:PostToolUse",
        "hook:PreToolUse: another",
    ] {
        let filter = RootFilter {
            tool: Some(selector.parse().expect("a selector")),
            ..RootFilter::default()
        };
        assert_eq!(
            fetch_page_ids(&ch, tenant, Origin::Person, filter.clone(), None, 10),
            [],
            "{selector}"
        );
        let rows = ch
            .reading(tenant)
            .fetch_rows(&root_facets(day(), Origin::Person, &filter));
        assert_eq!(count_facets(&rows, &filter).session_count, 0, "{selector}");
    }

    // A newer empty header hides every old tool step even before old rows are deleted.
    ch.run(
        &format!("INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, unit_version, unit_digest, kind, child_event_id) VALUES ('{tenant}', '{SESSION_STEPS_CONSUMER}', 1, {}, 2, 1, {}, 'batch', {})", id(5), id(5), id(5)),
        &[],
    );
    let filter = RootFilter {
        tool: Some("builtin:Bash".parse().expect("a selector")),
        ..RootFilter::default()
    };
    assert_eq!(
        fetch_page_ids(&ch, tenant, Origin::Person, filter.clone(), None, 10),
        []
    );
    let rows = ch
        .reading(tenant)
        .fetch_rows(&root_facets(day(), Origin::Person, &filter));
    assert_eq!(count_facets(&rows, &filter).session_count, 0);
}

/// The rules the list keeps and counts its roots by, over roots and a subagent, background runs, a
/// session active after its end, a deleted session and two harnesses.
#[test]
#[ignore = "needs the services"]
fn the_list_keeps_and_counts_its_roots_by_their_stored_facts() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_rules_fixture(&ch, tenant);
    settle_every_session(&ch, tenant);
    let person_page =
        |filter: RootFilter| fetch_page_ids(&ch, tenant, Origin::Person, filter, None, 10);
    assert_eq!(
        person_page(RootFilter::default()),
        [28, 25, 23, 22, 21].map(session)
    );

    // A session whose rows are gone is stored deleted and leaves the list.
    ch.run(
        &format!(
            "DELETE FROM core_session WHERE tenant_id = '{tenant}' AND event_id = {}",
            id(28)
        ),
        &[],
    );
    settle_every_session(&ch, tenant);
    assert_eq!(
        person_page(RootFilter::default()),
        [25, 23, 22, 21].map(session)
    );
    // Background runs list apart, without the one that made no call.
    assert_eq!(
        fetch_page_ids(
            &ch,
            tenant,
            Origin::Background,
            RootFilter::default(),
            None,
            10
        ),
        [session(26)]
    );

    // Each filter, alone and together.
    for (filter, expected) in filter_cases() {
        assert_eq!(
            person_page(filter.clone()),
            expected.into_iter().map(session).collect::<Vec<_>>(),
            "{filter:?}"
        );
    }

    // Paging keeps the order and the cursor.
    let first = ch.reading(tenant).fetch_rows(&chronological_page(
        tenant,
        day(),
        Origin::Person,
        RootFilter::default(),
        None,
        2,
    ));
    let last = first.last().expect("a full page");
    assert_eq!(
        fetch_page_ids(
            &ch,
            tenant,
            Origin::Person,
            RootFilter::default(),
            Some(last),
            2
        ),
        [22, 21].map(session)
    );

    assert_rules_facets(&ch, tenant);
}

/// A session's own row names a parent but no root, so it roots its own tree until it is stored
/// again after its root link lands, as the stored session page's tree does.
#[test]
#[ignore = "needs the services"]
fn a_root_link_moves_a_session_off_the_list_only_when_the_session_is_stored_again() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let transcript = "claude-code.transcript";
    insert_session(
        &ch,
        tenant,
        31,
        "2026-11-01 01:00:00",
        transcript,
        None,
        None,
    );
    insert_session(
        &ch,
        tenant,
        32,
        "2026-11-01 02:00:00",
        transcript,
        Some(31),
        None,
    );
    settle_every_session(&ch, tenant);
    assert_eq!(fetch_person_page_ids(&ch, tenant), [32, 31].map(session));

    insert_root_link(&ch, tenant, 32, 31);
    assert_eq!(fetch_person_page_ids(&ch, tenant), [32, 31].map(session));
    settle_every_session(&ch, tenant);
    assert_eq!(fetch_person_page_ids(&ch, tenant), [session(31)]);
}

/// A session with no stored row isn't listed, and lists once its row is stored.
#[test]
#[ignore = "needs the services"]
fn a_new_session_lists_once_its_row_is_stored() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let transcript = "claude-code.transcript";
    insert_session(
        &ch,
        tenant,
        33,
        "2026-11-01 01:00:00",
        transcript,
        None,
        None,
    );
    settle_every_session(&ch, tenant);
    insert_session(
        &ch,
        tenant,
        34,
        "2026-11-01 02:00:00",
        transcript,
        None,
        None,
    );
    assert_eq!(fetch_person_page_ids(&ch, tenant), [session(33)]);
    settle_every_session(&ch, tenant);
    assert_eq!(fetch_person_page_ids(&ch, tenant), [34, 33].map(session));
}

/// A session whose row names its own id as its root lists as a root, as its stored tree places it.
#[test]
#[ignore = "needs the services"]
fn a_session_naming_itself_its_root_lists_as_a_root() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_session(
        &ch,
        tenant,
        35,
        "2026-11-01 01:00:00",
        "claude-code.transcript",
        None,
        Some(35),
    );
    settle_every_session(&ch, tenant);
    assert_eq!(
        fetch_page_ids(&ch, tenant, Origin::Person, RootFilter::default(), None, 10),
        [session(35)]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_tree_resolves_each_root_from_the_link_else_the_row_else_itself() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_session(
        &ch,
        tenant,
        11,
        "2026-11-01 01:00:00",
        "claude-code.transcript",
        None,
        None,
    );
    insert_session(
        &ch,
        tenant,
        12,
        "2026-11-01 01:01:00",
        "claude-code.transcript",
        Some(11),
        Some(11),
    );
    // Its row names 12 as the root; the link, written once 12's row arrived, names 11.
    insert_session(
        &ch,
        tenant,
        13,
        "2026-11-01 01:02:00",
        "claude-code.transcript",
        Some(12),
        Some(12),
    );
    insert_root_link(&ch, tenant, 13, 11);
    insert_session(
        &ch,
        tenant,
        14,
        "2026-11-01 01:03:00",
        "claude-code.transcript",
        None,
        None,
    );

    let roots = ch.fetch_rows(&session_roots(tenant, &[session(13), session(14)]));
    let pairs: Vec<_> = roots.iter().map(|row| (row.id, row.root_id)).collect();
    assert_eq!(
        pairs,
        [(session(13), session(11)), (session(14), session(14))]
    );

    let members = store_and_read(&ch, tenant, &[session(11)]);
    let ids: Vec<_> = members.iter().map(|row| row.id).collect();
    assert_eq!(ids, [session(11), session(12), session(13)]);
    assert!(members.iter().all(|row| row.root_session_id == session(11)));
}

/// Inserts session `n`'s turns, calls, tool calls with their ends and Codex items, an error, two
/// waits, two titles and a later branch event, and one pull request named twice.
#[expect(
    clippy::too_many_lines,
    reason = "one insert per table the session's facts read"
)]
fn insert_facts(ch: &ClickHouse, tenant: TenantId, n: u32) {
    let s = id(n);
    let inserts = [
        format!(
            "INSERT INTO core_turn (tenant_id, event_id, ts, stream, session_id, started_by) VALUES \
             ('{tenant}', {}, '2026-11-01 01:00:01', 'claude-code.transcript', {s}, 'person'), \
             ('{tenant}', {}, '2026-11-01 01:00:30', 'claude-code.transcript', {s}, 'harness')",
            id(1001),
            id(1002)
        ),
        // Four calls of models with no price: tokens count, cost leaves them out. unpriced-a has
        // three calls of one line each; unpriced-b's one call has four iterations, so four
        // lines, which rank it first by lines and second by calls. The fourth call comes a year
        // after the session started, and still counts.
        format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, served_model, \
             input_uncached, cache_read, output) VALUES \
             ('{tenant}', {}, '2026-11-01 01:00:02', 'claude-code.transcript', {s}, 'unpriced-a', 10, 100, 5), \
             ('{tenant}', {}, '2026-11-01 01:00:40', 'claude-code.transcript', {s}, 'unpriced-a', 20, 200, 7), \
             ('{tenant}', {}, '2026-11-01 01:00:35', 'claude-code.transcript', {s}, 'unpriced-b', 0, 0, 4), \
             ('{tenant}', {}, '2027-11-01 01:00:00', 'claude-code.transcript', {s}, 'unpriced-a', 0, 0, 1)",
            id(1003),
            id(1004),
            id(1017),
            id(1021)
        ),
        format!(
            "INSERT INTO core_claude_code_llm_call_iteration (tenant_id, event_id, ts, stream, \
             session_id, parent_event_id, iteration, model, output) VALUES \
             ('{tenant}', {}, '2026-11-01 01:00:35', 'claude-code.transcript', {s}, {call}, 1, 'unpriced-b', 1), \
             ('{tenant}', {}, '2026-11-01 01:00:35', 'claude-code.transcript', {s}, {call}, 2, 'unpriced-b', 1), \
             ('{tenant}', {}, '2026-11-01 01:00:35', 'claude-code.transcript', {s}, {call}, 3, 'unpriced-b', 1), \
             ('{tenant}', {}, '2026-11-01 01:00:35', 'claude-code.transcript', {s}, {call}, 4, 'unpriced-b', 1)",
            id(1018),
            id(1019),
            id(1020),
            id(1022),
            call = id(1017)
        ),
        // Three Claude Code calls, one failed and one ok; two Codex calls whose ends say
        // `unknown`, as a Codex output's does, and whose items say one failed and one was denied;
        // and a Codex inner command whose end says it failed and whose item holds no status.
        format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, name, status) VALUES \
             ('{tenant}', {}, '2026-11-01 01:00:03', 'claude-code.transcript', {s}, 'Bash', 'unknown'), \
             ('{tenant}', {}, '2026-11-01 01:00:04', 'claude-code.transcript', {s}, 'Edit', 'unknown'), \
             ('{tenant}', {}, '2026-11-01 01:00:05', 'claude-code.transcript', {s}, 'Read', 'unknown'), \
             ('{tenant}', {}, '2026-11-01 01:00:12', 'codex.rollout', {s}, 'exec_command', 'unknown'), \
             ('{tenant}', {}, '2026-11-01 01:00:13', 'codex.rollout', {s}, 'apply_patch', 'unknown'), \
             ('{tenant}', {}, '2026-11-01 01:00:15', 'codex.rollout', {s}, 'exec_command', 'error')",
            id(1005),
            id(1006),
            id(1007),
            id(1023),
            id(1024),
            id(1025)
        ),
        format!(
            "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, end_time, status) VALUES \
             ('{tenant}', {}, '2026-11-01 01:00:04', 'claude-code.transcript', {s}, '2026-11-01 01:00:04', 'error'), \
             ('{tenant}', {}, '2026-11-01 01:00:05', 'claude-code.transcript', {s}, '2026-11-01 01:00:05', 'ok'), \
             ('{tenant}', {}, '2026-11-01 01:00:13', 'codex.rollout', {s}, '2026-11-01 01:00:13', 'unknown'), \
             ('{tenant}', {}, '2026-11-01 01:00:14', 'codex.rollout', {s}, '2026-11-01 01:00:14', 'unknown'), \
             ('{tenant}', {}, '2026-11-01 01:00:16', 'codex.rollout', {s}, '2026-11-01 01:00:16', 'error')",
            id(1005),
            id(1006),
            id(1023),
            id(1024),
            id(1025)
        ),
        format!(
            "INSERT INTO core_codex_tool_call_item (tenant_id, event_id, ts, stream, session_id, end_time, status) VALUES \
             ('{tenant}', {}, '2026-11-01 01:00:13', 'codex.rollout', {s}, '2026-11-01 01:00:13', 'error'), \
             ('{tenant}', {}, '2026-11-01 01:00:14', 'codex.rollout', {s}, '2026-11-01 01:00:14', 'denied'), \
             ('{tenant}', {}, '2026-11-01 01:00:16', 'codex.rollout', {s}, '2026-11-01 01:00:16', NULL)",
            id(1023),
            id(1024),
            id(1025)
        ),
        format!(
            "INSERT INTO core_error (tenant_id, event_id, ts, stream, session_id, class, is_retryable) VALUES \
             ('{tenant}', {}, '2026-11-01 01:00:06', 'claude-code.transcript', {s}, 'overloaded', true)",
            id(1008)
        ),
        // Two waits as the normalizers write them, with no end on the wait's own row: the first
        // ends under an id of its own, which an `end_of` link in its turn joins to it; the
        // second's end record names the wait, so the end shares its id.
        format!(
            "INSERT INTO core_wait (tenant_id, event_id, ts, stream, session_id, turn_id, start_time, kind) VALUES \
             ('{tenant}', {}, '2026-11-01 01:00:07', 'claude-code.hook', {s}, {}, '2026-11-01 01:00:07', 'permission'), \
             ('{tenant}', {}, '2026-11-01 01:00:10', 'claude-code.hook', {s}, {}, '2026-11-01 01:00:10', 'user_input')",
            id(1009),
            id(1001),
            id(1015),
            id(1002)
        ),
        format!(
            "INSERT INTO core_wait_end (tenant_id, event_id, ts, stream, session_id, end_time, status) VALUES \
             ('{tenant}', {}, '2026-11-01 01:00:09.5', 'claude-code.otel', {s}, '2026-11-01 01:00:09.5', 'ok'), \
             ('{tenant}', {}, '2026-11-01 01:00:11', 'claude-code.hook', {s}, '2026-11-01 01:00:11', 'ok')",
            id(1014),
            id(1015)
        ),
        format!(
            "INSERT INTO core_session_event (tenant_id, event_id, ts, stream, session_id, kind, title) VALUES \
             ('{tenant}', {}, '2026-11-01 01:00:00', 'claude-code.transcript', {s}, 'ai-title', 'First'), \
             ('{tenant}', {}, '2026-11-01 01:00:50', 'claude-code.transcript', {s}, 'custom-title', 'Renamed'), \
             ('{tenant}', {}, '2026-11-01 01:00:55', 'claude-code.transcript', {s}, 'git_branch', 'feature/x')",
            id(1010),
            id(1011),
            id(1016)
        ),
        format!(
            "INSERT INTO core_artifact (tenant_id, event_id, ts, stream, session_id, kind, url, repository, number) VALUES \
             ('{tenant}', {}, '2026-11-01 01:00:20', 'claude-code.transcript', {s}, 'pull_request', \
              'https://example.com/acme/notes/pull/7', 'acme/notes', 7), \
             ('{tenant}', {}, '2026-11-01 01:00:45', 'claude-code.transcript', {s}, 'pull_request', \
              'https://example.com/acme/notes/pull/7', 'acme/notes', 7)",
            id(1012),
            id(1013)
        ),
    ];
    for insert in inserts {
        ch.run(&insert, &[]);
    }
    insert_links(
        ch,
        tenant,
        "claude-code.wait",
        1001,
        &[("end_of", 1014, 1009)],
    );
    ch.store_call_lines(tenant);
}

// Its cost read is the tree test's, so it runs on a database of its own for the same reason.
#[test]
#[ignore = "needs the services"]
fn a_sessions_facts_count_its_own_rows_and_keep_its_header() {
    let database = DedicatedDatabase::new("session-facts");
    let ch = ClickHouse::migrated((*database).clone(), &[core_migrations()], site_tenant());
    let tenant = ch.new_tenant();
    // Another tenant's copy of the same rows, which a read without its tenant condition counts.
    let other = ch.new_tenant();
    for owner in [tenant, other] {
        insert_session(
            &ch,
            owner,
            21,
            "2026-11-01 01:00:00",
            "claude-code.transcript",
            None,
            None,
        );
        insert_facts(&ch, owner, 21);
    }

    let headers = store_and_read(&ch, tenant, &[session(21)]);
    let [header] = headers.as_slice() else {
        panic!("one header, not {headers:?}");
    };
    assert_eq!(header.title.as_deref(), Some("Renamed"));
    assert_eq!(header.root_session_id, session(21));
    assert!(!header.is_background);
    assert_eq!(header.end, None);

    let StoredSessionRow {
        turn_count,
        harness_turn_count,
        tool_call_count,
        failed_tool_call_count,
        denied_tool_call_count,
        error_count,
        retryable_error_count,
        wait_count,
        wait_ms,
        last_activity_at,
        artifacts,
        ..
    } = header;
    assert_eq!(
        (*turn_count, *harness_turn_count, header.llm_call_count),
        (2, 1, 4)
    );
    assert_eq!(
        (
            *tool_call_count,
            *failed_tool_call_count,
            *denied_tool_call_count
        ),
        (6, 3, 1)
    );
    assert_eq!((*error_count, *retryable_error_count), (1, 1));
    assert_eq!((*wait_count, *wait_ms), (2, 2500 + 1000));
    assert_eq!(
        (header.input_uncached, header.cache_read, header.output),
        (30, 300, 17)
    );
    assert_eq!(
        (header.unknown_nano_usd, header.unpriced_line_count),
        (0, 7)
    );
    // Ranked by calls, not by lines.
    assert_eq!(header.models, ["unpriced-a", "unpriced-b"]);
    assert_eq!(*last_activity_at, Some(at("2027-11-01T01:00:00Z")));

    let [pull] = artifacts.as_slice() else {
        panic!("one artifact, not {artifacts:?}");
    };
    assert_eq!(
        (&pull.artifact, pull.first_seen_at, pull.last_seen_at),
        (
            &Artifact::PullRequest {
                repository: "acme/notes".into(),
                number: 7
            },
            at("2026-11-01T01:00:20Z"),
            at("2026-11-01T01:00:45Z")
        )
    );
}

#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
fn grouped_session_cost_keeps_missing_usage_apart_from_zero_tokens() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_session(
        &ch,
        tenant,
        21,
        "2026-11-01 01:00:00",
        "claude-code.transcript",
        None,
        None,
    );
    // The two side requests share every price key. Only one reported any token counts.
    ch.run(
        "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
         requested_model, check_output) VALUES \
         ({tenant_id:UUID}, unhex({missing:String}), fromUnixTimestamp64Nano({first_ns:Int64}, 'UTC'), \
          'claude-code.otel', unhex({session:String}), 'model', NULL), \
         ({tenant_id:UUID}, unhex({zero:String}), fromUnixTimestamp64Nano({last_ns:Int64}, 'UTC'), \
          'claude-code.otel', unhex({session:String}), 'model', 0)",
        &[
            ("tenant_id", tenant.to_string()),
            ("session", session(21).to_string()),
            ("missing", event(22).to_string()),
            ("zero", event(23).to_string()),
            ("first_ns", instant_ns(1)),
            ("last_ns", instant_ns(2)),
        ],
    );
    ch.store_call_lines(tenant);
    let headers = store_and_read(&ch, tenant, &[session(21)]);
    let [header] = headers.as_slice() else {
        panic!("one header, not {headers:?}");
    };
    assert_eq!(header.llm_call_count, 2);
    assert_eq!(header.unpriced_line_count, 1);
}

#[test]
#[ignore = "needs the services"]
fn a_sessions_pull_requests_list_the_repository_it_last_named_first_highest_number_first() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_session(
        &ch,
        tenant,
        31,
        "2026-11-01 01:00:00",
        "claude-code.transcript",
        None,
        None,
    );
    // (event, time, repository, number): acme/scry's lower number is the last named.
    let pull_requests = [
        (3101, "01:00:10", "acme/notes", 7),
        (3102, "01:00:15", "acme/scry", 5),
        (3103, "01:00:20", "acme/notes", 12),
        (3104, "01:00:30", "acme/scry", 3),
    ]
    .map(|(event, time, repository, number)| {
        format!(
            "('{tenant}', {}, '2026-11-01 {time}', 'claude-code.transcript', {}, 'pull_request', \
             'https://example.com/{repository}/pull/{number}', '{repository}', {number})",
            id(event),
            id(31)
        )
    });
    // (event, time, name): the frame named last sorts first by its URL.
    let frames = [(3105, "01:00:40", "b"), (3106, "01:00:45", "a")].map(|(event, time, name)| {
        format!(
            "('{tenant}', {}, '2026-11-01 {time}', 'claude-code.transcript', {}, 'frame', \
             'https://example.com/frames/{name}', NULL, NULL)",
            id(event),
            id(31)
        )
    });
    let values = [pull_requests.join(", "), frames.join(", ")].join(", ");
    ch.run(
        &format!(
            "INSERT INTO core_artifact (tenant_id, event_id, ts, stream, session_id, kind, url, \
             repository, number) VALUES {values}"
        ),
        &[],
    );

    let [stored] =
        <[_; 1]>::try_from(store_and_read(&ch, tenant, &[session(31)])).expect("one session");
    let urls: Vec<&str> = stored
        .artifacts
        .iter()
        .map(|row| row.url.trim_start_matches("https://example.com/"))
        .collect();
    assert_eq!(
        urls,
        [
            "frames/a",
            "frames/b",
            "acme/scry/pull/5",
            "acme/scry/pull/3",
            "acme/notes/pull/12",
            "acme/notes/pull/7",
        ]
    );
}

/// Inserts session `n`'s `gh` shell calls `calls`, each as (call, start, subcommand, status), as
/// a call that ended when it started.
fn insert_gh_calls(ch: &ClickHouse, tenant: TenantId, n: u32, calls: &[(u32, &str, &str, &str)]) {
    for &(call, time, subcommand, status) in calls {
        ch.run(
            &format!(
                "INSERT INTO core_tool_call_shell (tenant_id, event_id, session_id, ts, stream, \
                 parse_status, stages) VALUES ('{tenant}', {call}, {session}, \
                 '2026-11-01 {time}', 'claude-code.transcript', 'clean', \
                 [('cd', NULL), ('gh', '{subcommand}')])",
                call = id(call),
                session = id(n)
            ),
            &[],
        );
        ch.run(
            &format!(
                "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, \
                 end_time, status) VALUES ('{tenant}', {call}, '2026-11-01 {time}', \
                 'claude-code.transcript', {session}, '2026-11-01 {time}', '{status}')",
                call = id(call),
                session = id(n)
            ),
            &[],
        );
    }
}

#[test]
#[ignore = "needs the services"]
fn a_session_opened_the_pull_request_its_create_names_first_or_its_source_states() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_session(
        &ch,
        tenant,
        33,
        "2026-11-01 01:00:00",
        "claude-code.transcript",
        None,
        None,
    );
    // A create that ended ok, a view, and a failed create.
    insert_gh_calls(
        &ch,
        tenant,
        33,
        &[
            (3301, "01:00:05", "pr create", "ok"),
            (3302, "01:00:30", "pr view", "ok"),
            (3303, "01:01:00", "pr create", "error"),
        ],
    );
    // Session 34 runs no create, and names #30 between 33's create and #9.
    insert_session(
        &ch,
        tenant,
        34,
        "2026-11-01 01:00:00",
        "claude-code.transcript",
        None,
        None,
    );
    // (event, session, second, path, stated role): #4 is named before the create, #9 first after
    // it among the rows that state no role, #11 after #9, #12 after the failed create; T3 Code
    // states #20's and #21's roles, and #22's, which it names between the create and #9.
    let artifacts = [
        (3311, 33, "00:02", "pull/4", None),
        (3312, 33, "00:08", "pull/9", None),
        (3313, 33, "00:40", "pull/9", None),
        (3314, 33, "00:35", "pull/11", None),
        (3315, 33, "01:05", "pull/12", None),
        (3316, 33, "00:01", "pull/20", Some("opened")),
        (3317, 33, "00:01", "pull/21", Some("referenced")),
        (3318, 33, "00:06", "pull/22", Some("referenced")),
        (3319, 33, "00:03", "frames/a", None),
        (3411, 34, "00:07", "pull/30", None),
    ]
    .map(|(event, owner, second, path, role)| {
        let attributes = role.map_or_else(
            || "map()".to_owned(),
            |role| format!("map('{ARTIFACT_ROLE_ATTRIBUTE}', '{role}')"),
        );
        let (kind, repository, number) = match path.strip_prefix("pull/") {
            Some(number) => ("pull_request", "'acme/notes'", number),
            None => ("frame", "NULL", "NULL"),
        };
        format!(
            "('{tenant}', {}, '2026-11-01 01:{second}', 'claude-code.transcript', {attributes}, \
             {}, '{kind}', 'https://example.com/acme/notes/{path}', {repository}, {number})",
            id(event),
            id(owner)
        )
    });
    ch.run(
        &format!(
            "INSERT INTO core_artifact (tenant_id, event_id, ts, stream, attributes, session_id, \
             kind, url, repository, number) VALUES {}",
            artifacts.join(", ")
        ),
        &[],
    );

    let stored = store_and_read(&ch, tenant, &[session(33), session(34)]);
    let roles: Vec<_> = stored
        .iter()
        .flat_map(|session| {
            session.artifacts.iter().map(|artifact| {
                (
                    session.id,
                    artifact
                        .url
                        .trim_start_matches("https://example.com/acme/notes/"),
                    artifact.role,
                )
            })
        })
        .collect();
    let (opened, referenced) = (ArtifactRole::Opened, ArtifactRole::Referenced);
    assert_eq!(
        roles,
        [
            (session(33), "frames/a", opened),
            (session(33), "pull/22", referenced),
            (session(33), "pull/21", referenced),
            (session(33), "pull/20", opened),
            (session(33), "pull/12", referenced),
            (session(33), "pull/11", referenced),
            (session(33), "pull/9", opened),
            (session(33), "pull/4", referenced),
            (session(34), "pull/30", referenced),
        ]
    );
}

// A settle stores a session's facts with the time it stored them, so a later settle moves it.
#[test]
#[ignore = "needs the services"]
fn storing_a_session_again_moves_its_settled_at() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_session(
        &ch,
        tenant,
        82,
        "2026-11-01 01:00:00",
        "claude-code.transcript",
        None,
        None,
    );
    let settled = || {
        let [row] =
            <[_; 1]>::try_from(store_and_read(&ch, tenant, &[session(82)])).expect("one session");
        row.settled_at
    };
    let first = settled();
    assert!(settled() > first);
}

// An orchestrator writes a row per change to its thread, so a session's orchestrator facts are its
// newest row's, by time and then by raw position.
#[test]
#[ignore = "needs the services"]
fn a_sessions_orchestrator_facts_are_its_newest_rows() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_session(
        &ch,
        tenant,
        81,
        "2026-11-01 01:00:00",
        "claude-code.transcript",
        None,
        None,
    );
    // (time, raw offset, thread title, worktree), each a row keyed by the session: the rename
    // comes last, and of the two rows at 01:05 the later in the raw stream wins.
    let rows = [
        (8_101, "01:00:01", 0, "New thread", "/work/a"),
        (8_102, "01:05:00", 2, "Renamed thread", "/work/b"),
        (8_103, "01:05:00", 1, "Older at the same time", "/work/c"),
    ]
    .map(|(event, time, offset, title, worktree)| {
        format!(
            "('{tenant}', {}, '2026-11-01 {time}', 't3code.state', ('raw_otel_logs', 7, {offset}), \
             {}, 't3code', '{title}', '{worktree}')",
            id(event),
            id(81)
        )
    });
    ch.run(
        &format!(
            "INSERT INTO core_session_orchestrator (tenant_id, event_id, ts, stream, raw_ref, \
             session_id, orchestrator, thread_title, worktree) VALUES {}",
            rows.join(", ")
        ),
        &[],
    );

    let [stored] =
        <[_; 1]>::try_from(store_and_read(&ch, tenant, &[session(81)])).expect("one session");
    assert_eq!(
        (
            stored.title.as_deref(),
            stored.orchestrator_thread_title.as_deref(),
            stored.orchestrator_worktree.as_deref()
        ),
        (
            Some("Renamed thread"),
            Some("Renamed thread"),
            Some("/work/b")
        )
    );
}

#[test]
#[ignore = "needs the services"]
fn a_title_is_the_highest_kinds_latest_line_whatever_its_raw_position() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    // A title line carries no time of its own and takes the time it was read; a batch read
    // first may still land in a later raw block. Each title line is (kind, title, raw block, raw
    // offset, time).
    let (first, later) = ("2026-11-01 01:00:00", "2026-11-01 02:00:00");
    let cases = [
        // A rename after an AI title, in one raw block.
        (
            61,
            [
                ("ai-title", "Rename a helper", 7, 0, first),
                ("custom-title", "Helper rename", 7, 1, first),
            ],
            "Helper rename",
        ),
        // A rename in a later raw block, at a smaller offset.
        (
            62,
            [
                ("ai-title", "Rename a helper", 8, 5, first),
                ("custom-title", "Helper rename", 9, 0, first),
            ],
            "Helper rename",
        ),
        // An agent name after a rename.
        (
            63,
            [
                ("custom-title", "Helper rename", 7, 0, first),
                ("agent-name", "quiet-river", 7, 1, first),
            ],
            "quiet-river",
        ),
        // An AI title in a later raw block and read later than a rename: the rename still wins.
        (
            64,
            [
                ("custom-title", "Helper rename", 7, 0, first),
                ("ai-title", "Rename a helper", 8, 0, later),
            ],
            "Helper rename",
        ),
        // An agent name before a rename: the agent name still wins.
        (
            65,
            [
                ("agent-name", "quiet-river", 7, 0, first),
                ("custom-title", "Helper rename", 8, 0, later),
            ],
            "quiet-river",
        ),
        // Two renames whose batches landed out of order: the one read later wins.
        (
            66,
            [
                ("custom-title", "Second rename", 7, 0, later),
                ("custom-title", "First rename", 8, 0, first),
            ],
            "Second rename",
        ),
    ];
    for (n, lines, _) in cases {
        insert_session(
            &ch,
            tenant,
            n,
            "2026-11-01 01:00:00",
            "claude-code.transcript",
            None,
            None,
        );
        for (event, (kind, title, block, offset, ts)) in (1..).zip(lines) {
            ch.run(
                &format!(
                    "INSERT INTO core_session_event (tenant_id, event_id, ts, stream, raw_ref, \
                     session_id, kind, title) VALUES ('{tenant}', {}, '{ts}', \
                     'claude-code.transcript', ('raw_otel_logs', {block}, {offset}), {}, '{kind}', \
                     '{title}')",
                    id(n * 100 + event),
                    id(n)
                ),
                &[],
            );
        }
    }

    let sessions = cases.map(|(n, _, _)| session(n));
    let titles: Vec<_> = store_and_read(&ch, tenant, &sessions)
        .into_iter()
        .map(|header| (header.id, header.title))
        .collect();
    let expected = cases.map(|(n, _, title)| (session(n), Some(title.to_owned())));
    assert_eq!(titles, expected);
}

#[test]
#[ignore = "needs the services"]
fn antigravity_summary_edits_follow_observation_order_when_batches_land_in_reverse() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let session_id = id(61);
    ch.run(
        &format!(
            "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness) VALUES \
             ('{tenant}', {session_id}, '2026-11-01 01:00:00', 'antigravity.transcript', 'antigravity')"
        ),
        &[],
    );
    // The last observation was stored first. Its timestamp also sorts before
    // the older one as text, so the comparison must use numbers.
    for (block, observed, name) in [(7, 100, "final"), (8, 99, "previous")] {
        ch.run(
            &format!(
                "INSERT INTO core_session_event (tenant_id, event_id, ts, stream, raw_ref, \
                 session_id, kind, title, attributes) SELECT '{tenant}', \
                 if(number = 0, {}, {}), '2026-11-01 01:00:01', 'antigravity.metadata', \
                 ('raw_otel_logs', {block}, 0), {session_id}, \
                 if(number = 0, 'antigravity.title', 'antigravity.workspace'), \
                 if(number = 0, '{name}', '/work/{name}'), \
                 map('antigravity.observed_ns', '{observed}') FROM numbers(2)",
                id(block * 2),
                id(block * 2 + 1)
            ),
            &[],
        );
    }
    let rows = store_and_read(&ch, tenant, &[session(61)]);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].title.as_deref(), Some("final"));
    assert_eq!(rows[0].cwd.as_deref(), Some("/work/final"));
}

#[test]
#[ignore = "needs the services"]
fn a_pull_requests_title_is_its_latest_records_when_two_share_a_time() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_session(
        &ch,
        tenant,
        32,
        "2026-11-01 01:00:00",
        "t3code.state",
        None,
        None,
    );
    // Two states of one T3 Code link carry its link time; the later raw record holds the newer
    // title, and the earlier comes first in the table's order.
    let states = [
        (3201, 1, "Fix the parser"),
        (3202, 2, "Report parse errors"),
    ]
    .map(|(event, block, title)| {
        format!(
            "('{tenant}', {}, '2026-11-01 01:00:10', 't3code.state', \
                 ('raw_otel_logs', {block}, 0), {}, 'pull_request', \
                 'https://example.com/acme/scry/pull/7', 'acme/scry', 7, '{title}')",
            id(event),
            id(32)
        )
    });
    ch.run(
        &format!(
            "INSERT INTO core_artifact (tenant_id, event_id, ts, stream, raw_ref, session_id, \
             kind, url, repository, number, title) VALUES {}",
            states.join(", ")
        ),
        &[],
    );

    let artifacts: Vec<_> = store_and_read(&ch, tenant, &[session(32)])
        .into_iter()
        .flat_map(|row| row.artifacts)
        .collect();
    let [pull] = artifacts.as_slice() else {
        panic!("one artifact, not {artifacts:?}");
    };
    assert_eq!(pull.title.as_deref(), Some("Report parse errors"));
}

/// One state of a T3 Code thread: (session, state, time, raw block, title, worktree).
type ThreadState<'a> = (u32, u32, &'a str, u32, Option<&'a str>, Option<&'a str>);

/// Inserts `state` of `tenant` as a `core_session_orchestrator` row of its own.
fn insert_thread_state(ch: &ClickHouse, tenant: TenantId, state: ThreadState<'_>) {
    let (n, state, ts, block, title, worktree) = state;
    let text =
        |value: Option<&str>| value.map_or_else(|| "NULL".to_owned(), |value| format!("'{value}'"));
    ch.run(
        &format!(
            "INSERT INTO core_session_orchestrator (tenant_id, event_id, ts, stream, raw_ref, \
             session_id, orchestrator, entrypoint, thread_title, worktree) VALUES \
             ('{tenant}', {}, '{ts}', 't3code.state', ('raw_otel_logs', {block}, 0), {}, \
             't3code', 'T3 Code', {}, {})",
            id(n * 100 + state),
            id(n),
            text(title),
            text(worktree)
        ),
        &[],
    );
}

#[test]
#[ignore = "needs the services"]
fn a_session_without_a_harness_title_takes_its_orchestrator_threads_newest_title() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    // Each row is one state of the session's T3 Code thread, under an id of its own; the newer
    // state landed in an earlier raw block. Session 69's newest state has no title or worktree, as
    // when T3 Code's placeholder title is stored as none.
    let states = [
        (
            67,
            1,
            "2026-11-01 01:00:00",
            9,
            Some("New thread"),
            Some("/work/old"),
        ),
        (
            67,
            2,
            "2026-11-01 02:00:00",
            8,
            Some("Fix the parser"),
            Some("/work/new"),
        ),
        (
            68,
            3,
            "2026-11-01 01:00:00",
            7,
            Some("Thread title"),
            Some("/work/repo"),
        ),
        (
            69,
            4,
            "2026-11-01 01:00:00",
            9,
            Some("Old title"),
            Some("/work/old"),
        ),
        (69, 5, "2026-11-01 02:00:00", 8, None, None),
    ];
    for n in [67, 68, 69] {
        insert_session(
            &ch,
            tenant,
            n,
            "2026-11-01 01:00:00",
            "codex.rollout",
            None,
            None,
        );
    }
    for state in states {
        insert_thread_state(&ch, tenant, state);
    }
    // The lowest harness title kind wins over the thread's newer title.
    ch.run(
        &format!(
            "INSERT INTO core_session_event (tenant_id, event_id, ts, stream, session_id, kind, \
             title) VALUES ('{tenant}', {}, '2026-11-01 00:30:00', 'claude-code.transcript', {}, \
             'ai-title', 'Harness title')",
            id(6_801),
            id(68)
        ),
        &[],
    );

    let headers = store_and_read(&ch, tenant, &[session(67), session(68), session(69)]);
    let titles: Vec<_> = headers
        .iter()
        .map(|header| {
            (
                header.title.as_deref(),
                header.orchestrator.as_deref(),
                header.orchestrator_thread_title.as_deref(),
                header.orchestrator_worktree.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        titles,
        [
            (
                Some("Fix the parser"),
                Some("t3code"),
                Some("Fix the parser"),
                Some("/work/new")
            ),
            (
                Some("Harness title"),
                Some("t3code"),
                Some("Thread title"),
                Some("/work/repo")
            ),
            (None, Some("t3code"), None, None),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
fn codex_background_titles_and_billing_depend_on_independent_evidence() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let ts = "2026-11-01 01:00:00";
    // A conversation start identifies a background session. Only an API key here proves
    // how a call bills, and only a linked orchestrator thread supplies a title.
    for n in 1..=4 {
        let auth = if n <= 2 { "Chatgpt" } else { "ApiKey" };
        ch.run(
            "INSERT INTO core_session_billing (tenant_id, event_id, ts, stream, auth_mode) \
             SELECT {tenant_id:UUID}, unhex({session:String}), \
                 fromUnixTimestamp64Nano({ts_ns:Int64}, 'UTC'), 'codex.otel', {auth:String}",
            &[
                ("tenant_id", tenant.to_string()),
                ("session", session(n).to_string()),
                ("ts_ns", instant_ns(0)),
                ("auth", auth.to_owned()),
            ],
        );
        insert_call(&ch, tenant, 100 + n, n, ts);
        if n.is_multiple_of(2) {
            insert_thread_state(&ch, tenant, (n, 1, ts, n, Some("Fix the parser"), None));
        }
    }
    ch.store_call_lines(tenant);
    let headers = store_and_read(&ch, tenant, &[1, 2, 3, 4].map(session));
    let titles: Vec<_> = headers.iter().map(|row| row.title.as_deref()).collect();
    assert_eq!(
        titles,
        [None, Some("Fix the parser"), None, Some("Fix the parser")]
    );
    assert!(
        headers
            .iter()
            .all(|row| row.is_background && row.llm_call_count == 1)
    );
    let kinds = ch.run(
        "SELECT billing_kind FROM core_llm_call_line WHERE tenant_id = {tenant_id:UUID} \
         ORDER BY session_id, llm_call_id, line",
        &[("tenant_id", tenant.to_string())],
    );
    assert_eq!(
        kinds.lines().collect::<Vec<_>>(),
        ["unknown", "unknown", "metered", "metered"]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_background_run_known_only_from_its_otel_rows_reads_its_last_call_and_its_normalizer() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    // A Codex run a program started: its billing facet and two call facets, and no other row.
    let s = id(71);
    for insert in [
        format!(
            "INSERT INTO core_session_billing (tenant_id, event_id, ts, stream, normalizer_version) \
             VALUES ('{tenant}', {s}, '2026-11-01 13:12:12', 'codex.otel', 3)"
        ),
        format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, normalizer_version, \
             session_id, requested_model) VALUES \
             ('{tenant}', {}, '2026-11-01 13:12:12', 'codex.otel', 3, {s}, 'gpt-5.5'), \
             ('{tenant}', {}, '2026-11-01 13:14:47', 'codex.otel', 3, {s}, 'gpt-5.5')",
            id(7101),
            id(7102)
        ),
    ] {
        ch.run(&insert, &[]);
    }

    let rows = store_and_read(&ch, tenant, &[session(71)]);
    let [row] = rows.as_slice() else {
        panic!("one stored session, not {rows:?}");
    };
    assert_eq!(row.last_activity_at, Some(at("2026-11-01T13:14:47Z")));
    let versions: Vec<_> = ch
        .fetch_rows(&normalizer_versions(tenant, session(71)))
        .into_iter()
        .map(|row| (row.stream, row.normalizer_version))
        .collect();
    assert_eq!(versions, [("codex.otel".to_owned(), 3)]);
}

#[test]
#[ignore = "needs the services"]
fn a_session_lists_every_model_its_calls_ran() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_session(
        &ch,
        tenant,
        73,
        "2026-11-01 10:00:00",
        "claude-code.transcript",
        None,
        None,
    );
    // Seventeen models, one call each.
    let values = (1..=17)
        .map(|n| {
            format!(
                "('{tenant}', {}, '2026-11-01 10:00:{n:02}', 'claude-code.transcript', {}, \
                 'model-{n:02}', 1, 0, 1)",
                id(7300 + n),
                id(73)
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, served_model, \
             input_uncached, cache_read, output) VALUES {values}"
        ),
        &[],
    );
    ch.store_call_lines(tenant);

    let rows = store_and_read(&ch, tenant, &[session(73)]);
    let [row] = rows.as_slice() else {
        panic!("one stored session, not {rows:?}");
    };
    let expected: Vec<_> = (1..=17).map(|n| format!("model-{n:02}")).collect();
    assert_eq!(row.models, expected);
}

#[test]
#[ignore = "needs the services"]
fn a_wait_whose_linked_end_comes_before_its_start_takes_no_time() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_session(
        &ch,
        tenant,
        72,
        "2026-11-01 10:00:00",
        "codex.rollout",
        None,
        None,
    );
    // The first wait's start is when its hook record reached the agent, after the decision its
    // linked end records; the second takes two seconds.
    let s = id(72);
    for insert in [
        format!(
            "INSERT INTO core_wait (tenant_id, event_id, ts, stream, session_id, start_time, kind) \
             VALUES ('{tenant}', {}, '2026-11-01 10:00:01', 'codex.hook', {s}, \
                '2026-11-01 10:00:01', 'permission'), \
             ('{tenant}', {}, '2026-11-01 10:00:05', 'codex.hook', {s}, '2026-11-01 10:00:05', \
                'permission')",
            id(7201),
            id(7202)
        ),
        format!(
            "INSERT INTO core_wait_end (tenant_id, event_id, ts, stream, session_id, end_time, \
             status) VALUES \
             ('{tenant}', {}, '2026-11-01 10:00:00', 'codex.otel', {s}, '2026-11-01 10:00:00', 'ok'), \
             ('{tenant}', {}, '2026-11-01 10:00:07', 'codex.hook', {s}, '2026-11-01 10:00:07', 'ok')",
            id(7203),
            id(7202)
        ),
    ] {
        ch.run(&insert, &[]);
    }
    insert_links(
        &ch,
        tenant,
        "claude-code.wait",
        72,
        &[("end_of", 7203, 7201)],
    );

    let rows = store_and_read(&ch, tenant, &[session(72)]);
    let [row] = rows.as_slice() else {
        panic!("one stored session, not {rows:?}");
    };
    assert_eq!((row.wait_count, row.wait_ms), (2, 2000));
}

#[test]
#[ignore = "needs the services"]
fn a_sessions_end_reason_is_its_latest_ends_even_when_that_end_gives_none() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_session(
        &ch,
        tenant,
        73,
        "2026-11-01 10:00:00",
        "codex.rollout",
        None,
        None,
    );
    // Ended with a reason, resumed, then ended without one.
    ch.run(
        &format!(
            "INSERT INTO core_session_end \
             (tenant_id, event_id, ts, session_id, end_time, status, reason) VALUES \
             ('{tenant}', {}, '2026-11-01 10:30:00', {s}, '2026-11-01 10:30:00', 'ok', 'exit'), \
             ('{tenant}', {}, '2026-11-01 11:00:00', {s}, '2026-11-01 11:00:00', 'ok', NULL)",
            id(9073),
            id(9173),
            s = id(73)
        ),
        &[],
    );

    let headers = store_and_read(&ch, tenant, &[session(73)]);
    let [header] = headers.as_slice() else {
        panic!("one header, not {headers:?}");
    };
    assert_eq!(
        (header.end, header.end_reason.as_deref()),
        (Some(at("2026-11-01T11:00:00Z")), None)
    );
}

#[test]
#[ignore = "needs the services"]
fn tied_sdk_ends_keep_the_later_turns_status_and_reason_in_either_order() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let at = "2026-11-01 10:00:00";
    for (n, first, second) in [(73, 1, 2), (74, 2, 1)] {
        insert_session(&ch, tenant, n, at, "grok-build.sdk", None, None);
        let report = |key, turn, status: &str, reason: &str| {
            format!(
                "('{tenant}', {}, '{at}', {}, '{at}', '{status}', '{reason}', \
                    map('grok-build.turn_number', '{turn}'))",
                id(n * 10 + key),
                id(n),
            )
        };
        let mut reports = [
            report(first, 9, "ok", "FINISHED"),
            report(second, 10, "cancelled", "CANCELLED"),
        ];
        if first > second {
            reports.reverse();
        }
        ch.run(
            &format!(
                "INSERT INTO core_session_end (tenant_id, event_id, ts, session_id, \
                  end_time, status, reason, attributes) VALUES {}",
                reports.join(", ")
            ),
            &[],
        );
    }
    let headers = store_and_read(&ch, tenant, &[session(73), session(74)]);
    assert_eq!(headers.len(), 2);
    for header in headers {
        assert_eq!(
            (header.end_status, header.end_reason.as_deref()),
            (Some(StepStatus::Cancelled), Some("CANCELLED"))
        );
    }
}

/// A resumed session ends once per run, each end its own row, so the activity of the resumed run
/// falls before the later end and the session reads as ended at it.
#[test]
#[ignore = "needs the services"]
fn a_session_resumed_after_its_end_reads_as_ended_at_its_later_end() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_session(
        &ch,
        tenant,
        80,
        "2026-11-01 10:00:00",
        "claude-code.transcript",
        None,
        None,
    );
    // Ended at 10:30, resumed with a turn at 11:00, ended again at 11:30.
    for insert in [
        format!(
            "INSERT INTO core_session_end \
             (tenant_id, event_id, ts, session_id, end_time, status, reason) VALUES \
             ('{tenant}', {}, '2026-11-01 10:30:00', {s}, '2026-11-01 10:30:00', 'ok', 'exit'), \
             ('{tenant}', {}, '2026-11-01 11:30:00', {s}, '2026-11-01 11:30:00', 'ok', 'clear')",
            id(9080),
            id(9180),
            s = id(80)
        ),
        format!(
            "INSERT INTO core_turn (tenant_id, event_id, ts, stream, session_id) VALUES \
             ('{tenant}', {}, '2026-11-01 11:00:00', 'claude-code.transcript', {})",
            id(8001),
            id(80)
        ),
    ] {
        ch.run(&insert, &[]);
    }

    let headers = store_and_read(&ch, tenant, &[session(80)]);
    let [header] = headers.as_slice() else {
        panic!("one header, not {headers:?}");
    };
    assert_eq!(
        (header.end, header.end_status, header.end_reason.as_deref()),
        (
            Some(at("2026-11-01T11:30:00Z")),
            Some(StepStatus::Ok),
            Some("clear")
        )
    );
}

#[test]
#[ignore = "needs the services"]
fn an_end_stands_unless_its_session_was_active_after_it() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    // All end at 10:30: session 74 is resumed with a turn at 11:00, session 75's last turn
    // started at 10:15, and session 76's last message at 10:30 itself.
    for n in [74, 75, 76] {
        insert_session(
            &ch,
            tenant,
            n,
            "2026-11-01 10:00:00",
            "codex.rollout",
            None,
            None,
        );
    }
    for insert in [
        format!(
            "INSERT INTO core_session_end \
             (tenant_id, event_id, ts, session_id, end_time, status, reason) VALUES \
             ('{tenant}', {}, '2026-11-01 10:30:00', {}, '2026-11-01 10:30:00', 'ok', 'exit'), \
             ('{tenant}', {}, '2026-11-01 10:30:00', {}, '2026-11-01 10:30:00', 'ok', 'exit'), \
             ('{tenant}', {}, '2026-11-01 10:30:00', {}, '2026-11-01 10:30:00', 'ok', 'exit')",
            id(9074),
            id(74),
            id(9075),
            id(75),
            id(9076),
            id(76)
        ),
        format!(
            "INSERT INTO core_turn (tenant_id, event_id, ts, stream, session_id) VALUES \
             ('{tenant}', {}, '2026-11-01 11:00:00', 'codex.rollout', {}), \
             ('{tenant}', {}, '2026-11-01 10:15:00', 'codex.rollout', {})",
            id(7401),
            id(74),
            id(7501),
            id(75)
        ),
        format!(
            "INSERT INTO core_message (tenant_id, event_id, ts, stream, session_id, role) VALUES \
             ('{tenant}', {}, '2026-11-01 10:30:00', 'codex.rollout', {}, 'user')",
            id(7601),
            id(76)
        ),
    ] {
        ch.run(&insert, &[]);
    }

    let headers = store_and_read(&ch, tenant, &[session(74), session(75), session(76)]);
    let ends: Vec<_> = headers
        .iter()
        .map(|header| {
            (
                header.id,
                header.end,
                header.end_status,
                header.end_reason.as_deref(),
            )
        })
        .collect();
    let ended = Some(at("2026-11-01T10:30:00Z"));
    assert_eq!(
        ends,
        [
            (session(74), None, None, None),
            (session(75), ended, Some(StepStatus::Ok), Some("exit")),
            (session(76), ended, Some(StepStatus::Ok), Some("exit")),
        ]
    );
    let statuses: Vec<_> = ch
        .reading(tenant)
        .fetch_rows(&root_facets(day(), Origin::Person, &RootFilter::default()))
        .into_iter()
        .map(|row| (row.status, row.session_count))
        .collect();
    assert_eq!(statuses, [(StepStatus::Ok, 2), (StepStatus::Unknown, 1)]);
}

#[test]
#[ignore = "needs the services"]
fn an_end_stands_when_a_facet_after_it_is_a_sibling_subagents_call() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    // Subagents 78 and 79 of root 77 run side by side, and 79 ends at 10:30. Claude Code's OTel
    // files the facet of 78's call, completed at 10:45, under 79; the transcript holds the call
    // in 78.
    for n in [77, 78, 79] {
        let parent = (n != 77).then_some(77);
        insert_session(
            &ch,
            tenant,
            n,
            "2026-11-01 10:00:00",
            "claude-code.transcript",
            parent,
            parent,
        );
    }
    for insert in [
        format!(
            "INSERT INTO core_session_end \
             (tenant_id, event_id, ts, session_id, end_time, status, reason) VALUES \
             ('{tenant}', {}, '2026-11-01 10:30:00', {}, '2026-11-01 10:30:00', 'ok', 'exit')",
            id(9079),
            id(79)
        ),
        format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id) VALUES \
             ('{tenant}', {}, '2026-11-01 10:44:00', 'claude-code.transcript', {})",
            id(7801),
            id(78)
        ),
        format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id) VALUES \
             ('{tenant}', {}, '2026-11-01 10:45:00', 'claude-code.otel', {})",
            id(7801),
            id(79)
        ),
    ] {
        ch.run(&insert, &[]);
    }
    // Each session stored apart, as a settle stores it: one statement over the whole tree would
    // see the sibling's facet whatever the rule's reach.
    let headers = store_and_read_by(&ch, tenant, &[session(77)], 1);
    let sibling = headers
        .iter()
        .find(|header| header.id == session(79))
        .expect("subagent 79's header");
    assert_eq!(
        (sibling.end, sibling.end_status),
        (Some(at("2026-11-01T10:30:00Z")), Some(StepStatus::Ok))
    );
}

#[test]
#[ignore = "needs the services"]
fn the_list_keeps_a_roots_end_when_a_facet_after_it_is_its_subagents_call() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    // Root 77 ends at 10:30. Claude Code's OTel files the facet of subagent 78's call, completed
    // at 10:45, under 77; the transcript holds the call in 78.
    for (n, parent) in [(77, None), (78, Some(77))] {
        insert_session(
            &ch,
            tenant,
            n,
            "2026-11-01 10:00:00",
            "claude-code.transcript",
            parent,
            parent,
        );
    }
    for insert in [
        format!(
            "INSERT INTO core_session_end \
             (tenant_id, event_id, ts, session_id, end_time, status, reason) VALUES \
             ('{tenant}', {}, '2026-11-01 10:30:00', {}, '2026-11-01 10:30:00', 'ok', 'exit')",
            id(9077),
            id(77)
        ),
        format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id) VALUES \
             ('{tenant}', {}, '2026-11-01 10:44:00', 'claude-code.transcript', {})",
            id(7801),
            id(78)
        ),
        format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id) VALUES \
             ('{tenant}', {}, '2026-11-01 10:45:00', 'claude-code.otel', {})",
            id(7801),
            id(77)
        ),
    ] {
        ch.run(&insert, &[]);
    }
    settle_every_session(&ch, tenant);
    let facets =
        ch.reading(tenant)
            .fetch_rows(&root_facets(day(), Origin::Person, &RootFilter::default()));
    let statuses: Vec<(HarnessKind, StepStatus)> = facets
        .iter()
        .map(|row| (row.harness.clone(), row.status))
        .collect();
    assert_eq!(statuses, [(HarnessKind::ClaudeCode, StepStatus::Ok)]);
}

#[test]
#[ignore = "needs the services"]
fn search_finds_messages_holding_every_word_newest_first() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let s = id(31);
    ch.run(
        &format!(
            "INSERT INTO core_content_messages (tenant_id, event_id, ts, stream, session_id, blocks, text) VALUES \
             ('{tenant}', {}, '2026-11-01 01:00:00', 'claude-code.transcript', {s}, '[]', 'Fix the resume path in link.rs'), \
             ('{tenant}', {}, '2026-11-01 02:00:00', 'claude-code.transcript', {s}, '[]', 'The resume path skips a replaced file'), \
             ('{tenant}', {}, '2026-11-01 03:00:00', 'claude-code.transcript', {s}, '[]', 'Nothing about it here')",
            id(2001),
            id(2002),
            id(2003)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_message (tenant_id, event_id, ts, stream, session_id, role, is_injected) \
             VALUES ('{tenant}', {}, '2026-11-01 01:00:00', 'claude-code.transcript', {s}, 'user', true)",
            id(2001)
        ),
        &[],
    );
    let hits = ch
        .reading(tenant)
        .fetch_rows(&search_messages(day(), "Resume path", None, None, 1));
    let [newest] = hits.as_slice() else {
        panic!("one hit, not {hits:?}");
    };
    assert_eq!(newest.snippet, "The resume path skips a replaced file");
    assert_eq!(newest.role, None);
    assert_eq!(newest.is_injected, None);
    let cursor = Cursor {
        at: newest.ts,
        id: newest.message_id,
    };
    let hits = ch.reading(tenant).fetch_rows(&search_messages(
        day(),
        "Resume path",
        None,
        Some(cursor),
        10,
    ));
    let [older] = hits.as_slice() else {
        panic!("one hit, not {hits:?}");
    };
    assert_eq!(older.role, Some(MessageRole::User));
    assert_eq!(older.is_injected, Some(true));
    assert_eq!(older.session_id, session(31));

    // A session's own search keeps only its messages.
    for (n, found) in [(31, 2), (32, 0)] {
        let query = search_messages(day(), "Resume path", Some(session(n)), None, 10);
        assert_eq!(ch.reading(tenant).fetch_rows(&query).len(), found, "{n}");
    }
}

#[test]
#[ignore = "needs the services"]
fn search_finds_an_otel_prompt_only_while_its_session_has_no_rollout_prompt() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let (with_rollout, otel_only) = (id(41), id(42));
    // Session 41's prompt arrived twice, in its rollout and as an OTel copy under another id;
    // session 42 has only the OTel prompt.
    let prompts = [
        (2201, "codex.rollout", &with_rollout),
        (2202, "codex.otel", &with_rollout),
        (2203, "codex.otel", &otel_only),
    ];
    let tables = [
        ("core_message", "role", "'user'"),
        (
            "core_content_messages",
            "blocks, text",
            "'[]', 'Deploy the purge route'",
        ),
    ];
    for (n, stream, session_id) in prompts {
        for (table, columns, values) in tables {
            ch.run(
                &format!(
                    "INSERT INTO {table} (tenant_id, event_id, ts, stream, session_id, {columns}) \
                     VALUES ('{tenant}', {}, '2026-11-01 01:00:00', '{stream}', {session_id}, {values})",
                    id(n)
                ),
                &[],
            );
        }
    }
    let mut found: Vec<_> = ch
        .reading(tenant)
        .fetch_rows(&search_messages(day(), "purge route", None, None, 10))
        .into_iter()
        .map(|hit| (hit.session_id, hit.message_id))
        .collect();
    found.sort_unstable();
    assert_eq!(
        found,
        [(session(41), message(2201)), (session(42), message(2203))]
    );
}

/// Inserts message `n` of session 31 of `tenant`, written at `ts`, holding `text`.
fn insert_message_text(ch: &ClickHouse, tenant: TenantId, n: u32, ts: &str, text: &str) {
    ch.run(
        &format!(
            "INSERT INTO core_content_messages (tenant_id, event_id, ts, stream, session_id, blocks, text) \
             VALUES ('{tenant}', {}, '{ts}', 'claude-code.transcript', {}, '[]', {{text:String}})",
            id(n),
            id(31)
        ),
        &[("text", text.to_owned())],
    );
}

#[test]
#[ignore = "needs the services"]
fn search_matches_a_word_in_any_case_of_any_script_through_the_text_index() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_message_text(
        &ch,
        tenant,
        2101,
        "2026-11-01 01:00:00",
        "Überblick des Plans",
    );
    insert_message_text(
        &ch,
        tenant,
        2102,
        "2026-11-01 02:00:00",
        "Kein Treffer hier",
    );
    let query = search_messages(day(), "überblick PLANS", None, None, 10);
    let reader = ch.reading(tenant);
    let hits = reader.fetch_rows(&query);
    let ids: Vec<_> = hits.iter().map(|hit| hit.message_id).collect();
    assert_eq!(ids, [message(2101)]);
    // The search reads the text index, not every message's text.
    let plan = reader.explain(&query);
    assert!(
        plan.contains("Name: text_index"),
        "the plan doesn't read the text index:\n{plan}"
    );
}

#[test]
#[ignore = "needs the services"]
fn a_snippet_starts_80_characters_before_the_first_word_and_holds_240() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let text = format!(
        "{}Overview of the resume path{}",
        "lorem ".repeat(20),
        " ipsum".repeat(40)
    );
    insert_message_text(&ch, tenant, 2201, "2026-11-01 01:00:00", &text);
    let hits = ch
        .reading(tenant)
        .fetch_rows(&search_messages(day(), "overview", None, None, 10));
    let [hit] = hits.as_slice() else {
        panic!("one hit, not {hits:?}");
    };
    // The word starts at character 121, so the snippet starts at character 41.
    let expected: String = text.chars().skip(40).take(240).collect();
    assert_eq!(hit.snippet, expected);
}

// A tree's cost read takes the call tables two dozen times, and each read's memory grows with the
// parts it opens, which every test's small inserts add to the shared database faster than merges
// remove them; on its own database the read's memory doesn't depend on how often the tests ran.
#[test]
#[ignore = "needs the services"]
fn a_tree_of_more_sessions_than_one_parameter_holds_reads_from_its_root() {
    let database = DedicatedDatabase::new("session-tree");
    let ch = ClickHouse::migrated((*database).clone(), &[core_migrations()], site_tenant());
    let tenant = ch.new_tenant();
    insert_session(
        &ch,
        tenant,
        41,
        "2026-11-01 01:00:00",
        "claude-code.transcript",
        None,
        None,
    );
    // 4,000 subagents: their ids as one parameter would pass ClickHouse's 128 KiB field cap.
    ch.run(
        &format!(
            "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness, \
             parent_session_id, root_session_id) \
             SELECT '{tenant}', toFixedString(unhex(leftPad(hex(100000 + number), 32, '0')), 16), \
                '2026-11-01 01:00:01', 'claude-code.transcript', 'claude-code', {root}, {root} \
             FROM numbers(4000)",
            root = id(41)
        ),
        &[],
    );
    let roots = [session(41)];
    assert_eq!(store_and_read(&ch, tenant, &roots).len(), 4001);
}

/// The event id `n` stands for, as [`id`] writes it.
fn event(n: u32) -> EventId {
    format!("{n:032x}").parse().expect("32 hex digits")
}

/// Inserts session 31's steps, one of every kind with its end facts, facets and links, and a
/// turn of its child session 32, which its timeline leaves out.
#[expect(
    clippy::too_many_lines,
    reason = "one insert per step table, end fact and facet"
)]
fn insert_steps(ch: &ClickHouse, tenant: TenantId) {
    let s = id(31);
    let inserts = [
        format!(
            "INSERT INTO core_turn (tenant_id, event_id, ts, stream, session_id, start_time, \
             started_by) VALUES \
             ('{tenant}', {}, {t}, 'codex.rollout', {s}, {t}, 'person'), \
             ('{tenant}', {}, {t}, 'claude-code.transcript', {}, {t}, 'person')",
            id(3101),
            id(3201),
            id(32),
            t = sql_second(0)
        ),
        // Two ends, the later one's status and time to first token winning: one under the
        // turn's id, as Codex writes it, and one under an id of its own naming the turn, as
        // Claude Code writes it.
        format!(
            "INSERT INTO core_turn_end (tenant_id, event_id, ts, stream, session_id, turn_id, \
             end_time, status, codex_ttft_ms) VALUES \
             ('{tenant}', {}, {e}, 'codex.rollout', {s}, NULL, {e}, 'error', 90), \
             ('{tenant}', {}, {l}, 'claude-code.hook', {s}, {}, {l}, 'ok', NULL)",
            id(3101),
            id(3112),
            id(3101),
            e = sql_second(29),
            l = sql_second(30)
        ),
        format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, turn_id, \
             start_time, end_time, status, requested_model, served_model, speed) VALUES \
             ('{tenant}', {}, {t}, 'claude-code.transcript', {s}, {}, {t}, {e}, 'ok', 'model-r', \
              'model-s', 'fast'), \
             ('{tenant}', {}, {c}, 'codex.rollout', {s}, {}, {c}, {d}, 'ok', 'model-x', 'model-x', \
              NULL)",
            id(3102),
            id(3101),
            id(3114),
            id(3101),
            t = sql_second(1),
            e = sql_second(3),
            c = sql_second(10),
            d = sql_second(12)
        ),
        format!(
            "INSERT INTO core_claude_code_llm_call_end (tenant_id, event_id, ts, stream, session_id, \
             stop_reason) VALUES ('{tenant}', {}, {}, 'claude-code.transcript', {s}, 'tool_use')",
            id(3102),
            sql_second(3)
        ),
        // The call's own facet, and a side request only OTel records, which counts as a call:
        // its record, at the request's end, says it took two seconds.
        format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, ttft_ms, \
             cost_reported_nano_usd, requested_model, duration_ms) VALUES \
             ('{tenant}', {}, {}, 'claude-code.otel', {s}, 250, 777, 'model-r', NULL), \
             ('{tenant}', {}, {}, 'claude-code.otel', {s}, NULL, 55, 'model-side', 2000)",
            id(3102),
            sql_second(3),
            id(3110),
            sql_second(20)
        ),
        // The Codex call's `response.completed` facet, which reaches it through a `tier_of` link.
        format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, ttft_ms, \
             cost_reported_nano_usd, requested_model, service_tier, requested_speed) VALUES \
             ('{tenant}', {}, {}, 'codex.otel', {s}, 120, 99, 'model-x', 'priority', 'fast')",
            id(3113),
            sql_second(12)
        ),
        format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, turn_id, \
             parent_event_id, start_time, status, native_id, name, kind, category, server) VALUES \
             ('{tenant}', {}, {t}, 'claude-code.transcript', {s}, {}, {}, {t}, 'unknown', 'toolu_1', \
              'Bash', 'builtin', 'shell', 'local')",
            id(3103),
            id(3101),
            id(3102),
            t = sql_second(4)
        ),
        // The Claude Code call's decision, which its OTel `tool_decision` writes to the facet,
        // and the Codex inner command's: its configuration approved it, then a person declined
        // its retry, the later decision and the call's.
        format!(
            "INSERT INTO core_tool_call_decision (tenant_id, event_id, ts, stream, session_id, \
             turn_id, tool_call_id, permission_decision, decision_source) VALUES \
             ('{tenant}', {}, {}, 'claude-code.otel', {s}, {}, {}, 'accept', 'config'), \
             ('{tenant}', {}, {}, 'codex.otel', {s}, NULL, {}, 'denied', 'User'), \
             ('{tenant}', {}, {}, 'codex.otel', {s}, NULL, {}, 'approved', 'Config')",
            id(3103),
            sql_second(4),
            id(3101),
            id(3103),
            id(3131),
            sql_second(5),
            id(3107),
            id(3130),
            sql_second(4),
            id(3107),
        ),
        // A Codex inner command, started with the call above, names no parent: its session's
        // `parent_tool_call` link does.
        format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, turn_id, \
             start_time, status, native_id, name, kind, category) VALUES \
             ('{tenant}', {}, {t}, 'codex.rollout', {s}, {}, {t}, 'unknown', 'exec-1', \
              'exec_command', 'builtin', 'shell')",
            id(3107),
            id(3101),
            t = sql_second(4)
        ),
        format!(
            "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, end_time, \
             status, result_size_bytes, spawned_session_id, exit_code) VALUES \
             ('{tenant}', {}, {e}, 'claude-code.transcript', {s}, {e}, 'error', 10, {}, 2)",
            id(3103),
            id(32),
            e = sql_second(5)
        ),
        // The inner command's end says it failed with exit code 1; its item holds only its
        // duration, so the end's status shows.
        format!(
            "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, end_time, \
             status, exit_code) VALUES \
             ('{tenant}', {}, {e}, 'codex.rollout', {s}, {e}, 'error', 1)",
            id(3107),
            e = sql_second(6)
        ),
        format!(
            "INSERT INTO core_codex_tool_call_item (tenant_id, event_id, ts, stream, session_id, \
             end_time, status, exit_code, duration_ms) VALUES \
             ('{tenant}', {}, {e}, 'codex.rollout', {s}, {e}, NULL, NULL, 2000)",
            id(3107),
            e = sql_second(6)
        ),
        // A Codex model-level call whose end says `unknown`, as its output's does, and whose item
        // says it failed with exit code 1.
        format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, turn_id, \
             start_time, status, native_id, name, kind, category) VALUES \
             ('{tenant}', {}, {t}, 'codex.rollout', {s}, {}, {t}, 'unknown', 'call_1', \
              'exec_command', 'builtin', 'shell')",
            id(3115),
            id(3101),
            t = sql_second(11)
        ),
        format!(
            "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, end_time, \
             status, result_size_bytes) VALUES \
             ('{tenant}', {}, {e}, 'codex.rollout', {s}, {e}, 'unknown', 4)",
            id(3115),
            e = sql_second(13)
        ),
        format!(
            "INSERT INTO core_codex_tool_call_item (tenant_id, event_id, ts, stream, session_id, \
             end_time, status, exit_code) VALUES \
             ('{tenant}', {}, {e}, 'codex.rollout', {s}, {e}, 'error', 1)",
            id(3115),
            e = sql_second(12)
        ),
        // A Codex `spawn_agent` call whose end names no session, as its output's doesn't, and
        // whose item names the one it started.
        format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, turn_id, \
             start_time, status, native_id, name, kind) VALUES \
             ('{tenant}', {}, {t}, 'codex.rollout', {s}, {}, {t}, 'unknown', 'call_2', \
              'spawn_agent', 'subagent')",
            id(3116),
            id(3101),
            t = sql_second(14)
        ),
        format!(
            "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, end_time, \
             status) VALUES ('{tenant}', {}, {e}, 'codex.rollout', {s}, {e}, 'unknown')",
            id(3116),
            e = sql_second(16)
        ),
        format!(
            "INSERT INTO core_codex_tool_call_item (tenant_id, event_id, ts, stream, session_id, \
             end_time, status, spawned_session_id) VALUES \
             ('{tenant}', {}, {e}, 'codex.rollout', {s}, {e}, 'ok', {})",
            id(3116),
            id(34),
            e = sql_second(15)
        ),
        // A Codex model-level call whose end says `unknown` and that has no item, so its outcome
        // stays unknown; OTel says it didn't run, in two facet rows that make one step.
        format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, turn_id, \
             start_time, status, native_id, name, kind) VALUES \
             ('{tenant}', {}, {t}, 'codex.rollout', {s}, {}, {t}, 'unknown', 'call_3', \
              'web_search', 'builtin')",
            id(3117),
            id(3101),
            t = sql_second(17)
        ),
        format!(
            "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, end_time, \
             status) VALUES ('{tenant}', {}, {e}, 'codex.rollout', {s}, {e}, 'unknown')",
            id(3117),
            e = sql_second(18)
        ),
        format!(
            "INSERT INTO core_tool_call_otel (tenant_id, event_id, ts, stream, session_id, \
             codex_has_run) VALUES ('{tenant}', {e}, {t}, 'codex.otel', {s}, false), \
             ('{tenant}', {e}, {t}, 'codex.otel', {s}, NULL)",
            e = id(3117),
            t = sql_second(18)
        ),
        // A code-mode `exec` call whose end says `unknown` and that has no item; its handler
        // span says it failed. A `wait` call on its cell, whose end also says `unknown`, was
        // interrupted, as its own handler span says. The `exec_command` call above, whose item
        // says it failed, keeps its item's status over its cell's, and the inner command
        // `exec-1`, whose nested cell row holds no status, keeps its end's.
        format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, turn_id, \
             start_time, status, native_id, name, kind) VALUES \
             ('{tenant}', {}, {t}, 'codex.rollout', {s}, {}, {t}, 'unknown', 'call_4', 'exec', \
              'builtin'), \
             ('{tenant}', {}, {w}, 'codex.rollout', {s}, {}, {w}, 'unknown', 'call_5', 'wait', \
              'builtin')",
            id(3118),
            id(3101),
            id(3119),
            id(3101),
            t = sql_second(21),
            w = sql_second(23)
        ),
        format!(
            "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, end_time, \
             status) VALUES ('{tenant}', {}, {e}, 'codex.rollout', {s}, {e}, 'unknown'), \
             ('{tenant}', {}, {f}, 'codex.rollout', {s}, {f}, 'unknown')",
            id(3118),
            id(3119),
            e = sql_second(22),
            f = sql_second(24)
        ),
        format!(
            "INSERT INTO core_codex_tool_call_cell (tenant_id, event_id, ts, stream, session_id, \
             turn_id, cell_id, role, status) VALUES \
             ('{tenant}', {}, {t}, 'codex.otel', {s}, {turn}, '1', 'exec', 'error'), \
             ('{tenant}', {}, {w}, 'codex.otel', {s}, {turn}, '1', 'wait', 'cancelled'), \
             ('{tenant}', {}, {u}, 'codex.otel', {s}, {turn}, '2', 'exec', 'ok'), \
             ('{tenant}', {}, {v}, 'codex.otel', {s}, {turn}, '3', 'nested', NULL)",
            id(3118),
            id(3119),
            id(3115),
            id(3107),
            t = sql_second(21),
            w = sql_second(23),
            u = sql_second(11),
            v = sql_second(4),
            turn = id(3101)
        ),
        // A stage with no program, such as a bare assignment, is no program the call ran.
        format!(
            "INSERT INTO core_tool_call_shell (tenant_id, event_id, ts, stream, session_id, \
             parse_status, stages) VALUES ('{tenant}', {}, {}, 'claude-code.transcript', {s}, 'ok', \
             [('git', 'status'), (NULL, NULL), ('ls', NULL)])",
            id(3103),
            sql_second(4)
        ),
        format!(
            "INSERT INTO core_wait (tenant_id, event_id, ts, stream, session_id, turn_id, \
             start_time, kind) VALUES \
             ('{tenant}', {}, {t}, 'claude-code.hook', {s}, {}, {t}, 'permission')",
            id(3104),
            id(3101),
            t = sql_second(5)
        ),
        format!(
            "INSERT INTO core_wait_end (tenant_id, event_id, ts, stream, session_id, end_time, \
             status, permission_decision, decision_source) VALUES \
             ('{tenant}', {}, {e}, 'claude-code.otel', {s}, {e}, 'denied', 'reject', 'user_reject')",
            id(3111),
            e = sql_second(8)
        ),
        format!(
            "INSERT INTO core_hook_run (tenant_id, event_id, ts, stream, session_id, start_time, \
             end_time, status, event, command, exit_code) VALUES \
             ('{tenant}', {}, {t}, 'claude-code.hook', {s}, {t}, {e}, 'ok', 'PreToolUse', 'lint.sh', 0)",
            id(3105),
            t = sql_second(6),
            e = sql_second(7)
        ),
        format!(
            "INSERT INTO core_compaction (tenant_id, event_id, ts, stream, session_id, start_time, \
             status, tokens_before, tokens_after_estimated) VALUES \
             ('{tenant}', {}, {t}, 'codex.rollout', {s}, {t}, 'ok', 1000, 300)",
            id(3106),
            t = sql_second(7)
        ),
        format!(
            "INSERT INTO core_compaction (tenant_id, event_id, ts, stream, session_id, start_time, \
             status, trigger, tokens_before, tokens_after) VALUES \
             ('{tenant}', {}, {t}, 'claude-code.transcript', {s}, {t}, 'ok', 'auto', 2000, 500)",
            id(3108),
            t = sql_second(9)
        ),
    ];
    for insert in inserts {
        ch.run(&insert, &[]);
    }
    // The wait's end and tool call join it through its turn's `end_of` and `parent_tool_call`
    // links; a failed attempt its call, the inner command its tool call, and the Codex facet its
    // call, through the session's `attempt_of`, `parent_tool_call` and `tier_of` links; only
    // Codex's `codex.tier` linker writes `tier_of`.
    insert_links(
        ch,
        tenant,
        "claude-code.wait",
        3101,
        &[("end_of", 3111, 3104), ("parent_tool_call", 3104, 3103)],
    );
    insert_links(
        ch,
        tenant,
        "test.linker",
        31,
        &[("attempt_of", 3109, 3102), ("parent_tool_call", 3107, 3103)],
    );
    insert_links(ch, tenant, "codex.tier", 31, &[("tier_of", 3113, 3114)]);
    ch.store_call_lines(tenant);
}

#[test]
#[ignore = "needs the services"]
#[expect(clippy::too_many_lines, reason = "one expected row per step kind")]
fn a_timeline_lists_every_step_of_its_session_by_start_with_its_kinds_end_facts() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_steps(&ch, tenant);
    store_steps(&ch, tenant, session(31));
    let step =
        |n: u32, start: u32, end: Option<u32>, status: StepStatus, facts: StepFacts| StepRow {
            id: event(n),
            // The OTel-only call's native timestamp is its end, not its displayed start.
            ts: instant(if n == 3110 { 20 } else { start }),
            turn_id: (![3101, 3105, 3106, 3108, 3110].contains(&n)).then(|| event(3101)),
            parent_id: match n {
                3103 => Some(event(3102)),
                3104 | 3107 => Some(event(3103)),
                _ => None,
            },
            start: instant(start),
            end: end.map(instant),
            status,
            facts,
        };
    let expected = [
        step(
            3101,
            0,
            Some(30),
            StepStatus::Ok,
            StepFacts::Turn {
                started_by: Some(TurnStarter::Person),
                codex_ttft_ms: None,
                requested_model: None,
                reported_input_tokens: None,
                reported_output_tokens: None,
            },
        ),
        step(
            3102,
            1,
            Some(3),
            StepStatus::Ok,
            StepFacts::LlmCall {
                requested_model: Some("model-r".to_owned()),
                served_model: Some("model-s".to_owned()),
                cost_reported_nano_usd: Some(777),
                ttft_ms: Some(250),
                stop_reason: Some("tool_use".to_owned()),
                failed_attempt_count: 1,
            },
        ),
        step(
            3103,
            4,
            Some(5),
            StepStatus::Error,
            StepFacts::ToolCall {
                name: "Bash".to_owned(),
                tool_kind: ToolKind::Builtin,
                category: Some(ToolCategory::Shell),
                server: Some("local".to_owned()),
                permission_decision: Some("accept".parse().expect("a decision")),
                decision_source: Some("config".parse().expect("a source")),
                exit_code: Some(2),
                result_size_bytes: Some(10),
                spawned_session_id: Some(session(32)),
                codex_has_run: None,
                shell_stages: vec![
                    ShellStageRow {
                        program: "git".to_owned(),
                        subcommand: Some("status".to_owned()),
                    },
                    ShellStageRow {
                        program: "ls".to_owned(),
                        subcommand: None,
                    },
                ],
            },
        ),
        step(
            3107,
            4,
            Some(6),
            StepStatus::Error,
            StepFacts::ToolCall {
                name: "exec_command".to_owned(),
                tool_kind: ToolKind::Builtin,
                category: Some(ToolCategory::Shell),
                server: None,
                permission_decision: Some("denied".parse().expect("a decision")),
                decision_source: Some("User".parse().expect("a source")),
                exit_code: Some(1),
                result_size_bytes: None,
                spawned_session_id: None,
                codex_has_run: None,
                shell_stages: Vec::new(),
            },
        ),
        step(
            3104,
            5,
            Some(8),
            StepStatus::Denied,
            StepFacts::Wait {
                wait_kind: WaitKind::Permission,
                permission_decision: Some("reject".parse().expect("a decision")),
                decision_source: Some("user_reject".parse().expect("a source")),
            },
        ),
        step(
            3105,
            6,
            Some(7),
            StepStatus::Ok,
            StepFacts::HookRun {
                event: "PreToolUse".parse().expect("an event"),
                command: Some("lint.sh".to_owned()),
                exit_code: Some(0),
            },
        ),
        step(
            3106,
            7,
            None,
            StepStatus::Ok,
            StepFacts::Compaction {
                trigger: None,
                tokens_before: Some(1000),
                tokens_after: Some(300),
                is_tokens_after_estimated: true,
            },
        ),
        step(
            3108,
            9,
            None,
            StepStatus::Ok,
            StepFacts::Compaction {
                trigger: Some(CompactionTrigger::Auto),
                tokens_before: Some(2000),
                tokens_after: Some(500),
                is_tokens_after_estimated: false,
            },
        ),
        step(
            3114,
            10,
            Some(12),
            StepStatus::Ok,
            StepFacts::LlmCall {
                requested_model: Some("model-x".to_owned()),
                served_model: Some("model-x".to_owned()),
                cost_reported_nano_usd: Some(99),
                ttft_ms: Some(120),
                stop_reason: None,
                failed_attempt_count: 0,
            },
        ),
        step(
            3115,
            11,
            Some(13),
            StepStatus::Error,
            StepFacts::ToolCall {
                name: "exec_command".to_owned(),
                tool_kind: ToolKind::Builtin,
                category: Some(ToolCategory::Shell),
                server: None,
                permission_decision: None,
                decision_source: None,
                exit_code: Some(1),
                result_size_bytes: Some(4),
                spawned_session_id: None,
                codex_has_run: None,
                shell_stages: Vec::new(),
            },
        ),
        step(
            3116,
            14,
            Some(16),
            StepStatus::Ok,
            StepFacts::ToolCall {
                name: "spawn_agent".to_owned(),
                tool_kind: ToolKind::Subagent,
                category: None,
                server: None,
                permission_decision: None,
                decision_source: None,
                exit_code: None,
                result_size_bytes: None,
                spawned_session_id: Some(session(34)),
                codex_has_run: None,
                shell_stages: Vec::new(),
            },
        ),
        step(
            3117,
            17,
            Some(18),
            StepStatus::Unknown,
            StepFacts::ToolCall {
                name: "web_search".to_owned(),
                tool_kind: ToolKind::Builtin,
                category: None,
                server: None,
                permission_decision: None,
                decision_source: None,
                exit_code: None,
                result_size_bytes: None,
                spawned_session_id: None,
                codex_has_run: Some(false),
                shell_stages: Vec::new(),
            },
        ),
        step(
            3110,
            18,
            Some(20),
            StepStatus::Ok,
            StepFacts::LlmCall {
                requested_model: Some("model-side".to_owned()),
                served_model: None,
                cost_reported_nano_usd: Some(55),
                ttft_ms: None,
                stop_reason: None,
                failed_attempt_count: 0,
            },
        ),
        step(
            3118,
            21,
            Some(22),
            StepStatus::Error,
            StepFacts::ToolCall {
                name: "exec".to_owned(),
                tool_kind: ToolKind::Builtin,
                category: None,
                server: None,
                permission_decision: None,
                decision_source: None,
                exit_code: None,
                result_size_bytes: None,
                spawned_session_id: None,
                codex_has_run: None,
                shell_stages: Vec::new(),
            },
        ),
        step(
            3119,
            23,
            Some(24),
            StepStatus::Cancelled,
            StepFacts::ToolCall {
                name: "wait".to_owned(),
                tool_kind: ToolKind::Builtin,
                category: None,
                server: None,
                permission_decision: None,
                decision_source: None,
                exit_code: None,
                result_size_bytes: None,
                spawned_session_id: None,
                codex_has_run: None,
                shell_stages: Vec::new(),
            },
        ),
    ];
    let all = ch.fetch_rows(&step_page(tenant, session(31), None, 1000));
    assert_eq!(all, expected);

    // Pages of three, each after the last step of the one before; the first ends between the two
    // tool calls that started together.
    let mut paged = Vec::new();
    let mut after = None;
    loop {
        let page = ch.fetch_rows(&step_page(tenant, session(31), after, 3));
        let Some(last) = page.last() else { break };
        after = Some(Cursor {
            at: last.start,
            id: last.id,
        });
        paged.extend(page);
    }
    assert_eq!(paged, expected);

    // Each call's speed and tier: Claude Code's served speed, and Codex's from its `tier_of`
    // facet. The priced lines sit on the test user's 100 MB cap, so they read uncapped, as TSV
    // whose last two columns are the speed and tier.
    let tiers: Vec<_> = ch
        .fetch(&call_costs(tenant, session(31)))
        .iter()
        .map(|line| {
            let columns: Vec<&str> = line.split('\t').collect();
            let [call, .., speed, tier] = columns.as_slice() else {
                panic!("a call's columns, not {line}");
            };
            (call.to_string(), speed.to_string(), tier.to_string())
        })
        .collect();
    let row =
        |n: u32, speed: &str, tier: &str| (event(n).to_string(), speed.to_owned(), tier.to_owned());
    assert_eq!(
        tiers,
        [
            row(3102, "fast", "\\N"),
            row(3110, "\\N", "\\N"),
            row(3114, "fast", "priority"),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
fn a_timeline_preserves_each_surviving_source_without_duplicating_the_call() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let cases = (0..8).map(|n| (n, n & 1 != 0, n & 2 != 0, n & 4 != 0));
    for (n, has_transcript, has_otel, has_hook) in cases.clone() {
        let params = |event_id, second| {
            [
                ("tenant_id", tenant.to_string()),
                ("session", session(100 + n).to_string()),
                ("event", event(event_id).to_string()),
                ("ts_ns", instant_ns(second)),
            ]
        };
        let call = 200 + n;
        if has_transcript {
            ch.run(
                "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, start_time, \
                     status, requested_model, served_model) \
                 WITH fromUnixTimestamp64Nano({ts_ns:Int64}, 'UTC') AS t \
                 SELECT {tenant_id:UUID}, unhex({event:String}), t, 'claude-code.transcript', \
                     unhex({session:String}), t, 'unknown', 'asked', 'served'",
                &params(call, 2),
            );
        }
        if has_otel {
            ch.run(
                "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
                     ttft_ms, cost_reported_nano_usd, requested_model, duration_ms) \
                 SELECT {tenant_id:UUID}, unhex({event:String}), \
                     fromUnixTimestamp64Nano({ts_ns:Int64}, 'UTC'), 'claude-code.otel', \
                     unhex({session:String}), 250, 777, 'asked', 3000",
                &params(call, 4),
            );
        }
        if has_hook {
            ch.run(
                "INSERT INTO core_hook_run (tenant_id, event_id, ts, stream, session_id, start_time, \
                     status, event) \
                 WITH fromUnixTimestamp64Nano({ts_ns:Int64}, 'UTC') AS t \
                 SELECT {tenant_id:UUID}, unhex({event:String}), t, 'claude-code.hook', \
                     unhex({session:String}), t, 'ok', 'Stop'",
                &params(300 + n, 4),
            );
        }
    }
    ch.store_session_steps(tenant);
    for (n, has_transcript, has_otel, has_hook) in cases {
        let steps = ch.fetch_rows(&step_page(tenant, session(100 + n), None, 10));
        assert_eq!(
            steps.len(),
            usize::from(has_hook) + usize::from(has_transcript || has_otel),
            "case {n}"
        );
        if has_hook {
            assert_eq!(steps.last().map(|row| row.id), Some(event(300 + n)));
        }
        if has_transcript || has_otel {
            let step = steps.first().expect("a call");
            assert_eq!(step.id, event(200 + n));
            assert_eq!(step.start, instant(if has_otel { 1 } else { 2 }));
            assert_eq!(step.end, has_otel.then(|| instant(4)));
            assert_eq!(
                step.status,
                if has_otel {
                    StepStatus::Ok
                } else {
                    StepStatus::Unknown
                }
            );
            assert_eq!(
                step.facts,
                StepFacts::LlmCall {
                    requested_model: Some("asked".to_owned()),
                    served_model: has_transcript.then(|| "served".to_owned()),
                    cost_reported_nano_usd: has_otel.then_some(777),
                    ttft_ms: has_otel.then_some(250),
                    stop_reason: None,
                    failed_attempt_count: 0,
                }
            );
        }
    }
}

#[test]
#[ignore = "needs the services"]
fn a_call_with_no_end_of_its_own_runs_over_its_facets_request_window() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    // A Claude Code transcript's call records no end. Its OTel facet, sent once the request
    // ended, says it took three seconds, so it began a second before the transcript's line.
    let s = id(33);
    for insert in [
        format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, start_time, \
             status, requested_model) VALUES ('{tenant}', {}, '2026-11-01 01:00:02', \
             'claude-code.transcript', {s}, '2026-11-01 01:00:02', 'unknown', 'model-r')",
            id(3301)
        ),
        format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, ttft_ms, \
             cost_reported_nano_usd, requested_model, duration_ms) VALUES ('{tenant}', {}, \
             '2026-11-01 01:00:04', 'claude-code.otel', {s}, 250, 777, 'model-r', 3000)",
            id(3301)
        ),
    ] {
        ch.run(&insert, &[]);
    }
    store_steps(&ch, tenant, session(33));

    assert_eq!(
        ch.fetch_rows(&step_page(tenant, session(33), None, 10)),
        [StepRow {
            id: event(3301),
            ts: instant(2),
            turn_id: None,
            parent_id: None,
            start: at("2026-11-01T01:00:01Z"),
            end: Some(at("2026-11-01T01:00:04Z")),
            status: StepStatus::Ok,
            facts: StepFacts::LlmCall {
                requested_model: Some("model-r".to_owned()),
                served_model: None,
                cost_reported_nano_usd: Some(777),
                ttft_ms: Some(250),
                stop_reason: None,
                failed_attempt_count: 0,
            },
        }]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_turn_with_no_end_ends_superseded_when_a_later_turn_of_its_session_starts() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    // Session 34: a turn a steer cut off, with no end; a turn Escape interrupted, whose
    // interruption marker ends it `cancelled`; and two turns with no end that start together,
    // ordered by `event_id`, the later of them its last. Session 35's one turn, with no end,
    // comes before all of them.
    ch.run(
        &format!(
            "INSERT INTO core_turn (tenant_id, event_id, ts, stream, session_id, start_time, \
             status) VALUES \
             ('{tenant}', {}, {a}, 'claude-code.transcript', {s}, {a}, 'unknown'), \
             ('{tenant}', {}, {b}, 'claude-code.transcript', {s}, {b}, 'unknown'), \
             ('{tenant}', {}, {c}, 'claude-code.transcript', {s}, {c}, 'unknown'), \
             ('{tenant}', {}, {c}, 'claude-code.transcript', {s}, {c}, 'unknown'), \
             ('{tenant}', {}, {o}, 'claude-code.transcript', {}, {o}, 'unknown')",
            id(3401),
            id(3402),
            id(3404),
            id(3403),
            id(3501),
            id(35),
            s = id(34),
            a = sql_second(1),
            b = sql_second(10),
            c = sql_second(20),
            o = sql_second(0),
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_turn_end (tenant_id, event_id, ts, stream, session_id, turn_id, \
             end_time, status) VALUES \
             ('{tenant}', {}, {e}, 'claude-code.transcript', {}, {}, {e}, 'cancelled')",
            id(3412),
            id(34),
            id(3402),
            e = sql_second(12),
        ),
        &[],
    );
    store_steps(&ch, tenant, session(34));
    store_steps(&ch, tenant, session(35));
    let turn = |n: u32, start: u32, end: Option<u32>, status: StepStatus| StepRow {
        id: event(n),
        ts: instant(start),
        turn_id: None,
        parent_id: None,
        start: instant(start),
        end: end.map(instant),
        status,
        facts: StepFacts::Turn {
            started_by: None,
            codex_ttft_ms: None,
            requested_model: None,
            reported_input_tokens: None,
            reported_output_tokens: None,
        },
    };
    let expected = [
        turn(3401, 1, Some(10), StepStatus::Superseded),
        turn(3402, 10, Some(12), StepStatus::Cancelled),
        turn(3403, 20, Some(20), StepStatus::Superseded),
        turn(3404, 20, None, StepStatus::Unknown),
    ];
    assert_eq!(
        ch.fetch_rows(&step_page(tenant, session(34), None, 10)),
        expected
    );
    assert_eq!(
        ch.fetch_rows(&step_page(tenant, session(35), None, 10)),
        [turn(3501, 0, None, StepStatus::Unknown)]
    );

    // A page of one turn still reads its successor, which the page leaves out.
    let mut paged = Vec::new();
    let mut after = None;
    loop {
        let page = ch.fetch_rows(&step_page(tenant, session(34), after, 1));
        let Some(last) = page.last() else { break };
        after = Some(Cursor {
            at: last.start,
            id: last.id,
        });
        paged.extend(page);
    }
    assert_eq!(paged, expected);
}

#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "a ClickHouse placeholder, not a format argument"
)]
fn a_timeline_shows_only_its_sessions_newest_batch_of_steps() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let hook = |n: u32, second: u32| {
        format!(
            "INSERT INTO core_hook_run (tenant_id, event_id, ts, stream, session_id, start_time, \
             status, event, command, exit_code) VALUES ('{tenant}', {}, {t}, 'claude-code.hook', \
             {}, {t}, 'ok', 'Stop', 'notify.sh', 0)",
            id(n),
            id(40),
            t = format_args!("'2026-11-01 01:00:{second:02}'"),
        )
    };
    let shown = |ch: &ClickHouse| -> Vec<EventId> {
        ch.fetch_rows(&step_page(tenant, session(40), None, 10))
            .into_iter()
            .map(|step| step.id)
            .collect()
    };

    // A session no batch has stored shows no step, whatever its rows.
    ch.run(&hook(4001, 1), &[]);
    assert_eq!(shown(&ch), []);

    // A newer batch holds every step once, those an older batch stored as well.
    store_steps(&ch, tenant, session(40));
    ch.run(&hook(4002, 2), &[]);
    store_steps(&ch, tenant, session(40));
    assert_eq!(shown(&ch), [event(4001), event(4002)]);

    // Another consumer's newer batch of the session doesn't hide its steps, even at a version
    // above the steps' own, which outranks any generation.
    ch.store_session_batch(
        tenant,
        session(40),
        (SESSION_FACTS_CONSUMER, SESSION_STEPS_VERSION + 1),
        &session_facts_insert_sql(SESSIONS_PARAM_SQL),
        &[],
    );
    assert_eq!(shown(&ch), [event(4001), event(4002)]);

    // An empty newest batch, as after a replay removed the session's rows, shows none.
    ch.run(
        "DELETE FROM core_hook_run WHERE tenant_id = {tenant_id:UUID}",
        &[("tenant_id", tenant.to_string())],
    );
    store_steps(&ch, tenant, session(40));
    assert_eq!(shown(&ch), []);
}

#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
fn a_stored_tool_call_carries_its_rows_origin_and_the_tools_columns() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let s = id(41);
    let t = |second: u32| format!("'2026-11-01 01:00:{second:02}'");
    for insert in [
        // A subagent call that asked for one type and started another, with a skill, a shell
        // parse, an OTel error type and a permission check; a call with none of them; and a
        // subagent call with no end, which keeps the type it asked for.
        format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, host, session_id, \
             start_time, status, name, kind, skill_name, requested_agent_type) VALUES \
             ('{tenant}', {}, {}, 'claude-code.transcript', 'host-a', {s}, {}, 'unknown', 'Task', \
              'subagent', 'pdf', 'Explore'), \
             ('{tenant}', {}, {}, 'codex.rollout', 'host-b', {s}, {}, 'ok', 'shell', 'builtin', \
              NULL, NULL), \
             ('{tenant}', {}, {}, 'claude-code.transcript', 'host-a', {s}, {}, 'unknown', 'Task', \
              'subagent', NULL, 'Explore')",
            id(4101),
            t(2),
            t(1),
            id(4102),
            t(4),
            t(3),
            id(4103),
            t(7),
            t(6),
        ),
        format!(
            "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, end_time, \
             status, spawned_agent_type, spawned_session_id) VALUES \
             ('{tenant}', {}, {e}, 'claude-code.transcript', {s}, {e}, 'ok', 'general-purpose', \
              {})",
            id(4101),
            id(42),
            e = t(5),
        ),
        format!(
            "INSERT INTO core_tool_call_otel (tenant_id, event_id, ts, stream, session_id, \
             claude_code_error_type) VALUES ('{tenant}', {}, {}, 'claude-code.otel', {s}, 'timeout')",
            id(4101),
            t(5),
        ),
        format!(
            "INSERT INTO core_tool_call_shell (tenant_id, event_id, ts, stream, session_id, \
             parse_status, stages) VALUES \
             ('{tenant}', {}, {}, 'claude-code.transcript', {s}, 'clean', [('cargo', 'test')])",
            id(4101),
            t(2),
        ),
        format!(
            "INSERT INTO core_claude_code_span (tenant_id, event_id, ts, stream, session_id, kind, \
             trace_id, span_id, parent_span_id, start_time, end_time, step_event_id, \
             permission_decision, decision_source, bash_command_class) VALUES \
             ('{tenant}', {}, {}, 'claude-code.otel', {s}, 'claude_code.tool', '{trace}', \
              '00000000000000d1', NULL, {}, {}, {}, NULL, NULL, 'vcs'), \
             ('{tenant}', {}, {}, 'claude-code.otel', {s}, 'claude_code.tool.blocked_on_user', \
              '{trace}', '00000000000000e1', '00000000000000d1', {}, {}, NULL, 'accept', 'config', \
              NULL)",
            id(4111),
            t(1),
            t(1),
            t(5),
            id(4101),
            id(4112),
            t(1),
            t(1),
            t(3),
            trace = "0af7651916cd43dd8448eb211c80319c",
        ),
    ] {
        ch.run(&insert, &[]);
    }
    store_steps(&ch, tenant, session(41));

    // A spawned session is stored as its id's 16 bytes, as a session's own id is.
    let stored = ch.run(
        "SELECT lower(hex(event_id)), ts, stream, host, start, end, status, skill_name, \
            subagent_type, error_type, bash_command_class, permission_check_ms, \
            shell_parse_status, lower(hex(spawned_session_id)) \
         FROM core_session_step WHERE tenant_id = {tenant_id:UUID} ORDER BY event_id FORMAT TSV",
        &[("tenant_id", tenant.to_string())],
    );
    assert_eq!(
        stored.lines().collect::<Vec<_>>(),
        [
            format!(
                "{}\t2026-11-01 01:00:02.000000000\tclaude-code.transcript\thost-a\t\
                 2026-11-01 01:00:01.000000000\t2026-11-01 01:00:05.000000000\tok\tpdf\t\
                 general-purpose\ttimeout\tvcs\t2000\tclean\t{}",
                event(4101),
                session(42)
            ),
            format!(
                "{}\t2026-11-01 01:00:04.000000000\tcodex.rollout\thost-b\t\
                 2026-11-01 01:00:03.000000000\t\\N\tok\t\\N\t\\N\t\\N\t\\N\t\\N\t\\N\t\\N",
                event(4102)
            ),
            format!(
                "{}\t2026-11-01 01:00:07.000000000\tclaude-code.transcript\thost-a\t\
                 2026-11-01 01:00:06.000000000\t\\N\tunknown\t\\N\tExplore\t\\N\t\\N\t\\N\t\\N\t\\N",
                event(4103)
            ),
        ]
    );
}

/// Inserts a subagent's model call and tool call, session 44, with the call's end fact, the tool
/// call's end and every OTel record of both under its root's session, 45, as Claude Code's
/// subagents' records name their root.
fn insert_subagent_with_records_in_its_root(ch: &ClickHouse, tenant: TenantId) {
    let (subagent, root) = (id(44), id(45));
    let t = |second: u32| format!("'2026-11-01 01:00:{second:02}'");
    for insert in [
        // The subagent's transcript: a model call with no end of its own, its end fact, and a
        // tool call.
        format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, start_time, \
             status, requested_model) VALUES ('{tenant}', {}, {t}, 'claude-code.transcript', \
             {subagent}, {t}, 'unknown', 'model-r')",
            id(4401),
            t = t(2),
        ),
        format!(
            "INSERT INTO core_claude_code_llm_call_end (tenant_id, event_id, ts, stream, \
             session_id, stop_reason) VALUES ('{tenant}', {}, {}, 'claude-code.transcript', \
             {root}, 'tool_use')",
            id(4401),
            t(4),
        ),
        format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, start_time, \
             status, name, kind) VALUES ('{tenant}', {}, {t}, 'claude-code.transcript', \
             {subagent}, {t}, 'ok', 'Bash', 'builtin')",
            id(4402),
            t = t(5),
        ),
        // The tool call's end, in the root's session, as a subagent call's end can sit in another
        // session than the call.
        format!(
            "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, end_time, \
             status, result_size_bytes) VALUES ('{tenant}', {}, {e}, 'claude-code.transcript', \
             {root}, {e}, 'ok', 61)",
            id(4402),
            e = t(8),
        ),
        // Their OTel records, under the root's session: the call's facet, which timed it, and the
        // tool call's facet, decision and spans.
        format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, ttft_ms, \
             cost_reported_nano_usd, requested_model, duration_ms) VALUES ('{tenant}', {}, {}, \
             'claude-code.otel', {root}, 250, 777, 'model-r', 3000)",
            id(4401),
            t(4),
        ),
        format!(
            "INSERT INTO core_tool_call_otel (tenant_id, event_id, ts, stream, session_id, \
             claude_code_error_type) VALUES ('{tenant}', {}, {}, 'claude-code.otel', {root}, \
             'timeout')",
            id(4402),
            t(7),
        ),
        format!(
            "INSERT INTO core_tool_call_decision (tenant_id, event_id, ts, stream, session_id, \
             tool_call_id, permission_decision, decision_source) VALUES ('{tenant}', {}, {}, \
             'claude-code.otel', {root}, {}, 'accept', 'config')",
            id(4403),
            t(5),
            id(4402),
        ),
        format!(
            "INSERT INTO core_claude_code_span (tenant_id, event_id, ts, stream, session_id, kind, \
             trace_id, span_id, parent_span_id, start_time, end_time, step_event_id) VALUES \
             ('{tenant}', {}, {}, 'claude-code.otel', {root}, 'claude_code.tool', '{trace}', \
              '00000000000000d1', NULL, {}, {}, {}), \
             ('{tenant}', {}, {}, 'claude-code.otel', {root}, 'claude_code.tool.blocked_on_user', \
              '{trace}', '00000000000000e1', '00000000000000d1', {}, {}, NULL)",
            id(4411),
            t(5),
            t(5),
            t(7),
            id(4402),
            id(4412),
            t(5),
            t(5),
            t(6),
            trace = "0af7651916cd43dd8448eb211c80319c",
        ),
    ] {
        ch.run(&insert, &[]);
    }
}

// Claude Code's OTel records of a subagent's calls name the root's session, so a session stored
// alone reads its calls' facts wherever they are.
#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
fn a_calls_otel_records_in_another_session_fill_its_steps() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_subagent_with_records_in_its_root(&ch, tenant);
    store_steps(&ch, tenant, session(44));

    let steps = ch.fetch_rows(&step_page(tenant, session(44), None, 10));
    let [call, _] = steps.as_slice() else {
        panic!("a model call and a tool call, not {steps:?}");
    };
    assert_eq!(
        *call,
        StepRow {
            id: event(4401),
            ts: instant(2),
            turn_id: None,
            parent_id: None,
            start: at("2026-11-01T01:00:01Z"),
            end: Some(at("2026-11-01T01:00:04Z")),
            status: StepStatus::Ok,
            facts: StepFacts::LlmCall {
                requested_model: Some("model-r".to_owned()),
                served_model: None,
                cost_reported_nano_usd: Some(777),
                ttft_ms: Some(250),
                stop_reason: Some("tool_use".to_owned()),
                failed_attempt_count: 0,
            },
        }
    );
    let tool = ch.run(
        "SELECT end, status, result_size_bytes, permission_decision, decision_source, \
            error_type, permission_check_ms \
         FROM core_session_step WHERE tenant_id = {tenant_id:UUID} AND kind = 'tool_call' \
         FORMAT TSV",
        &[("tenant_id", tenant.to_string())],
    );
    assert_eq!(
        tool.trim_end(),
        "2026-11-01 01:00:08.000000000\tok\t61\taccept\tconfig\ttimeout\t1000"
    );
}

#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
fn a_reply_that_ended_early_ends_its_step_as_its_event_says() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let of_session = [
        ("owner", tenant.to_string()),
        ("session", session(44).to_string()),
    ];
    // Four calls the transcript wrote, and a compaction's try, which only its event did.
    ch.run(
        "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, start_time, \
         end_time, status) \
         SELECT {owner:UUID}, toFixedString(id, 16), '2026-11-01 01:00:05', stream, \
            unhex({session:String}), '2026-11-01 01:00:05', end_time, status \
         FROM values('id String, stream String, end_time Nullable(DateTime), status String', \
            ('whole', 'claude-code.transcript', NULL, 'unknown'), \
            ('failed', 'claude-code.transcript', NULL, 'unknown'), \
            ('cancelled', 'claude-code.transcript', NULL, 'unknown'), \
            ('untimed', 'claude-code.transcript', NULL, 'unknown'), \
            ('compact', 'claude-code.otel', '2026-11-01 01:00:05', 'error'))",
        &of_session,
    );
    // Their events, one without a duration, and a side request's, whose event alone counts it.
    ch.run(
        "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
         duration_ms, attributes) \
         SELECT {owner:UUID}, toFixedString(id, 16), '2026-11-01 01:00:05', 'claude-code.otel', \
            unhex({session:String}), if(id = 'untimed', NULL, 1000), \
            if(request_status = '', map(), map('claude-code.request_status', request_status)) \
         FROM values('id String, request_status String', ('whole', ''), ('failed', 'error'), \
            ('cancelled', 'cancelled'), ('untimed', 'error'), ('compact', 'error'), \
            ('side', 'cancelled'))",
        &of_session,
    );
    store_steps(&ch, tenant, session(44));

    assert_eq!(
        ch.run(
            "SELECT toStringCutToZero(event_id) AS id, status, end IS NOT NULL, \
                is_compaction_request \
             FROM core_session_step WHERE tenant_id = {owner:UUID} ORDER BY id FORMAT TSV",
            &of_session[..1],
        )
        .lines()
        .collect::<Vec<_>>(),
        [
            "cancelled\tcancelled\t1\tfalse",
            "compact\terror\t1\ttrue",
            "failed\terror\t1\tfalse",
            "side\tcancelled\t1\tfalse",
            "untimed\terror\t1\tfalse",
            "whole\tok\t1\tfalse",
        ]
    );
}

#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
fn conflicting_claude_decisions_leave_one_step_without_an_answer() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let owner = [("owner", tenant.to_string())];
    ch.run(
        "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, start_time) \
         SELECT {owner:UUID}, toFixedString(toString(number), 16), '2026-11-01 01:00:00', \
            'claude-code.transcript', unhex({session:String}), '2026-11-01 01:00:00' \
         FROM numbers(1, 3)",
        &[
            ("owner", tenant.to_string()),
            ("session", session(44).to_string()),
        ],
    );
    // Same-time disagreement, a different source, and two agreeing answers. Another
    // tenant's rejection cannot suppress the last call's answer.
    ch.run(
        "INSERT INTO core_tool_call_decision (tenant_id, event_id, ts, stream, session_id, \
         tool_call_id, permission_decision, decision_source) \
         SELECT if(n = 7, {other:UUID}, {owner:UUID}), toFixedString(toString(n), 16), \
            addSeconds(toDateTime('2026-11-01 01:00:00'), seconds), 'claude-code.otel', \
            unhex({session:String}), toFixedString(toString(call_id), 16), answer, source \
         FROM values('n UInt8, call_id UInt8, seconds UInt8, answer String, source String', \
            (1, 1, 1, 'accept', 'user_temporary'), (2, 1, 1, 'reject', 'user_reject'), \
            (3, 2, 1, 'accept', 'config'), (4, 2, 2, 'accept', 'user_temporary'), \
            (5, 3, 1, 'accept', 'config'), (6, 3, 2, 'accept', 'config'), \
            (7, 3, 1, 'reject', 'user_reject'))",
        &[
            ("owner", tenant.to_string()),
            ("other", ch.new_tenant().to_string()),
            ("session", session(44).to_string()),
        ],
    );
    store_steps(&ch, tenant, session(44));
    let actual = ch.run(
        "SELECT permission_decision, decision_source FROM core_session_step \
         WHERE tenant_id = {owner:UUID} ORDER BY event_id FORMAT TSV",
        &owner,
    );
    assert_eq!(
        actual.lines().collect::<Vec<_>>(),
        ["\\N\t\\N", "\\N\t\\N", "accept\tconfig"]
    );
}

#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
fn a_codex_call_uses_only_its_own_unambiguous_wait_decision_as_a_fallback() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let owner = [("owner", tenant.to_string())];
    ch.run(
        "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, \
         start_time, native_id, name, kind) SELECT {owner:UUID}, toFixedString(toString(number), 16), \
         '2026-11-01 01:00:02', 'codex.rollout', toFixedString('first', 16), '2026-11-01 01:00:02', \
         concat('exec-', toString(number)), 'exec_command', 'builtin' FROM numbers(1, 6)",
        &owner,
    );
    // Two verdicts for one call cannot establish a single answer. Another tenant or
    // session can reuse the same native id, and network approvals have no source.
    ch.run(
        "INSERT INTO core_wait_end (tenant_id, event_id, ts, stream, session_id, \
         end_time, attributes, permission_decision, decision_source) \
         SELECT if(n = 4, {other:UUID}, {owner:UUID}), toFixedString(concat(toString(n), decision), 16), \
            '2026-11-01 01:00:02', 'codex.otel', toFixedString(if(n = 5, 'second', 'first'), 16), \
            '2026-11-01 01:00:02', map('codex.call_id', concat('exec-', toString(n))), decision, source \
         FROM values('n UInt8, decision String, source Nullable(String)', \
            (1, 'approved', 'User'), (2, 'approved', 'User'), (2, 'denied', 'User'), \
            (3, 'approved', 'User'), (4, 'approved', 'User'), (5, 'approved', 'User'), \
            (6, 'approved', NULL))",
        &[("owner", tenant.to_string()), ("other", ch.new_tenant().to_string())],
    );
    ch.run(
        "INSERT INTO core_tool_call_decision (tenant_id, event_id, ts, stream, session_id, \
         tool_call_id, permission_decision, decision_source) SELECT {owner:UUID}, toFixedString('direct', 16), \
         '2026-11-01 01:00:02', 'codex.otel', toFixedString('first', 16), toFixedString('3', 16), 'denied', 'Config'",
        &owner,
    );
    ch.run(
        &session_steps_insert_sql("(toFixedString('first', 16), toFixedString('second', 16))"),
        &[
            ("tenant_id", tenant.to_string()),
            ("linker_version", SESSION_STEPS_VERSION.to_string()),
            ("generation", "1".to_owned()),
        ],
    );
    let actual = ch.run(
        "SELECT permission_decision, decision_source FROM core_session_step \
         WHERE tenant_id = {owner:UUID} ORDER BY event_id FORMAT TSV",
        &owner,
    );
    let absent = "\\N\t\\N";
    assert_eq!(
        actual.lines().collect::<Vec<_>>(),
        [
            "approved\tUser",
            absent,
            "denied\tConfig",
            absent,
            absent,
            absent
        ]
    );
}

// The rule stores each session's steps the same whichever sessions share its statement, as a
// bulk store of many sessions at once relies on.
#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
fn a_session_stored_with_others_has_the_steps_it_has_alone() {
    let ch = ClickHouse::connect();
    // One tenant stores the subagent alone and the other with its root, so no merge folds one
    // batch into the other.
    let (alone, together) = (ch.new_tenant(), ch.new_tenant());
    for (tenant, sessions) in [
        (alone, format!("({})", id(44))),
        (together, format!("({}, {})", id(44), id(45))),
    ] {
        insert_subagent_with_records_in_its_root(&ch, tenant);
        ch.run(
            &session_steps_insert_sql(&sessions),
            &[
                ("tenant_id", tenant.to_string()),
                ("linker_version", SESSION_STEPS_VERSION.to_string()),
                ("generation", "1".to_owned()),
            ],
        );
    }

    let stored = |tenant: TenantId| {
        ch.run(
            "SELECT * EXCEPT (tenant_id) FROM core_session_step \
             WHERE tenant_id = {tenant_id:UUID} AND session_id = unhex({session:String}) \
             ORDER BY event_id FORMAT TSV",
            &[
                ("tenant_id", tenant.to_string()),
                ("session", session(44).to_string()),
            ],
        )
    };
    let steps = stored(alone);
    assert_eq!(steps.lines().count(), 2, "{steps}");
    assert_eq!(stored(together), steps);
}

// A settle writes a batch's steps, then its header: a merge in between keeps the batch the newest
// header names, so the timeline never reads empty while a session is stored again.
#[test]
#[ignore = "needs the services"]
fn a_merge_between_a_batchs_steps_and_its_header_keeps_the_batch_before() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let hook = |n: u32, second: u32| {
        format!(
            "INSERT INTO core_hook_run (tenant_id, event_id, ts, stream, session_id, start_time, \
             status, event) VALUES ('{tenant}', {}, {t}, 'claude-code.hook', {}, {t}, 'ok', 'Stop')",
            id(n),
            id(46),
            t = format_args!("'2026-11-01 01:00:{second:02}'"),
        )
    };
    let shown = |ch: &ClickHouse| -> Vec<EventId> {
        ch.fetch_rows(&step_page(tenant, session(46), None, 10))
            .into_iter()
            .map(|step| step.id)
            .collect()
    };
    ch.run(&hook(4601, 1), &[]);
    store_steps(&ch, tenant, session(46));

    // The next batch's steps land, and a merge runs, before its header does.
    ch.run(&hook(4602, 2), &[]);
    ch.run(
        &session_steps_insert_sql(SESSIONS_PARAM_SQL),
        &[
            ("tenant_id", tenant.to_string()),
            ("sessions", sessions_param(&[session(46)])),
            ("linker_version", SESSION_STEPS_VERSION.to_string()),
            ("generation", u64::MAX.to_string()),
        ],
    );
    ch.run("OPTIMIZE TABLE core_session_step FINAL", &[]);
    assert_eq!(shown(&ch), [event(4601)], "the batch before still shows");

    store_steps(&ch, tenant, session(46));
    assert_eq!(shown(&ch), [event(4601), event(4602)]);
}

/// Stores `session`'s steps as the link loop's `core.session_steps` consumer does.
fn store_steps(ch: &ClickHouse, tenant: TenantId, session: SessionId) {
    ch.store_session_batch(
        tenant,
        session,
        (SESSION_STEPS_CONSUMER, SESSION_STEPS_VERSION),
        &session_steps_insert_sql(SESSIONS_PARAM_SQL),
        &[],
    );
}

/// Inserts message `n` of session `session` at offset `offset`, when it has one, and `second`,
/// following `parent`, from `stream`, with content `blocks` when it has a content row.
#[expect(
    clippy::too_many_arguments,
    reason = "one argument per column the thread order reads"
)]
fn insert_message(
    ch: &ClickHouse,
    tenant: TenantId,
    session: u32,
    n: u32,
    (offset, second): (Option<u32>, u32),
    parent: Option<u32>,
    stream: &str,
    blocks: Option<&str>,
) {
    let ts = sql_second(second);
    let parent = parent.map_or_else(|| "NULL".to_owned(), id);
    let offset = offset.map_or_else(|| "NULL".to_owned(), |offset| offset.to_string());
    ch.run(
        &format!(
            "INSERT INTO core_message (tenant_id, event_id, ts, stream, session_id, native_id, \
             parent_event_id, role, source_offset) VALUES \
             ('{tenant}', {}, {ts}, '{stream}', {}, 'n{n}', {parent}, 'user', {offset})",
            id(n),
            id(session)
        ),
        &[],
    );
    if let Some(blocks) = blocks {
        ch.run(
            &format!(
                "INSERT INTO core_content_messages (tenant_id, event_id, ts, stream, session_id, \
                 blocks, text) VALUES ('{tenant}', {}, {ts}, '{stream}', {}, {{blocks:String}}, '')",
                id(n),
                id(session)
            ),
            &[("blocks", blocks.to_owned())],
        );
    }
}

/// Inserts session 51's chain of five Claude Code messages, whose second line is stamped before
/// its parent and whose ids sort against the thread, the last two with no content row and the
/// last a side chain's failed request in a turn, and session 52's Codex messages, which name no
/// parents: two written out of time order, then five with no offset, whose times and ids alone
/// order them.
fn insert_threads(ch: &ClickHouse, tenant: TenantId) {
    let transcript = "claude-code.transcript";
    insert_message(
        ch,
        tenant,
        51,
        5004,
        (Some(100), 5),
        None,
        transcript,
        Some(r#"[{"type":"text","text":"hi"}]"#),
    );
    insert_message(
        ch,
        tenant,
        51,
        5003,
        (Some(200), 1),
        Some(5004),
        transcript,
        Some(r#"[{"type":"tool_use","id":"toolu_5","name":"Bash","input":{}}]"#),
    );
    insert_message(
        ch,
        tenant,
        51,
        5002,
        (Some(300), 3),
        Some(5003),
        transcript,
        Some(r#"[{"type":"tool_result","tool_use_id":"toolu_5","content":"ok"}]"#),
    );
    insert_message(
        ch,
        tenant,
        51,
        5001,
        (Some(400), 2),
        Some(5002),
        transcript,
        None,
    );
    insert_message(
        ch,
        tenant,
        52,
        5011,
        (Some(10), 9),
        None,
        "codex.rollout",
        Some("[]"),
    );
    insert_message(
        ch,
        tenant,
        52,
        5012,
        (Some(20), 8),
        None,
        "codex.rollout",
        Some("[]"),
    );
    // A page of three ends between two of these whose times differ while their ids sort the
    // other way, and another page between two that share a time.
    for (n, second) in [(5016, 7), (5013, 8), (5014, 8), (5017, 9), (5018, 9)] {
        insert_message(
            ch,
            tenant,
            52,
            n,
            (None, second),
            None,
            "codex.rollout",
            Some("[]"),
        );
    }
    ch.run(
        &format!(
            "INSERT INTO core_message (tenant_id, event_id, ts, stream, session_id, turn_id, \
             native_id, parent_event_id, role, source_offset, claude_code_is_sidechain, \
             claude_code_is_api_error) VALUES \
             ('{tenant}', {}, '2026-11-01 01:00:06', '{transcript}', {}, {}, 'n5005', {}, \
              'assistant', 500, true, true)",
            id(5005),
            id(51),
            id(5100),
            id(5001)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, native_id, \
             name, kind, status) VALUES \
             ('{tenant}', {}, '2026-11-01 01:00:01', '{transcript}', {}, 'toolu_5', 'Bash', 'builtin', 'ok')",
            id(5105),
            id(51)
        ),
        &[],
    );
}

/// The page of at most `limit` of `tenant`'s session `n`'s messages after `after`.
fn page(tenant: TenantId, n: u32, after: Option<ThreadCursor>, limit: u32) -> TranscriptPage {
    TranscriptPage {
        tenant,
        session: session(n),
        after,
        skip: 0,
        limit,
    }
}

/// Session `n`'s messages of `tenant`, read three to a page.
fn thread(ch: &ClickHouse, tenant: TenantId, n: u32) -> Vec<scry_feature_sessions::MessageRow> {
    let mut messages = Vec::new();
    let mut after = None;
    loop {
        let page = ch.fetch_rows(&page(tenant, n, after, 3).messages());
        let Some(last) = page.last() else { break };
        after = Some(ThreadCursor {
            offset: last.thread_offset,
            at: last.ts,
            id: last.id,
        });
        messages.extend(page);
    }
    messages
}

#[test]
#[ignore = "needs the services"]
fn a_transcript_puts_each_message_after_the_one_it_follows_whatever_its_time_or_id() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_threads(&ch, tenant);
    let chain = thread(&ch, tenant, 51);
    let ids: Vec<EventId> = chain.iter().map(|message| message.id).collect();
    assert_eq!(
        ids,
        [
            event(5004),
            event(5003),
            event(5002),
            event(5001),
            event(5005)
        ]
    );
    for (position, message) in chain.iter().enumerate() {
        if let Some(parent) = message.parent_id {
            assert!(
                ids[..position].contains(&parent),
                "{message:?} before its parent"
            );
        }
    }
    let marks: Vec<_> = chain
        .iter()
        .map(|message| (message.turn_id, message.is_sidechain, message.is_api_error))
        .collect();
    let plain = (None, false, false);
    assert_eq!(
        marks,
        [plain, plain, plain, plain, (Some(event(5100)), true, true)]
    );
    let codex: Vec<EventId> = thread(&ch, tenant, 52)
        .iter()
        .map(|message| message.id)
        .collect();
    assert_eq!(codex, [5011, 5012, 5016, 5013, 5014, 5017, 5018].map(event));
}

#[test]
#[ignore = "needs the services"]
fn a_page_after_a_cursor_reads_its_own_messages_text() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_threads(&ch, tenant);
    let first = ch.fetch_rows(&page(tenant, 51, None, 2).messages());
    let last = first.last().expect("a first page");
    let after = ThreadCursor {
        offset: last.thread_offset,
        at: last.ts,
        id: last.id,
    };
    // A one-message page at the chain's third message, the first with text past the first page:
    // a text read that ignored the cursor would read the first message's instead.
    let one = ch.fetch_rows(&page(tenant, 51, Some(after), 1).messages());
    let texts: Vec<(EventId, Option<&str>)> = one
        .iter()
        .map(|message| (message.id, message.blocks.as_deref()))
        .collect();
    assert_eq!(
        texts,
        [(
            event(5002),
            Some(r#"[{"type":"tool_result","tool_use_id":"toolu_5","content":"ok"}]"#)
        )]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_page_passes_over_messages_and_the_extent_says_how_many_there_are() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_threads(&ch, tenant);
    let skipped = TranscriptPage {
        skip: 3,
        ..page(tenant, 51, None, 1)
    };
    let ids: Vec<EventId> = ch
        .fetch_rows(&skipped.messages())
        .iter()
        .map(|message| message.id)
        .collect();
    assert_eq!(ids, [event(5001)]);
    // Session 51's five messages were written at seconds 5, 1, 3, 2 and 6, in thread order, so each
    // time finds the message of that time wherever it stands.
    for (second, position) in [(0, 1), (1, 1), (2, 3), (3, 2), (4, 0), (6, 4), (59, 5)] {
        assert_eq!(
            ch.fetch_rows(&transcript_extent(tenant, session(51), instant(second))),
            [TranscriptExtentRow {
                message_count: 5,
                position,
            }],
            "{second}"
        );
    }
}

#[test]
#[ignore = "needs the services"]
fn a_session_is_found_by_the_start_of_its_id_or_of_its_harness() {
    let ch = ClickHouse::connect();
    let (tenant, other) = (ch.new_tenant(), ch.new_tenant());
    let id = |start: &str| format!("{start:0<32}");
    for (owner, start, native) in [
        (tenant, "ab01", "5e55a0e1-0000-4000-8000-000000000001"),
        (tenant, "ab02", "5e55b0e1-0000-4000-8000-000000000002"),
        (other, "ab03", "5e55a0e1-0000-4000-8000-000000000003"),
    ] {
        ch.run(
            &format!(
                "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness, native_id) \
                 VALUES ('{owner}', unhex('{}'), {}, 'claude-code.transcript', 'claude-code', \
                 '{native}')",
                id(start),
                sql_second(1)
            ),
            &[],
        );
    }
    for owner in [tenant, other] {
        store_and_read(&ch, owner, &[]);
    }
    let (first, second) = (id("ab01"), id("ab02"));
    for (text, found) in [
        ("ab01", vec![&first]),
        ("AB", vec![&first, &second]),
        ("5e55b0e1", vec![&second]),
        ("5e55a0e1-0000-4000-8000-000000000001", vec![&first]),
        // A start, not any part of an id, and never a pattern.
        ("0e1", vec![]),
        ("%", vec![]),
    ] {
        let rows = ch.fetch_rows(&named_sessions(tenant, text, 10));
        let ids: Vec<String> = rows.iter().map(|row| row.id.to_string()).collect();
        assert_eq!(ids.iter().collect::<Vec<_>>(), found, "{text}");
    }
    assert_eq!(ch.fetch_rows(&named_sessions(tenant, "", 1)).len(), 1);
}

#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "a ClickHouse placeholder, not a format argument"
)]
fn a_pages_results_are_the_ones_its_messages_lines_wrote() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    // Session 55's three messages, each from its own transcript line.
    for (n, offset, line) in [(5501, 10, "1, 0"), (5502, 20, "1, 1"), (5503, 30, "2, 0")] {
        ch.run(
            &format!(
                "INSERT INTO core_message (tenant_id, event_id, ts, stream, raw_ref, session_id, \
                 role, source_offset) VALUES ('{tenant}', {}, '2026-11-01 01:00:00', \
                 'claude-code.transcript', ('raw_otel_logs', {line}), {}, 'user', {offset})",
                id(n),
                id(55)
            ),
            &[],
        );
    }
    // The results the second and third lines wrote, the second's again by a later normalizer,
    // and one of session 56's from a line of the same place.
    for (n, session, line, version, result) in [
        (5602, 55, "1, 1", 0, "second"),
        (5602, 55, "1, 1", 2, "second, renormalized"),
        (5603, 55, "2, 0", 0, "third"),
        (5604, 56, "1, 1", 0, "other"),
    ] {
        ch.run(
            &format!(
                "INSERT INTO core_content_tool_results (tenant_id, event_id, ts, stream, raw_ref, \
                 session_id, normalizer_version, result) VALUES ('{tenant}', {}, \
                 '2026-11-01 01:00:00', 'claude-code.transcript', ('raw_otel_logs', {line}), {}, \
                 {version}, '{result}')",
                id(n),
                id(session)
            ),
            &[],
        );
    }
    // Each result reads with the revision of the row it comes from: the newest normalizer's.
    let result = |n: u32, normalizer_version: u32, result: &str| {
        let hash = ch.json_rows(
            "SELECT toString(cityHash64({result:String})) AS hash",
            &[("result", result.to_owned())],
        );
        ToolResultRow {
            id: event(n),
            result: result.to_owned(),
            normalizer_version,
            content_hash: hash[0]["hash"]
                .as_str()
                .and_then(|hash| hash.parse().ok())
                .expect("a decimal hash"),
        }
    };
    assert_eq!(
        ch.fetch_rows(&page(tenant, 55, None, 2).results()),
        [result(5602, 2, "second, renormalized")]
    );
    let after = ThreadCursor {
        offset: 20,
        at: "2026-11-01T01:00:00Z".parse().expect("a time"),
        id: event(5502),
    };
    assert_eq!(
        ch.fetch_rows(&page(tenant, 55, Some(after), 2).results()),
        [result(5603, 0, "third")]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_transcripts_tool_blocks_join_their_stored_tool_call_by_native_id() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_threads(&ch, tenant);
    let chain = thread(&ch, tenant, 51);
    let tools = PageTools::new(
        ch.fetch_rows(&tool_call_ids(tenant, session(51))),
        Vec::new(),
    );
    // Each message's blocks, and the normalizer version of the content row they come from; none
    // for a message no content row holds.
    let contents: Vec<Option<(Vec<ContentBlock>, u32)>> = chain
        .into_iter()
        .map(|message| match MessageContent::new(message, &tools) {
            MessageContent::Blocks { blocks, revision } => {
                Some((blocks, revision.normalizer_version))
            }
            MessageContent::Unstored => None,
            withheld @ MessageContent::Withheld { .. } => panic!("{withheld:?} withheld"),
        })
        .collect();
    assert_eq!(
        contents,
        [
            Some((vec![ContentBlock::Text("hi".to_owned())], 0)),
            Some((
                vec![ContentBlock::ToolUse {
                    tool_call_id: Some(event(5105)),
                    name: "Bash".to_owned(),
                    input: "{}".to_owned(),
                }],
                0
            )),
            Some((
                vec![ContentBlock::ToolResult {
                    tool_call_id: Some(event(5105)),
                    content: ToolResultContent::Inline("ok".to_owned()),
                    is_error: false,
                }],
                0
            )),
            None,
            None,
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn session_and_tenant_message_reads_return_the_same_columns() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let columns = |messages: &str| {
        ch.run(
            &format!("SELECT * FROM ({messages}) LIMIT 0 FORMAT TabSeparatedWithNamesAndTypes"),
            &[("tenant_id", tenant.to_string())],
        )
    };
    assert_eq!(
        columns(&scry_query::session_messages_sql("toFixedString('', 16)")),
        columns(&scry_query::messages_sql(
            scry_query::TenantCondition::Bound,
            "true"
        ))
    );
}

#[test]
#[ignore = "needs the services"]
fn a_transcript_reads_each_messages_injected_mark_and_leaves_out_its_otel_prompt_copy() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    for (n, offset, stream, injected) in [
        (5301, "10", "claude-code.transcript", "false"),
        (5302, "20", "claude-code.transcript", "true"),
        (5303, "NULL", "claude-code.otel", "NULL"),
    ] {
        ch.run(
            &format!(
                "INSERT INTO core_message (tenant_id, event_id, ts, stream, session_id, role, \
                 is_injected, source_offset) VALUES \
                 ('{tenant}', {}, '2026-11-01 01:00:00', '{stream}', {}, 'user', {injected}, \
                  {offset})",
                id(n),
                id(53)
            ),
            &[],
        );
    }
    let marks: Vec<_> = thread(&ch, tenant, 53)
        .into_iter()
        .map(|message| (message.id, message.is_injected))
        .collect();
    assert_eq!(
        marks,
        [(event(5301), Some(false)), (event(5302), Some(true))]
    );
    // Looking up just the OTel copy must still see the transcript prompt outside the id set.
    let ids = [event(5303)];
    let read = scry_feature_sessions::TranscriptRead {
        tenant,
        session: session(53),
        ids: &ids,
    };
    assert_eq!(
        ch.fetch_rows(&read.messages()),
        [] as [scry_feature_sessions::MessageRow; 0]
    );

    let other = ch.new_tenant();
    ch.run(
        &format!(
            "INSERT INTO core_message (tenant_id, event_id, ts, stream, session_id, role) \
             VALUES ({{tenant_id:UUID}}, {}, '2026-11-01 01:00:00', 'claude-code.otel', {}, 'user')",
            id(5303),
            id(53),
        ),
        &[("tenant_id", other.to_string())],
    );
    let read = scry_feature_sessions::TranscriptRead {
        tenant: other,
        session: session(53),
        ids: &ids,
    };
    let shown = ch.fetch_rows(&read.messages());
    assert_eq!(shown.iter().map(|row| row.id).collect::<Vec<_>>(), ids);
}

#[test]
#[ignore = "needs the services"]
fn a_withheld_prompt_reads_the_setting_that_would_send_it_and_its_length() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    ch.run(
        &format!(
            "INSERT INTO core_message (tenant_id, event_id, ts, stream, session_id, role, \
             withheld_by, withheld_length) VALUES \
             ('{tenant}', {}, '2026-11-01 01:00:00', 'codex.otel', {}, 'user', \
              'log_user_prompt', 2140)",
            id(5401),
            id(54)
        ),
        &[],
    );
    let contents: Vec<MessageContent> = thread(&ch, tenant, 54)
        .into_iter()
        .map(|message| MessageContent::new(message, &PageTools::default()))
        .collect();
    assert_eq!(
        contents,
        [MessageContent::Withheld {
            harness: HarnessKind::Codex,
            setting: "log_user_prompt".to_owned(),
            length: Some(2140),
        }]
    );
}
