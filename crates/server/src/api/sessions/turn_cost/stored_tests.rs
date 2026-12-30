//! Synthetic stored-row proof; this does not establish capture or processing completeness.

use axum::http::StatusCode;
use scry_query::{
    CALL_LINES_CONSUMER, CALL_LINES_VERSION, Param, ParamValue, SESSION_STEPS_CONSUMER,
    SESSION_STEPS_VERSION, SESSIONS_PARAM_SQL, Statement, call_lines_insert_sql,
    session_steps_insert_sql,
};
use scry_store::test_util::{DedicatedDatabase, random, store_session_batch_on};
use serde_json::{Value, json};
use uuid::Uuid;

use scry_schema::EventId;

use super::*;
use crate::stored_tests::{app_reading, client_on, send};

fn session(n: u32) -> SessionId {
    format!("{n:032x}").parse().expect("a session ID")
}

fn event(n: u32) -> EventId {
    format!("{n:032x}").parse().expect("an event ID")
}

const PRICED_MODEL: &str = "turn-cost-fixture's-priced";
const ZERO_MODEL: &str = "turn-cost-fixture-zero";
const UNPRICED_MODEL: &str = "turn-cost-fixture-no-price";

async fn seed_prices(app: &App, tenant: TenantId) {
    for (model, price) in [(PRICED_MODEL, 1_000_000), (ZERO_MODEL, 0)] {
        for bucket in ["input_uncached", "output"] {
            app.stores.postgres.execute(tenant, &Statement::new(
                "INSERT INTO prices (model, bucket, nano_usd_per_mtok, origin) VALUES ($1, $2, $3, 'seed')",
                vec![Param::new("model", ParamValue::Text(model.to_owned())),
                    Param::new("bucket", ParamValue::Text(bucket.to_owned())),
                    Param::new("price", ParamValue::UInt64(price))],
            )).await.expect("seeds fixture prices");
        }
    }
    app.stores
        .clickhouse
        .reload_price_dictionaries()
        .await
        .expect("reloads fixture prices");
}

#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse binds fixture values"
)]
async fn insert_session_fact(client: &clickhouse::Client, tenant: TenantId, id: u32) {
    client.query("INSERT INTO core_session_fact (tenant_id, session_id, root_session_id, harness, start, end, settled_at, linker_version, generation) \
        VALUES ({fixture_tenant:UUID}, toFixedString(unhex({fixture_session:String}), 16), \
        toFixedString(unhex({fixture_session:String}), 16), 'codex', '2026-11-01 00:00:00', \
        if({fixture_is_root:Bool}, toDateTime64('2026-11-01 00:01:00', 9), NULL), '2026-11-01 00:00:00', 2, 1)")
        .param("fixture_tenant", tenant.to_string()).param("fixture_session", session(id).to_string())
        .param("fixture_is_root", id == 1)
        .execute().await.expect("stores synthetic native boundaries");
}

struct Call<'a> {
    owner: u32,
    id: u32,
    turn: u32,
    billing: &'a str,
    year: u32,
    headline: &'a str,
    output: Option<u64>,
    iterations: &'a [(Option<&'a str>, u64)],
}

#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse binds fixture values"
)]
async fn insert_model_call(client: &clickhouse::Client, tenant: TenantId, call: Call<'_>) {
    let at = format!("{}-11-01 00:00:00", call.year);
    client.query("INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, turn_id, served_model, output, attributes) \
        VALUES ({fixture_tenant:UUID}, toFixedString(unhex({fixture_call:String}), 16), {fixture_at:DateTime64(9)}, \
        'claude-code.transcript', toFixedString(unhex({fixture_owner:String}), 16), \
        toFixedString(unhex({fixture_turn:String}), 16), {fixture_headline:String}, {fixture_call_output:Nullable(UInt64)}, map('fixture.billing', {fixture_billing:String}))")
        .param("fixture_tenant", tenant.to_string()).param("fixture_call", event(call.id).to_string())
        .param("fixture_at", at.as_str()).param("fixture_owner", session(call.owner).to_string())
        .param("fixture_turn", event(call.turn).to_string()).param("fixture_billing", call.billing)
        .param("fixture_headline", call.headline)
        .param("fixture_call_output", call.output)
        .execute().await.expect("stores fixture call metadata");
    for (index, &(model, output)) in call.iterations.iter().enumerate() {
        let index = u32::try_from(index).expect("a fixture index fits");
        insert_iteration(
            client,
            tenant,
            Iteration {
                owner: call.owner,
                id: call.id * 10 + index,
                call: call.id,
                index: index + 1,
                model,
                output,
                year: call.year,
            },
        )
        .await;
    }
}

