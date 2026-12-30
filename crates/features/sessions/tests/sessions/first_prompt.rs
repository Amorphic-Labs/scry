//! The first prompt a person typed into each of a page's untitled sessions, read from the content
//! tables.

use scry_feature_sessions::first_prompts;
use scry_store::test_util::assert_reads_are_keyed;

use super::*;

const TYPED: &str = "'user', false, NULL";
const INJECTED: &str = "'user', true, NULL";

/// Inserts message `n` of `session` at `time` from `stream`, its role, whether its harness wrote
/// it and whether it's of a side chain the SQL values `facts`, holding `text` when it has any.
fn insert_prompt(
    ch: &ClickHouse,
    tenant: TenantId,
    (session, n): (u32, u32),
    time: &str,
    stream: &str,
    facts: &str,
    text: Option<&str>,
) {
    let row = format!(
        "'{tenant}', {}, '2026-11-01 {time}', '{stream}', {}",
        id(n),
        id(session)
    );
    ch.run(
        &format!(
            "INSERT INTO core_message (tenant_id, event_id, ts, stream, session_id, role, \
             is_injected, claude_code_is_sidechain) VALUES ({row}, {facts})"
        ),
        &[],
    );
    if let Some(text) = text {
        insert_text(ch, &row, 1, text);
    }
}

/// Inserts a content row of the message `row` starts, by normalizer `version`.
fn insert_text(ch: &ClickHouse, row: &str, version: u32, text: &str) {
    ch.run(
        &format!(
            "INSERT INTO core_content_messages (tenant_id, event_id, ts, stream, session_id, \
             normalizer_version, blocks, text) VALUES ({row}, {version}, '[]', {{text:String}})"
        ),
        // A parameter's text is read escaped, as a TSV field is.
        &[("text", text.replace('\n', "\\n"))],
    );
}

/// Each of `tenant`'s `sessions` with a first prompt, by the number it stands for, with its line.
fn lines(ch: &ClickHouse, tenant: TenantId, sessions: &[u32]) -> Vec<(SessionId, Option<String>)> {
    let ids: Vec<SessionId> = sessions.iter().map(|&n| session(n)).collect();
    ch.reading(tenant)
        .fetch_rows(&first_prompts(tenant, &ids))
        .into_iter()
        .map(|prompt| (prompt.session_id, prompt.line()))
        .collect()
}

