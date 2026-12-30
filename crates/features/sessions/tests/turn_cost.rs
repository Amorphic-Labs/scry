//! Whole-lifetime turn-cost readers against synthetic migrated stores.

use scry_feature_sessions::{
    AssociationEvidence, ChildAssociation, EdgeSessions, TurnAllocation, UnattributedReason,
    launch_turns, session_facts_insert_sql, turn_cost_associations, turn_cost_coverage,
    turn_cost_edge_sessions, turn_cost_launches, turn_cost_sessions,
};
use scry_query::{
    SESSION_STEPS_CONSUMER, SESSION_STEPS_VERSION, SESSIONS_PARAM_SQL, session_steps_insert_sql,
    sessions_param,
};
use scry_schema::{
    CLAUDE_CODE_WORKFLOW_RUN_ID_ATTRIBUTE, EventId, SESSION_FACTS_VERSION, SessionId, TenantId,
};
use scry_store::test_util::HttpClickHouse;

fn session(n: u32) -> SessionId {
    format!("{n:032x}").parse().expect("a session ID")
}

fn event(n: u32) -> EventId {
    format!("{n:032x}").parse().expect("an event ID")
}

#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse binds fixture scalar values"
)]
fn insert_tool_call(
    ch: &HttpClickHouse,
    tenant: TenantId,
    owner: u32,
    child: u32,
    call: u32,
    turn: u32,
    stream: &str,
) {
    let params = [
        ("fixture_tenant", tenant.to_string()),
        ("fixture_owner", session(owner).to_string()),
        ("fixture_child", session(child).to_string()),
        ("fixture_call", event(call).to_string()),
        ("fixture_turn", event(turn).to_string()),
        ("fixture_stream", stream.to_owned()),
    ];
    ch.run("INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, turn_id, start_time, name, status) \
        VALUES ({fixture_tenant:UUID}, toFixedString(unhex({fixture_call:String}), 16), \
        '2026-11-01 01:00:00', {fixture_stream:String}, toFixedString(unhex({fixture_owner:String}), 16), \
        toFixedString(unhex({fixture_turn:String}), 16), '2026-11-01 01:00:00', 'agent', 'unknown')", &params);
    let table = if stream == "codex.rollout" {
        "core_codex_tool_call_item"
    } else {
        "core_tool_call_end"
    };
    ch.run(&format!("INSERT INTO {table} (tenant_id, event_id, ts, stream, session_id, turn_id, end_time, spawned_session_id) \
        VALUES ({{fixture_tenant:UUID}}, toFixedString(unhex({{fixture_call:String}}), 16), \
        '2026-11-01 01:01:00', {{fixture_stream:String}}, toFixedString(unhex({{fixture_owner:String}}), 16), \
        toFixedString(unhex({{fixture_turn:String}}), 16), '2026-11-01 01:01:00', \
        toFixedString(unhex({{fixture_child:String}}), 16))"), &params);
}

/// The edges touching `sessions`, as the route reads them: the sessions whose rows can hold one,
/// then those sessions' edges.
fn associations(
    ch: &HttpClickHouse,
    tenant: TenantId,
    sessions: &[SessionId],
) -> Vec<ChildAssociation> {
    let found = ch.fetch_rows(&turn_cost_edge_sessions(tenant, sessions));
    ch.fetch_rows(&turn_cost_associations(
        tenant,
        &EdgeSessions::new(sessions, &found),
    ))
}

fn store_steps(ch: &HttpClickHouse, tenant: TenantId, owner: u32) {
    ch.store_session_batch(
        tenant,
        session(owner),
        (SESSION_STEPS_CONSUMER, SESSION_STEPS_VERSION),
        &session_steps_insert_sql(SESSIONS_PARAM_SQL),
        &[],
    );
}