struct Iteration<'a> {
    owner: u32,
    id: u32,
    call: u32,
    index: u32,
    model: Option<&'a str>,
    output: u64,
    year: u32,
}

#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse binds fixture values"
)]
async fn insert_iteration(client: &clickhouse::Client, tenant: TenantId, row: Iteration<'_>) {
    let at = format!("{}-11-01 00:00:00", row.year);
    client.query("INSERT INTO core_claude_code_llm_call_iteration (tenant_id, event_id, ts, stream, session_id, parent_event_id, iteration, model, output) \
            VALUES ({fixture_tenant:UUID}, toFixedString(unhex({fixture_iteration_id:String}), 16), {fixture_at:DateTime64(9)}, \
            'claude-code.transcript', toFixedString(unhex({fixture_owner:String}), 16), \
            toFixedString(unhex({fixture_call:String}), 16), {fixture_iteration:UInt32}, {fixture_model:Nullable(String)}, {fixture_output:UInt64})")
            .param("fixture_tenant", tenant.to_string()).param("fixture_iteration_id", event(row.id).to_string())
            .param("fixture_at", at.as_str()).param("fixture_owner", session(row.owner).to_string())
            .param("fixture_call", event(row.call).to_string()).param("fixture_iteration", row.index)
            .param("fixture_model", row.model).param("fixture_output", row.output)
            .execute().await.expect("stores fixture iteration metadata");
}

#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse binds fixture values"
)]
async fn delete_iterations(client: &clickhouse::Client, tenant: TenantId, ids: &[u32]) {
    let ids: Vec<_> = ids.iter().map(|&id| event(id).to_string()).collect();
    client.query("DELETE FROM core_claude_code_llm_call_iteration WHERE tenant_id = {fixture_tenant:UUID} \
        AND lower(hex(event_id)) IN {fixture_ids:Array(String)}")
        .param("fixture_tenant", tenant.to_string()).param("fixture_ids", ids)
        .execute().await.expect("removes selected fixture iteration observations");
}

// A stored-line fixture, with existing batch generation/header protocol and bound source values.
async fn store_lines(client: &clickhouse::Client, tenant: TenantId, owner: u32) {
    let sql = format!(
        "INSERT INTO core_llm_call_line (tenant_id, session_id, llm_call_id, line, linker_version, generation, ts, turn_id, \
        stream, harness, call_model, billing_kind, line_count, iteration, line_model, input_uncached, cache_read, cache_write_5m, cache_write_1h, output) \
        SELECT calls.tenant_id, calls.session_id, calls.event_id, iterations.iteration, {{linker_version:UInt32}}, {{generation:UInt64}}, calls.ts, calls.turn_id, \
            calls.stream, 'claude-code', ifNull(calls.served_model, ''), calls.attributes['fixture.billing'], \
            count() OVER (PARTITION BY calls.event_id), iterations.iteration, ifNull(iterations.model, ''), 0, 0, 0, 0, iterations.output \
        FROM core_llm_call AS calls INNER JOIN core_claude_code_llm_call_iteration AS iterations \
            ON iterations.tenant_id = calls.tenant_id AND iterations.session_id = calls.session_id AND iterations.parent_event_id = calls.event_id \
        WHERE calls.tenant_id = {{tenant_id:UUID}} AND calls.session_id IN {SESSIONS_PARAM_SQL}"
    );
    store_session_batch_on(
        client,
        tenant,
        session(owner),
        (CALL_LINES_CONSUMER, CALL_LINES_VERSION),
        &sql,
    )
    .await;
}

struct Tool {
    owner: u32,
    child: u32,
    id: u32,
    turn: u32,
    is_native_launch: bool,
}