#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::too_many_lines,
    reason = "one table of sessions, each with the messages its line comes from"
)]
fn an_untitled_sessions_line_is_the_first_a_person_typed() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let (rollout, transcript, otel) = ("codex.rollout", "claude-code.transcript", "codex.otel");
    let agent_side = "'user', false, true";
    let selected = format!(
        "<ide_opened_file>The user opened the file /work/a.rs in the IDE.</ide_opened_file>\n\
         <ide_selection>The user selected the lines 1 to 90 from /work/a.rs:\n{}</ide_selection>\n\
         Fix the parser",
        "let row = 1;\n".repeat(200)
    );
    // Each session's messages as (time, stream, facts, text), and the line that names it.
    let cases = [
        // What the harness puts in first is skipped, and a later prompt isn't the first.
        (
            71,
            vec![
                (
                    "01:00:00",
                    rollout,
                    INJECTED,
                    Some("# AGENTS.md instructions"),
                ),
                ("01:00:01", rollout, INJECTED, Some("<environment_context>")),
                (
                    "01:00:02",
                    rollout,
                    TYPED,
                    Some("Fix the parser\nIt drops rows"),
                ),
                (
                    "01:00:03",
                    rollout,
                    "'assistant', NULL, NULL",
                    Some("On it"),
                ),
                ("01:10:00", rollout, TYPED, Some("Now push")),
            ],
            Some("Fix the parser"),
        ),
        // Only the harness, the model, a side chain or an unmarked record spoke.
        (
            72,
            vec![
                ("01:00:00", transcript, INJECTED, Some("Caveat")),
                (
                    "01:00:01",
                    transcript,
                    "'user', NULL, NULL",
                    Some("Unmarked"),
                ),
                ("01:00:02", transcript, agent_side, Some("Look around")),
            ],
            None,
        ),
        // The rollout's copy of a prompt hides the OTel one, which came first.
        (
            73,
            vec![
                ("01:00:00", otel, TYPED, Some("The OTel copy")),
                ("01:00:01", rollout, TYPED, Some("The rollout's")),
            ],
            Some("The rollout's"),
        ),
        (
            74,
            vec![("01:00:00", otel, TYPED, Some("Only OTel"))],
            Some("Only OTel"),
        ),
        // A withheld first prompt leaves nothing to read, and the second isn't the first.
        (
            75,
            vec![
                ("01:00:00", otel, TYPED, None),
                ("01:10:00", otel, TYPED, Some("Go on")),
            ],
            None,
        ),
        // A Codex editor extension's context comes before the person's own words.
        (
            76,
            vec![(
                "01:00:00",
                rollout,
                TYPED,
                Some(
                    "# Context from my IDE setup:\n\n## Open tabs:\n- a.rs\n\n\
                     ## My request for Codex:\nRename the crate\n",
                ),
            )],
            Some("Rename the crate"),
        ),
        // A secret's placeholder is what the content table holds.
        (
            77,
            vec![(
                "01:00:00",
                rollout,
                TYPED,
                Some("Use [secret:github-pat:0] to push"),
            )],
            Some("Use [secret:github-pat:0] to push"),
        ),
        // A Claude Code editor extension's comes first too, and can outrun what the read keeps.
        (
            79,
            vec![("01:00:00", transcript, TYPED, Some(&selected))],
            Some("Fix the parser"),
        ),
    ];
    let mut n = 7000;
    for (session, messages, _) in &cases {
        for &(time, stream, facts, text) in messages {
            n += 1;
            insert_prompt(&ch, tenant, (*session, n), time, stream, facts, text);
        }
    }
    // Another tenant's session of the same id, and a session the page doesn't list.
    let other = ch.new_tenant();
    insert_prompt(
        &ch,
        other,
        (72, 7900),
        "01:00:00",
        rollout,
        TYPED,
        Some("Not yours"),
    );
    insert_prompt(
        &ch,
        tenant,
        (78, 7901),
        "01:00:00",
        rollout,
        TYPED,
        Some("Not asked for"),
    );

    let expected: Vec<_> = cases
        .iter()
        .filter_map(|(n, _, line)| line.map(|line| (session(*n), Some(line.to_owned()))))
        .collect();
    let asked = cases.map(|(n, ..)| n);
    assert_eq!(lines(&ch, tenant, &asked), expected);
}

#[test]
#[ignore = "needs the services"]
fn a_subagents_prompt_names_no_session_since_its_parents_model_wrote_it() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let stream = "codex.rollout";
    for (n, relation) in [(81, "NULL"), (82, "'subagent'")] {
        ch.run(
            &format!(
                "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness, relation) \
                 VALUES ('{tenant}', {}, '2026-11-01 01:00:00', '{stream}', 'codex', {relation})",
                id(n)
            ),
            &[],
        );
        insert_prompt(
            &ch,
            tenant,
            (n, n * 100),
            "01:00:00",
            stream,
            TYPED,
            Some("Do it"),
        );
    }
    store_sessions(&ch, tenant, 400);
    assert_eq!(
        lines(&ch, tenant, &[81, 82]),
        [(session(81), Some("Do it".to_owned()))]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_replayed_prompt_reads_its_newest_content_and_the_read_keeps_to_its_sessions() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    let (n, event, stream) = (91, 9100, "codex.rollout");
    insert_prompt(
        &ch,
        tenant,
        (n, event),
        "01:00:00",
        stream,
        TYPED,
        Some("Push with hunter2"),
    );
    let row = format!(
        "'{tenant}', {}, '2026-11-01 01:00:00', '{stream}', {}",
        id(event),
        id(n)
    );
    insert_text(&ch, &row, 2, "Push with [secret:password:0]");
    assert_eq!(
        lines(&ch, tenant, &[n]),
        [(session(n), Some("Push with [secret:password:0]".to_owned()))]
    );
    // The message text is found by its whole key, `(session_id, event_id) in …` in the plan.
    assert_reads_are_keyed(
        &ch,
        tenant,
        &first_prompts(tenant, &[session(n)]),
        &[("core_content_messages", "session_id, event_id)", 0)],
    );
}