#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse binds fixture scalar values"
)]
fn retained_native_launch_identity_is_scoped_to_actual_owner_and_newest_headers() {
    let ch = HttpClickHouse::connect();
    let tenant = ch.new_tenant();
    let other = ch.new_tenant();
    insert_tool_call(&ch, tenant, 1, 2, 11, 101, "codex.rollout");
    insert_tool_call(&ch, other, 9, 2, 11, 901, "codex.rollout");
    store_steps(&ch, tenant, 1);
    store_steps(&ch, other, 9);
    let edges = associations(&ch, tenant, &[session(2)]);
    assert_eq!(edges.len(), 1);
    assert_eq!((edges[0].owner, edges[0].child), (session(1), session(2)));
    assert_eq!(
        edges[0].evidence,
        AssociationEvidence::Launch {
            tool_call_id: event(11),
            turn_id: Some(event(101))
        }
    );

    // Another actual owner competes, but its usage cannot join the selected cost scope.
    insert_tool_call(&ch, tenant, 4, 2, 41, 401, "codex.rollout");
    store_steps(&ch, tenant, 4);
    let edges = associations(&ch, tenant, &[session(2)]);
    assert_eq!(edges.len(), 2);
    assert_eq!(
        launch_turns(session(1), &[session(2)], &edges),
        [(
            session(2),
            TurnAllocation::Unattributed(UnattributedReason::AmbiguousPath)
        )]
        .into()
    );

    ch.run("DELETE FROM core_tool_call WHERE tenant_id = {fixture_tenant:UUID} AND session_id = toFixedString(unhex({fixture_owner:String}), 16)", &[("fixture_tenant", tenant.to_string()), ("fixture_owner", session(1).to_string())]);
    store_steps(&ch, tenant, 1);
    assert!(
        associations(&ch, tenant, &[session(1)]).is_empty(),
        "a newest empty header hides old associations before filtering"
    );
    let coverage = ch.fetch_rows(&turn_cost_coverage(tenant, &[session(1), session(8)]));
    assert_eq!(coverage.len(), 2);
    assert!(coverage[0].has_step_batch);
    assert!(!coverage[0].has_call_batch);
    assert_eq!(coverage[0].settled_at, None);
    assert_eq!(coverage[0].harness, None);
    assert!(!coverage[1].has_step_batch);
}

#[test]
#[ignore = "needs the services"]
fn a_unique_resume_association_does_not_prove_launch_and_later_resume_is_not_earliest_launch() {
    let ch = HttpClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_tool_call(&ch, tenant, 1, 2, 11, 101, "claude-code.transcript");
    store_steps(&ch, tenant, 1);
    let edges = associations(&ch, tenant, &[session(1)]);
    assert_eq!(edges.len(), 1);
    assert_eq!(
        edges[0].evidence,
        AssociationEvidence::Association {
            tool_call_id: event(11)
        }
    );
    assert_eq!(
        launch_turns(session(1), &[session(2)], &edges)[&session(2)],
        TurnAllocation::Unattributed(UnattributedReason::MissingLaunchEvidence)
    );

    insert_tool_call(&ch, tenant, 1, 2, 12, 102, "claude-code.transcript");
    store_steps(&ch, tenant, 1);
    let edges = associations(&ch, tenant, &[session(1)]);
    assert_eq!(edges.len(), 2);
    assert_eq!(
        launch_turns(session(1), &[session(2)], &edges)[&session(2)],
        TurnAllocation::Unattributed(UnattributedReason::AmbiguousPath)
    );
}

/// The launches the stored facts of the trees around `sessions` name, as the route reads them.
fn launches(
    ch: &HttpClickHouse,
    tenant: TenantId,
    sessions: &[SessionId],
) -> Vec<ChildAssociation> {
    let members = ch.fetch_rows(&turn_cost_sessions(tenant, sessions));
    ch.fetch_rows(&turn_cost_launches(tenant, &members))
}

/// Inserts a Claude Code Workflow call of `owner` in `turn`, whose end names `run`.
fn insert_workflow_call(
    ch: &HttpClickHouse,
    tenant: TenantId,
    owner: u32,
    call: u32,
    turn: u32,
    run: &str,
) {
    let (owner, call, turn) = (session(owner), event(call), event(turn));
    ch.run(
        &format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, turn_id, start_time, name, status) \
             VALUES ('{tenant}', unhex('{call}'), '2026-11-01 01:00:00', 'claude-code.transcript', \
             unhex('{owner}'), unhex('{turn}'), '2026-11-01 01:00:00', 'Workflow', 'unknown')"
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, turn_id, end_time, attributes) \
             VALUES ('{tenant}', unhex('{call}'), '2026-11-01 01:00:01', 'claude-code.transcript', \
             unhex('{owner}'), unhex('{turn}'), '2026-11-01 01:00:01', \
             {{'{CLAUDE_CODE_WORKFLOW_RUN_ID_ATTRIBUTE}': '{run}'}})"
        ),
        &[],
    );
}

/// Inserts the session of `agent`, which Workflow run `run` of `parent` ran.
fn insert_workflow_agent(
    ch: &HttpClickHouse,
    tenant: TenantId,
    agent: u32,
    parent: u32,
    run: &str,
) {
    let (id, parent) = (session(agent), session(parent));
    ch.run(
        &format!(
            "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness, relation, parent_session_id, root_session_id, attributes) \
             VALUES ('{tenant}', unhex('{id}'), '2026-11-01 01:00:02', 'claude-code.transcript', 'claude-code', \
             'subagent', unhex('{parent}'), unhex('{parent}'), {{'{CLAUDE_CODE_WORKFLOW_RUN_ID_ATTRIBUTE}': '{run}'}})"
        ),
        &[],
    );
}

