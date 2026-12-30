use super::*;
use scry_feature_sessions::{
    TOOL_CONTENT_MAX_BYTES, ToolContentRow, tool_call_parent, tool_content,
};

/// The content of `tenant`'s call `call` in `session`, as the route reads it: the call's one
/// current parent, then the content of the call and that parent.
fn content(
    ch: &ClickHouse,
    tenant: TenantId,
    session: SessionId,
    call: EventId,
) -> Vec<ToolContentRow> {
    let parent = ch
        .fetch_rows(&tool_call_parent(tenant, session, call))
        .into_iter()
        .find_map(|row| row.id);
    ch.fetch_rows(&tool_content(tenant, session, call, parent))
}

/// Synthetic stored input and result rows are selected by call, session and version, not proximity.
#[test]
#[ignore = "needs the services"]
fn exact_tool_content_is_masked_bounded_and_session_local() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_session(
        &ch,
        tenant,
        100,
        "2026-11-01 01:00:00",
        "codex.rollout",
        None,
        None,
    );
    ch.run(&format!(
        "INSERT INTO core_tool_call (tenant_id,event_id,session_id,ts,start_time,stream,name,kind,category) VALUES \
         ('{tenant}',{call},{session},'2026-11-01 01:00:00','2026-11-01 01:00:00','codex.rollout','exec_command','builtin','shell'), \
         ('{tenant}',{parent},{session},'2026-11-01 01:00:00','2026-11-01 01:00:00','codex.rollout','exec','builtin','other')",
        call=id(101), parent=id(102), session=id(100)), &[]);
    ch.run(&format!(
        "INSERT INTO core_content_tool_io (tenant_id,event_id,session_id,ts,stream,normalizer_version,arguments,secrets) VALUES \
         ('{tenant}',{call},{session},'2026-11-01 01:00:00','codex.rollout',1,'old',[]), \
         ('{tenant}',{call},{session},'2026-11-01 01:00:00','codex.rollout',2,'[secret:test:0]',['synthetic-value']), \
         ('{tenant}',{parent},{session},'2026-11-01 01:00:00','codex.rollout',2,'parent code',[])",
        call=id(101), parent=id(102), session=id(100)), &[]);
    ch.run(&format!(
        "INSERT INTO core_content_tool_results (tenant_id,event_id,session_id,ts,stream,result) VALUES \
         ('{tenant}',{call},{session},'2026-11-01 01:00:00','codex.rollout',concat(repeat('x',intDiv({bytes},2)),repeat('x',{bytes}-intDiv({bytes},2))))",
        call=id(101), session=id(100), bytes=TOOL_CONTENT_MAX_BYTES+1), &[]);
    let rows = content(&ch, tenant, session(100), message(101));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].input.as_deref(), Some("[secret:test:0]"));
    assert_eq!(rows[0].input_version, Some(2));
    assert_eq!(rows[0].result, None);
    assert_eq!(rows[0].result_bytes, Some(TOOL_CONTENT_MAX_BYTES + 1));
    assert!(content(&ch, tenant, session(200), message(101)).is_empty());
    assert!(content(&ch, ch.new_tenant(), session(100), message(101)).is_empty());

    insert_links(
        &ch,
        tenant,
        "test.tool_context",
        100,
        &[("parent_tool_call", 101, 102)],
    );
    let rows = content(&ch, tenant, session(100), message(101));
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows.iter()
            .find(|row| row.call_id == message(102))
            .expect("exact parent")
            .input
            .as_deref(),
        Some("parent code")
    );
    // A conflicting current linker edge must remove parent context, rather than pick one.
    insert_links(
        &ch,
        tenant,
        "test.conflicting_context",
        100,
        &[("parent_tool_call", 101, 103)],
    );
    assert_eq!(content(&ch, tenant, session(100), message(101)).len(), 1);
}

/// A turn's linker writes a call's parent link in the call's turn, and only that turn's links
/// are read beside the session's.
#[test]
#[ignore = "needs the services"]
fn a_parent_linked_in_the_calls_own_turn_gives_its_context() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_session(
        &ch,
        tenant,
        100,
        "2026-11-01 01:00:00",
        "codex.rollout",
        None,
        None,
    );
    ch.run(&format!(
        "INSERT INTO core_tool_call (tenant_id,event_id,session_id,turn_id,ts,start_time,stream,name,kind,category) VALUES \
         ('{tenant}',{call},{session},{turn},'2026-11-01 01:00:00','2026-11-01 01:00:00','codex.rollout','exec_command','builtin','shell'), \
         ('{tenant}',{parent},{session},{turn},'2026-11-01 01:00:00','2026-11-01 01:00:00','codex.rollout','exec','builtin','other')",
        call=id(101), parent=id(102), session=id(100), turn=id(105)), &[]);
    insert_links(
        &ch,
        tenant,
        "test.turn_context",
        105,
        &[("parent_tool_call", 101, 102)],
    );
    // Another turn's link to another parent is not the call's.
    insert_links(
        &ch,
        tenant,
        "test.other_turn",
        106,
        &[("parent_tool_call", 101, 103)],
    );
    let calls: Vec<EventId> = content(&ch, tenant, session(100), message(101))
        .into_iter()
        .map(|row| row.call_id)
        .collect();
    assert_eq!(calls, [message(101), message(102)]);
}

#[test]
#[ignore = "needs the services"]
fn an_inner_exec_keeps_stages_without_inventing_arguments() {
    let ch = ClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_session(
        &ch,
        tenant,
        100,
        "2026-11-01 01:00:00",
        "codex.rollout",
        None,
        None,
    );
    ch.run(&format!(
        "INSERT INTO core_tool_call (tenant_id,event_id,session_id,ts,start_time,stream,name,kind,category) VALUES \
         ('{tenant}',{call},{session},'2026-11-01 01:00:00','2026-11-01 01:00:00','codex.rollout','exec_command','builtin','shell')",
        call=id(101),session=id(100)), &[]);
    ch.run(&format!(
        "INSERT INTO core_tool_call_shell (tenant_id,event_id,session_id,ts,stream,parse_status,stages) VALUES \
         ('{tenant}',{call},{session},'2026-11-01 01:00:00','codex.rollout','clean', [('git','status'),(NULL,NULL)])",
        call=id(101),session=id(100)), &[]);
    let rows = content(&ch, tenant, session(100), message(101));
    assert_eq!(rows.len(), 1);
    assert!(rows[0].input.is_none() && rows[0].input_bytes.is_none());
    assert_eq!(
        rows[0].stages,
        vec![
            scry_feature_sessions::ToolContentStageRow {
                program: Some("git".to_owned()),
                subcommand: Some("status".to_owned()),
            },
            scry_feature_sessions::ToolContentStageRow {
                program: None,
                subcommand: None
            }
        ]
    );
}