#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse binds fixture values"
)]
async fn insert_tool_call(client: &clickhouse::Client, tenant: TenantId, tool: Tool) {
    let stream = if tool.is_native_launch {
        "codex.rollout"
    } else {
        "claude-code.transcript"
    };
    client.query("INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, turn_id, start_time, name) \
        VALUES ({fixture_tenant:UUID}, toFixedString(unhex({fixture_call:String}), 16), '2026-11-01 00:00:00', {fixture_stream:String}, \
        toFixedString(unhex({fixture_owner:String}), 16), toFixedString(unhex({fixture_turn:String}), 16), '2026-11-01 00:00:00', 'agent')")
        .param("fixture_tenant", tenant.to_string()).param("fixture_call", event(tool.id).to_string())
        .param("fixture_stream", stream).param("fixture_owner", session(tool.owner).to_string()).param("fixture_turn", event(tool.turn).to_string())
        .execute().await.expect("stores fixture tool");
    let table = if tool.is_native_launch {
        "core_codex_tool_call_item"
    } else {
        "core_tool_call_end"
    };
    client.query(&format!("INSERT INTO {table} (tenant_id, event_id, ts, stream, session_id, turn_id, end_time, spawned_session_id) \
        VALUES ({{fixture_tenant:UUID}}, toFixedString(unhex({{fixture_call:String}}), 16), '2026-11-01 00:01:00', {{fixture_stream:String}}, \
        toFixedString(unhex({{fixture_owner:String}}), 16), toFixedString(unhex({{fixture_turn:String}}), 16), '2026-11-01 00:01:00', \
        toFixedString(unhex({{fixture_child:String}}), 16))"))
        .param("fixture_tenant", tenant.to_string()).param("fixture_call", event(tool.id).to_string())
        .param("fixture_stream", stream).param("fixture_owner", session(tool.owner).to_string()).param("fixture_turn", event(tool.turn).to_string())
        .param("fixture_child", session(tool.child).to_string()).execute().await.expect("stores retained association metadata");
}

async fn store_steps(client: &clickhouse::Client, tenant: TenantId, owner: u32) {
    store_session_batch_on(
        client,
        tenant,
        session(owner),
        (SESSION_STEPS_CONSUMER, SESSION_STEPS_VERSION),
        &session_steps_insert_sql(SESSIONS_PARAM_SQL),
    )
    .await;
}

fn items(body: &Value) -> &[Value] {
    body["items"].as_array().expect("grouped items")
}

fn sums(body: &Value) -> [u64; 6] {
    let mut sums = [0; 6];
    for group in items(body) {
        for (index, kind) in ["included", "overflow", "metered", "unknown"]
            .iter()
            .enumerate()
        {
            sums[index] += group["cost_estimated_nano_usd"][kind]
                .as_u64()
                .expect("a billing amount");
        }
        sums[4] += group["priced_line_count"]
            .as_u64()
            .expect("actual priced lines");
        sums[5] += group["unpriced_line_count"]
            .as_u64()
            .expect("actual unpriced lines");
    }
    sums
}