// A Workflow call returns the run it started and none of its agents, which name the run alone, so
// the run id within the parent session is what ties each agent to the call.
#[test]
#[ignore = "needs the services"]
fn a_workflow_call_launches_every_agent_of_the_run_it_alone_names_in_its_session() {
    let ch = HttpClickHouse::connect();
    let tenant = ch.new_tenant();
    insert_workflow_call(&ch, tenant, 1, 11, 101, "wf_1");
    // Two calls name this run, so neither is known to have started its agents.
    insert_workflow_call(&ch, tenant, 1, 12, 102, "wf_2");
    insert_workflow_call(&ch, tenant, 1, 13, 103, "wf_2");
    // Another session's call names the same run as the first.
    insert_workflow_call(&ch, tenant, 9, 91, 901, "wf_1");
    store_steps(&ch, tenant, 1);
    store_steps(&ch, tenant, 9);
    for (agent, parent, run) in [
        (2, 1, "wf_1"),
        (3, 1, "wf_1"),
        (4, 1, "wf_2"),
        (5, 1, "wf_3"),
        (6, 9, "wf_1"),
    ] {
        insert_workflow_agent(&ch, tenant, agent, parent, run);
    }
    // One statement stores them all, as the startup's bulk store does, so each run is told apart by
    // its session too.
    ch.run(
        &session_facts_insert_sql(SESSIONS_PARAM_SQL),
        &[
            ("tenant_id", tenant.to_string()),
            ("sessions", sessions_param(&[2, 3, 4, 5, 6].map(session))),
            ("linker_version", SESSION_FACTS_VERSION.to_string()),
            ("generation", "1".to_owned()),
        ],
    );

    let launch = |owner, child, call, turn| ChildAssociation {
        owner: session(owner),
        child: session(child),
        evidence: AssociationEvidence::Launch {
            tool_call_id: event(call),
            turn_id: Some(event(turn)),
        },
    };
    let edges = launches(&ch, tenant, &[session(1)]);
    assert_eq!(edges, [launch(1, 2, 11, 101), launch(1, 3, 11, 101)]);
    assert_eq!(
        launches(&ch, tenant, &[session(3), session(6)]),
        [
            launch(1, 2, 11, 101),
            launch(1, 3, 11, 101),
            launch(9, 6, 91, 901)
        ]
    );

    let unlinked = TurnAllocation::Unattributed(UnattributedReason::MissingLaunchEvidence);
    assert_eq!(
        launch_turns(session(1), &[2, 3, 4, 5].map(session), &edges),
        [
            (session(2), TurnAllocation::Turn(event(101))),
            (session(3), TurnAllocation::Turn(event(101))),
            (session(4), unlinked),
            (session(5), unlinked),
        ]
        .into()
    );
}

#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse binds fixture scalar values"
)]
fn delegate(
    ch: &HttpClickHouse,
    tenant: TenantId,
    child: u32,
    owner: Option<u32>,
    generation: u64,
) {
    ch.run("INSERT INTO core_link (tenant_id, linker, linker_version, unit, unit_version, generation, kind, child_event_id, parent_event_id) \
        SELECT {fixture_tenant:UUID}, 'test.delegate', 1, toFixedString(unhex({fixture_child:String}), 16), \
            0, {fixture_generation:UInt64}, kind, toFixedString(unhex({fixture_child:String}), 16), parent \
        FROM (SELECT 'batch' AS kind, CAST(NULL, 'Nullable(FixedString(16))') AS parent \
            UNION ALL SELECT 'delegate', toFixedString(unhex({fixture_owner:String}), 16) WHERE {fixture_has_owner:Bool})",
        &[("fixture_tenant", tenant.to_string()), ("fixture_child", session(child).to_string()),
          ("fixture_owner", session(owner.unwrap_or_default()).to_string()),
          ("fixture_generation", generation.to_string()), ("fixture_has_owner", owner.is_some().to_string())]);
}

#[test]
#[ignore = "needs the services"]
fn turnless_delegate_discovery_keeps_only_the_latest_link_batch_in_both_directions() {
    let ch = HttpClickHouse::connect();
    let tenant = ch.new_tenant();
    delegate(&ch, tenant, 2, Some(1), 1);
    let forward = associations(&ch, tenant, &[session(1)]);
    assert_eq!(forward.len(), 1);
    assert_eq!(forward[0].evidence, AssociationEvidence::Delegate);
    assert_eq!(associations(&ch, tenant, &[session(2)]), forward);
    assert_eq!(
        launch_turns(session(1), &[session(2)], &forward)[&session(2)],
        TurnAllocation::Unattributed(UnattributedReason::MissingTurn)
    );
    delegate(&ch, tenant, 2, None, 2);
    assert_eq!(associations(&ch, tenant, &[session(1), session(2)]), []);
}