async fn read_costs(app: &Arc<App>, owner: u32) -> Value {
    let (status, _, body) = send(
        app,
        "GET",
        &format!("/api/v0/sessions/{}/turn-costs", session(owner)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    body
}

async fn seed_calls(client: &clickhouse::Client, tenant: TenantId) {
    for fixture in [
        Call {
            owner: 1,
            id: 100,
            turn: 10,
            billing: "included",
            year: 2026,
            headline: "headline-not-an-iteration",
            output: None,
            iterations: &[
                (Some(PRICED_MODEL), 10),
                (Some(PRICED_MODEL), 20),
                (Some(UNPRICED_MODEL), 50),
            ],
        },
        Call {
            owner: 2,
            id: 200,
            turn: 21,
            billing: "overflow",
            year: 2027,
            headline: "headline-not-an-iteration",
            output: None,
            iterations: &[(Some(ZERO_MODEL), 50)],
        },
        Call {
            owner: 3,
            id: 300,
            turn: 31,
            billing: "metered",
            year: 2027,
            headline: "headline-not-an-iteration",
            output: None,
            iterations: &[(Some(PRICED_MODEL), 30)],
        },
        Call {
            owner: 4,
            id: 400,
            turn: 41,
            billing: "unknown",
            year: 2027,
            headline: "headline-not-an-iteration",
            output: None,
            iterations: &[(None, 100)],
        },
        Call {
            owner: 5,
            id: 500,
            turn: 51,
            billing: "unknown",
            year: 2027,
            headline: "headline-not-an-iteration",
            output: None,
            iterations: &[(Some(PRICED_MODEL), 40)],
        },
        Call {
            owner: 9,
            id: 900,
            turn: 91,
            billing: "included",
            year: 2027,
            headline: "headline-not-an-iteration",
            output: None,
            iterations: &[(Some(PRICED_MODEL), 999)],
        },
    ] {
        insert_model_call(client, tenant, fixture).await;
    }
    for owner in [1, 2, 3, 4, 5, 9] {
        store_lines(client, tenant, owner).await;
    }
}

#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse binds fixture values"
)]
async fn seed_associations(client: &clickhouse::Client, tenant: TenantId) {
    for fixture in [
        Tool {
            owner: 1,
            child: 2,
            id: 101,
            turn: 11,
            is_native_launch: true,
        },
        Tool {
            owner: 2,
            child: 3,
            id: 201,
            turn: 21,
            is_native_launch: true,
        },
        Tool {
            owner: 1,
            child: 5,
            id: 102,
            turn: 12,
            is_native_launch: false,
        },
        Tool {
            owner: 1,
            child: 6,
            id: 103,
            turn: 13,
            is_native_launch: true,
        },
    ] {
        insert_tool_call(client, tenant, fixture).await;
    }
    for owner in [1, 2] {
        store_steps(client, tenant, owner).await;
    }
    client.query("INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, unit_version, kind, child_event_id, parent_event_id) \
        SELECT {fixture_tenant:UUID}, 'test.delegate', 1, toFixedString(unhex({fixture_child:String}), 16), 1, 0, kind, \
            toFixedString(unhex({fixture_child:String}), 16), parent FROM \
        (SELECT 'batch' AS kind, CAST(NULL, 'Nullable(FixedString(16))') AS parent \
         UNION ALL SELECT 'delegate', toFixedString(unhex({fixture_owner:String}), 16))")
        .param("fixture_tenant", tenant.to_string()).param("fixture_child", session(4).to_string()).param("fixture_owner", session(1).to_string())
        .execute().await.expect("stores turnless delegate discovery");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_route_conserves_late_lifetime_costs_without_borrowing_outside_owner_usage_or_price() {
    let database = DedicatedDatabase::new("turn-cost-route");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    let client = client_on(&database);
    seed_prices(&app, tenant).await;
    for owner in [1, 2, 3, 4, 5, 9] {
        insert_session_fact(&client, tenant, owner).await;
    }
    seed_calls(&client, tenant).await;
    seed_associations(&client, tenant).await;
    let uri = format!("/api/v0/sessions/{}/turn-costs", session(1));
    let (status, _, body) = send(&app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(sums(&body), [30, 0, 30, 40, 5, 2]);
    assert_eq!(items(&body).len(), 6);
    assert!(
        !items(&body)
            .iter()
            .any(|group| group["model"] == "headline-not-an-iteration")
    );
    let nested = items(&body)
        .iter()
        .find(|group| group["cost_estimated_nano_usd"]["metered"] == 30)
        .expect("late nested cost");
    assert_eq!(
        nested["allocation"],
        json!({"kind": "turn", "turn_id": event(11).to_string()})
    );
    assert_eq!(nested["origin"], "descendant");
    let resume = items(&body)
        .iter()
        .find(|group| group["cost_estimated_nano_usd"]["unknown"] == 40)
        .expect("known resume cost stays visible");
    assert_eq!(
        resume["allocation"],
        json!({"kind": "unattributed", "reason": "missing_launch_evidence"})
    );
    let missing = body["coverage"]
        .as_array()
        .expect("coverage")
        .iter()
        .find(|row| row["session_id"] == session(6).to_string())
        .expect("missing discovered child");
    assert!(missing["session_facts_settled_at"].is_null());
    assert!(missing["has_active_replay"].is_null());
    assert_eq!(missing["has_call_batch"], false);
    assert_eq!(missing["has_step_batch"], false);
    let (_, _, child) = send(
        &app,
        "GET",
        &format!("/api/v0/sessions/{}/turn-costs", session(2)),
        None,
    )
    .await;
    assert_eq!(sums(&child), [0, 0, 30, 0, 2, 0]);
    assert_eq!(
        child["coverage"].as_array().expect("child coverage").len(),
        2
    );

    // An outside owner's current launch invalidates attribution, not the selected usage scope.
    insert_tool_call(
        &client,
        tenant,
        Tool {
            owner: 9,
            child: 3,
            id: 901,
            turn: 91,
            is_native_launch: true,
        },
    )
    .await;
    store_steps(&client, tenant, 9).await;
    let (_, _, contested) = send(&app, "GET", &uri, None).await;
    assert_eq!(sums(&contested), [30, 0, 30, 40, 5, 2]);
    let nested = items(&contested)
        .iter()
        .find(|group| group["cost_estimated_nano_usd"]["metered"] == 30)
        .expect("contested cost remains");
    assert_eq!(
        nested["allocation"],
        json!({"kind": "unattributed", "reason": "ambiguous_path"})
    );
    assert!(
        !contested["coverage"]
            .as_array()
            .expect("coverage")
            .iter()
            .any(|row| row["session_id"] == session(9).to_string())
    );
}

// One Workflow call runs many agents and names none, so each agent's stored facts name the call.
#[tokio::test]
#[ignore = "needs the services"]
async fn agents_whose_facts_name_one_call_cost_the_turn_that_made_it() {
    let database = DedicatedDatabase::new("turn-cost-workflow");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    let client = client_on(&database);
    seed_prices(&app, tenant).await;
    insert_session_fact(&client, tenant, 1).await;
    let call = event(11);
    client
        .query(&format!(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, turn_id, start_time, name) \
             VALUES ('{tenant}', unhex('{call}'), '2026-11-01 00:00:00', 'claude-code.transcript', \
             unhex('{}'), unhex('{}'), '2026-11-01 00:00:00', 'Workflow')",
            session(1),
            event(10)
        ))
        .execute()
        .await
        .expect("stores the Workflow call");
    store_steps(&client, tenant, 1).await;
    for agent in [2, 3] {
        client
            .query(&format!(
                "INSERT INTO core_session_fact (tenant_id, session_id, root_session_id, parent_session_id, \
                 spawned_by, harness, start, settled_at, linker_version, generation) \
                 VALUES ('{tenant}', unhex('{}'), unhex('{root}'), unhex('{root}'), unhex('{call}'), \
                 'claude-code', '2026-11-01 00:00:00', '2026-11-01 00:00:00', 2, 1)",
                session(agent),
                root = session(1)
            ))
            .execute()
            .await
            .expect("stores an agent's facts");
        insert_model_call(
            &client,
            tenant,
            Call {
                owner: agent,
                id: agent * 100,
                turn: agent * 10,
                billing: "metered",
                year: 2026,
                headline: PRICED_MODEL,
                output: None,
                iterations: &[(Some(PRICED_MODEL), 30)],
            },
        )
        .await;
        store_lines(&client, tenant, agent).await;
    }

    let body = read_costs(&app, 1).await;
    let [agents] = items(&body) else {
        panic!("one group holds both agents: {body}");
    };
    assert_eq!(agents["origin"], "descendant");
    assert_eq!(
        agents["allocation"],
        json!({"kind": "turn", "turn_id": event(10).to_string()})
    );
    assert_eq!(agents["cost_estimated_nano_usd"]["metered"], 60);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_null_iteration_keeps_its_price_without_borrowing_the_call_model() {
    let database = DedicatedDatabase::new("turn-cost-null-model");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    let client = client_on(&database);
    seed_prices(&app, tenant).await;
    insert_session_fact(&client, tenant, 1).await;
    insert_model_call(
        &client,
        tenant,
        Call {
            owner: 1,
            id: 100,
            turn: 10,
            billing: "unknown",
            year: 2026,
            headline: PRICED_MODEL,
            output: Some(10),
            iterations: &[(None, 10)],
        },
    )
    .await;
    store_session_batch_on(
        &client,
        tenant,
        session(1),
        (CALL_LINES_CONSUMER, CALL_LINES_VERSION),
        &call_lines_insert_sql(SESSIONS_PARAM_SQL),
    )
    .await;
    let (status, _, body) = send(
        &app,
        "GET",
        &format!("/api/v0/sessions/{}/turn-costs", session(1)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(sums(&body), [0, 0, 0, 10, 1, 0]);
    assert_eq!(body["items"].as_array().expect("groups").len(), 1);
    assert!(
        body["items"][0]["model"].is_null(),
        "a stored headline fallback is not the absent iteration model"
    );
    delete_iterations(&client, tenant, &[1000]).await;
    store_session_batch_on(
        &client,
        tenant,
        session(1),
        (CALL_LINES_CONSUMER, CALL_LINES_VERSION),
        &call_lines_insert_sql(SESSIONS_PARAM_SQL),
    )
    .await;
    let non_iteration = read_costs(&app, 1).await;
    assert_eq!(sums(&non_iteration), [0, 0, 0, 10, 1, 0]);
    assert_eq!(
        non_iteration["items"][0]["model"], PRICED_MODEL,
        "own usage without iterations keeps its model"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse binds fixture values"
)]
async fn reverse_cycles_cannot_pull_native_ancestor_or_sibling_costs_into_a_child_page() {
    let database = DedicatedDatabase::new("turn-cost-reverse-cycle");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    let client = client_on(&database);
    seed_prices(&app, tenant).await;
    for owner in [1, 2, 3, 4, 5, 9] {
        insert_session_fact(&client, tenant, owner).await;
    }
    seed_calls(&client, tenant).await;
    seed_associations(&client, tenant).await;
    for (id, parent) in [(2, 1), (3, 2), (4, 1)] {
        client.query("INSERT INTO core_session_fact SELECT * REPLACE \
            (toFixedString(unhex({fixture_root:String}), 16) AS root_session_id, \
             toFixedString(unhex({fixture_parent:String}), 16) AS parent_session_id, 2 AS generation) \
            FROM core_session_fact FINAL WHERE tenant_id = {fixture_tenant:UUID} \
            AND session_id = toFixedString(unhex({fixture_session:String}), 16)")
            .param("fixture_tenant", tenant.to_string()).param("fixture_root", session(1).to_string())
            .param("fixture_parent", session(parent).to_string()).param("fixture_session", session(id).to_string())
            .execute().await.expect("stores native child boundaries");
    }
    insert_tool_call(
        &client,
        tenant,
        Tool {
            owner: 2,
            child: 1,
            id: 202,
            turn: 22,
            is_native_launch: false,
        },
    )
    .await;
    store_steps(&client, tenant, 2).await;
    let child = read_costs(&app, 2).await;
    assert_eq!(sums(&child), [0, 0, 30, 0, 2, 0]);
    assert_eq!(
        child["coverage"].as_array().expect("child coverage").len(),
        2
    );
    assert_eq!(child["coverage"][0]["session_id"], session(2).to_string());
    assert_eq!(child["coverage"][1]["session_id"], session(3).to_string());
}

#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse binds fixture values"
)]
async fn seed_fork_scope(app: &App, client: &clickhouse::Client, tenant: TenantId) {
    seed_prices(app, tenant).await;
    for owner in [1, 2, 3, 5, 6, 7, 8, 9, 10] {
        if owner != 10 {
            insert_session_fact(client, tenant, owner).await;
        }
        insert_model_call(
            client,
            tenant,
            Call {
                owner,
                id: owner * 100,
                turn: owner * 10,
                billing: "metered",
                year: 2026,
                headline: PRICED_MODEL,
                output: None,
                iterations: &[(Some(PRICED_MODEL), u64::from(owner) * 10)],
            },
        )
        .await;
        store_lines(client, tenant, owner).await;
    }
    for (id, root, parent) in [
        (2, 1, 1),
        (3, 1, 1),
        (5, 5, 2),
        (6, 5, 5),
        (8, 7, 7),
        (9, 9, 3),
    ] {
        client.query("INSERT INTO core_session_fact SELECT * REPLACE \
            (toFixedString(unhex({fixture_root:String}), 16) AS root_session_id, \
             toFixedString(unhex({fixture_parent:String}), 16) AS parent_session_id, 2 AS generation) \
            FROM core_session_fact FINAL WHERE tenant_id = {fixture_tenant:UUID} \
            AND session_id = toFixedString(unhex({fixture_session:String}), 16)")
            .param("fixture_tenant", tenant.to_string()).param("fixture_root", session(root).to_string())
            .param("fixture_parent", session(parent).to_string()).param("fixture_session", session(id).to_string())
            .execute().await.expect("stores fork and ancestral boundaries");
    }
    for (index, child) in [1, 2, 3, 7, 9, 10].into_iter().enumerate() {
        insert_tool_call(
            client,
            tenant,
            Tool {
                owner: 5,
                child,
                id: 5000 + u32::try_from(index).expect("a fixture index"),
                turn: 50,
                is_native_launch: false,
            },
        )
        .await;
    }
    insert_tool_call(
        client,
        tenant,
        Tool {
            owner: 2,
            child: 5,
            id: 2001,
            turn: 20,
            is_native_launch: false,
        },
    )
    .await;
    for owner in [2, 5] {
        store_steps(client, tenant, owner).await;
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn fork_scope_resolves_outside_metadata_before_admission_and_excludes_its_money_and_coverage()
{
    let database = DedicatedDatabase::new("turn-cost-fork-boundary");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    let client = client_on(&database);
    seed_fork_scope(&app, &client, tenant).await;
    let first_query = sessions::turn_cost_sessions(tenant, &[session(5)]);
    let first = app
        .stores
        .clickhouse
        .fetch(&first_query)
        .await
        .expect("reads initial fork facts");
    assert_eq!(
        first.iter().map(|row| row.id).collect::<Vec<_>>(),
        [5, 6].map(session)
    );
    let scope = read_scope(&app, tenant, session(5))
        .await
        .expect("reads fork scope");
    assert_eq!(
        *scope.sessions(),
        [5, 6, 7, 8, 10].map(session).into(),
        "outside metadata must be resolved before an ancestor or cousin enters membership"
    );
    let body = read_costs(&app, 5).await;
    assert_eq!(
        sums(&body),
        [0, 0, 360, 0, 5, 0],
        "only the fork, its native child, associated tree and missing-fact usage contribute"
    );
    let coverage: Vec<_> = body["coverage"]
        .as_array()
        .expect("coverage")
        .iter()
        .map(|row| row["session_id"].as_str().expect("a session ID").to_owned())
        .collect();
    assert_eq!(coverage, [5, 6, 7, 8, 10].map(|id| session(id).to_string()));
    assert!(body["coverage"][4]["session_facts_settled_at"].is_null());
}

async fn seed_priced_iterations(app: &App, client: &clickhouse::Client, tenant: TenantId) {
    seed_prices(app, tenant).await;
    insert_session_fact(client, tenant, 1).await;
    insert_model_call(
        client,
        tenant,
        Call {
            owner: 1,
            id: 100,
            turn: 10,
            billing: "unknown",
            year: 2026,
            headline: "headline-not-an-iteration",
            output: None,
            iterations: &[(Some(PRICED_MODEL), 10), (Some(ZERO_MODEL), 5)],
        },
    )
    .await;
    store_session_batch_on(
        client,
        tenant,
        session(1),
        (CALL_LINES_CONSUMER, CALL_LINES_VERSION),
        &call_lines_insert_sql(SESSIONS_PARAM_SQL),
    )
    .await;
}

#[tokio::test]
#[ignore = "needs the services"]
async fn canonical_iteration_identity_keeps_distinct_zero_models_without_cross_scope_or_duplicates()
{
    let database = DedicatedDatabase::new("turn-cost-model-identity");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let other = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    let client = client_on(&database);
    seed_priced_iterations(&app, &client, tenant).await;
    let before = read_costs(&app, 1).await;
    assert_eq!(sums(&before), [0, 0, 0, 10, 2, 0]);
    assert_eq!(
        items(&before).len(),
        2,
        "valid distinct models remain separate, including known zero"
    );
    for (index, (scope, owner, call, number)) in [
        (other, 1, 100, 1),
        (tenant, 8, 100, 1),
        (tenant, 1, 900, 1),
        (tenant, 1, 100, 9),
    ]
    .into_iter()
    .enumerate()
    {
        insert_iteration(
            &client,
            scope,
            Iteration {
                owner,
                id: 9000 + u32::try_from(index).expect("a fixture index"),
                call,
                index: number,
                model: Some(ZERO_MODEL),
                output: 0,
                year: 2026,
            },
        )
        .await;
    }
    assert_eq!(
        read_costs(&app, 1).await,
        before,
        "tenant/session/call/index are all required"
    );
    insert_iteration(
        &client,
        tenant,
        Iteration {
            owner: 1,
            id: 9998,
            call: 100,
            index: 1,
            model: Some(PRICED_MODEL),
            output: 0,
            year: 2026,
        },
    )
    .await;
    assert_eq!(
        read_costs(&app, 1).await,
        before,
        "duplicate model observations never multiply usage"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse binds fixture values"
)]
async fn missing_conflicting_and_mismatched_models_preserve_prices_until_a_newest_empty_batch() {
    let database = DedicatedDatabase::new("turn-cost-model-unknown");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    let client = client_on(&database);
    seed_priced_iterations(&app, &client, tenant).await;
    for (id, model) in [(9997, None), (9999, Some(ZERO_MODEL))] {
        insert_iteration(
            &client,
            tenant,
            Iteration {
                owner: 1,
                id,
                call: 100,
                index: 1,
                model,
                output: 0,
                year: 2026,
            },
        )
        .await;
    }
    let conflict = read_costs(&app, 1).await;
    assert_eq!(sums(&conflict), [0, 0, 0, 10, 2, 0]);
    let unknown = items(&conflict)
        .iter()
        .find(|group| group["model"].is_null())
        .expect("conflicting model is unknown");
    assert_eq!(unknown["cost_estimated_nano_usd"]["unknown"], 10);
    assert_eq!(unknown["priced_line_count"], 1);
    delete_iterations(&client, tenant, &[1000, 9997]).await;
    assert_eq!(
        read_costs(&app, 1).await,
        conflict,
        "a different canonical model cannot relabel or reprice stored usage"
    );
    delete_iterations(&client, tenant, &[9999]).await;
    assert_eq!(
        read_costs(&app, 1).await,
        conflict,
        "missing canonical evidence preserves the subtotal as unknown model"
    );
    client
        .query("DELETE FROM core_llm_call WHERE tenant_id = {fixture_tenant:UUID}")
        .param("fixture_tenant", tenant.to_string())
        .execute()
        .await
        .expect("removes the fixture call");
    store_session_batch_on(
        &client,
        tenant,
        session(1),
        (CALL_LINES_CONSUMER, CALL_LINES_VERSION),
        &call_lines_insert_sql(SESSIONS_PARAM_SQL),
    )
    .await;
    let empty = read_costs(&app, 1).await;
    assert!(
        items(&empty).is_empty(),
        "a newest empty header hides all old priced lines"
    );
    assert_eq!(empty["coverage"][0]["has_call_batch"], true);
}

#[tokio::test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse binds fixture values"
)]
async fn absent_purged_and_foreign_fact_rows_cannot_authorize_a_turn_cost_read() {
    let database = DedicatedDatabase::new("turn-cost-visibility");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let foreign = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    let client = client_on(&database);
    insert_session_fact(&client, tenant, 1).await;
    insert_session_fact(&client, foreign, 8).await;
    let (status, _, own) = send(
        &app,
        "GET",
        &format!("/api/v0/sessions/{}/turn-costs", session(1)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        own["items"],
        serde_json::json!([]),
        "missing stored lines do not manufacture zero cost"
    );
    assert_eq!(
        own["coverage"][0]["session_facts_settled_at"], "2026-11-01T00:00:00Z",
        "GET does not settle the stored fact clock"
    );
    assert_eq!(own["coverage"][0]["has_call_batch"], false);
    assert_eq!(own["coverage"][0]["has_step_batch"], false);
    client
        .query(
            "INSERT INTO core_session_fact SELECT * REPLACE (true AS is_deleted, 2 AS generation) \
        FROM core_session_fact FINAL WHERE tenant_id = {fixture_tenant:UUID} \
        AND session_id = toFixedString(unhex({fixture_session:String}), 16)",
        )
        .param("fixture_tenant", tenant.to_string())
        .param("fixture_session", session(1).to_string())
        .execute()
        .await
        .expect("stores a purged fact tombstone");
    assert_eq!(
        send(
            &app,
            "GET",
            &format!("/api/v0/sessions/{}/turn-costs", session(1)),
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        send(
            &app,
            "GET",
            &format!("/api/v0/sessions/{}/turn-costs", session(8)),
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        send(
            &app,
            "GET",
            &format!("/api/v0/sessions/{}/turn-costs", session(7)),
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        send(&app, "GET", "/api/v0/sessions/not-an-id/turn-costs", None)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
}
