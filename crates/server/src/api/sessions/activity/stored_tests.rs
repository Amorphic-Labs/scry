//! Activity reads over invented stored facts and timeline batches.

use axum::http::StatusCode;
use scry_query::SESSION_STEPS_CONSUMER;
use scry_store::test_util::{DedicatedDatabase, random};
use serde_json::json;
use uuid::Uuid;

use super::*;
use crate::stored_tests::{app_reading, client_on, send, server_now};

async fn seed(client: &clickhouse::Client, tenant: TenantId, sql: &str) {
    client
        .query(sql)
        .param("tenant", tenant.to_string())
        .execute()
        .await
        .expect("stores the activity fixture");
}

#[tokio::test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse binds the tenant"
)]
async fn activity_omits_listed_sessions_even_while_the_purge_is_pending() {
    let database = DedicatedDatabase::new("activity-deleted");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    seed(&client_on(&database), tenant, "INSERT INTO core_session_fact \
        (tenant_id, session_id, root_session_id, harness, start, end, end_status, git_repository_url) \
        SELECT {tenant:UUID}, toFixedString('a',16), toFixedString('a',16), 'codex', \
            '2026-01-01 00:00:00', '2026-01-01 00:00:10', 'ok', 'https://git.example/team/hidden.git'").await;
    let range = "from=2026-01-01T00:00:00Z&to=2026-01-01T00:00:10Z";
    for expected in [1, 0] {
        for path in [
            "sessions?pixels=5&",
            "repositories?",
            "buckets?bucket_seconds=5&",
        ] {
            let uri = format!("/api/v0/activity/{path}{range}");
            let (status, _, body) = send(&app, "GET", &uri, None).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["coverage"]["sessions"], expected, "{uri}: {body}");
            if expected == 0 {
                assert!(!body.to_string().contains("hidden"));
            }
        }
        app.deletions
            .add(
                "61000000000000000000000000000000".parse().unwrap(),
                scry_schema::HarnessKind::Codex,
                scry_pipeline::DeletionCause::Asked,
                scry_store::server::purge::StoredUsage::Kept,
            )
            .await
            .unwrap();
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn an_activity_cursor_never_names_a_deleted_session() {
    let database = DedicatedDatabase::new("activity-deleted-cursor");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    seed(
        &client_on(&database),
        tenant,
        &format!(
            "INSERT INTO core_session_fact \
             (tenant_id, session_id, start, end, end_status, harness) \
             SELECT {{tenant:UUID}}, toFixedString(unhex(leftPad(hex(number),32,'0')),16), \
                 '2026-01-01 00:00:00', '2026-01-01 00:00:10', 'ok', 'codex' \
             FROM numbers(1,{})",
            PAGE + 1
        ),
    )
    .await;
    let deleted = format!("{PAGE:032x}");
    app.deletions
        .add(
            deleted.parse().expect("a valid id"),
            HarnessKind::Codex,
            scry_pipeline::DeletionCause::Asked,
            scry_store::server::purge::StoredUsage::Kept,
        )
        .await
        .expect("lists");
    let path =
        "/api/v0/activity/sessions?from=2026-01-01T00:00:00Z&to=2026-01-01T00:00:10Z&pixels=5";
    let (status, _, page) = send(&app, "GET", path, None).await;
    assert_eq!(status, StatusCode::OK);
    let after = page["next"].as_str().expect("more sessions");
    assert_ne!(after, deleted);
    let (_, _, last) = send(&app, "GET", &format!("{path}&after={after}"), None).await;
    assert_eq!(last["coverage"]["sessions"], 1);
    assert_eq!(last["items"][0]["session_id"], format!("{:032x}", PAGE + 1));
}

#[tokio::test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse binds the tenant"
)]
async fn activity_counts_overlaps_children_retries_and_only_the_newest_batch() {
    let database = DedicatedDatabase::new("activity-route");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    let client = client_on(&database);
    seed(&client, tenant, "INSERT INTO core_session_fact \
        (tenant_id, session_id, root_session_id, harness, start, end, end_status, git_repository_url, accounts, identities) \
        SELECT {tenant:UUID}, toFixedString(unhex(leftPad(toString(number), 32, '0')),16), \
            toFixedString(unhex(leftPad('1',32,'0')),16), 'codex', '2026-01-01 00:00:00', \
            '2026-01-01 00:00:10', 'ok', 'https://git.example/Team/App.git', ['login'], [('', 'login', '', 'box')] \
        FROM numbers(1, 2)").await;
    seed(&client, tenant, &format!("INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, kind) \
        SELECT {{tenant:UUID}}, '{SESSION_STEPS_CONSUMER}', 1, session_id, 2, 'batch' FROM core_session_fact WHERE tenant_id = {{tenant:UUID}}")).await;
    seed(&client, tenant, "INSERT INTO core_session_step \
        (tenant_id, session_id, event_id, linker_version, generation, ts, start, end, kind, status, tool_kind, failed_attempt_count) \
        WITH toDateTime64('2026-01-01 00:00:00', 9, 'UTC') AS base \
        SELECT {tenant:UUID}, toFixedString(unhex(leftPad(owner,32,'0')),16), toFixedString(event, 16), 1, batch, base, \
            base + a, base + b, kind, status, tool, retries \
        FROM values('owner String,event String,batch UInt64,a Int64,b Int64,kind String,status String,tool Nullable(String),retries UInt64', \
            ('1','old',1,0,10,'wait','ok',NULL,0), ('1','launch',2,0,10,'tool_call','ok','subagent',0), \
            ('1','ask',2,3,5,'wait','ok',NULL,0), ('1','error',2,2,6,'tool_call','error','builtin',0), \
            ('2','call',2,4,8,'llm_call','ok',NULL,1), ('2','hook',2,8,9,'hook_run','ok',NULL,0))").await;
    seed(&client, tenant, "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, kind, child_event_id, parent_event_id) \
        SELECT {tenant:UUID}, 'test.retry', 1, toFixedString(unhex(leftPad('2',32,'0')),16), 1, \
            arrayJoin(['batch','attempt_of']), toFixedString('failed',16), toFixedString('call',16)").await;
    seed(&client, tenant, "INSERT INTO core_llm_call (tenant_id, session_id, event_id, claude_code_api_request_id) \
        SELECT {tenant:UUID}, toFixedString(unhex(leftPad('2',32,'0')),16), toFixedString('call',16), toFixedString('own',16)").await;
    seed(&client, tenant, "INSERT INTO core_claude_code_api_request (tenant_id, session_id, event_id, ts) \
        SELECT {tenant:UUID}, toFixedString(unhex(leftPad('2',32,'0')),16), \
            toFixedString(if(number=0,'failed','own'),16), toDateTime64('2026-01-01 00:00:01',9,'UTC') + number * 3 FROM numbers(2)").await;

    let range = "from=2026-01-01T00:00:01Z&to=2026-01-01T00:00:10Z";
    let filters = "harness=codex&project=git.example/Team/App&account=login&host=box";
    let (status, _, body) = send(
        &app,
        "GET",
        &format!("/api/v0/activity/buckets?{range}&{filters}&bucket_seconds=5"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["coverage"],
        json!({"sessions":2,"without_hooks":0,"without_telemetry":2,"untimed":0})
    );
    assert_eq!(
        body["items"][0]["average"],
        json!({"waiting":0.4,"failed":1.0,"subagents":0.2,"model":0.4,"tool":0.0,"idle":0.0})
    );
    assert_eq!(
        body["items"][1]["average"],
        json!({"waiting":0.0,"failed":0.0,"subagents":1.0,"model":0.5,"tool":0.25,"idle":0.25})
    );

    let (status, _, body) = send(
        &app,
        "GET",
        "/api/v0/activity/sessions?session_id=00000000000000000000000000000001&pixels=1",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["items"].as_array().expect("sessions").len(), 1);
    assert_eq!(body["items"][0]["seconds"]["subagents"], 6.0);
    assert_eq!(body["items"][0]["seconds"]["waiting"], 2.0);
    assert_eq!(
        body["items"][0]["segments"]
            .as_array()
            .expect("segments")
            .len(),
        1
    );
    assert_eq!(body["items"][0]["segments"][0]["state"], "subagents");
    let (status, _, body) = send(
        &app,
        "GET",
        &format!("/api/v0/activity/repositories?{range}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["items"][0]["project"], "git.example/team/app");
    assert_eq!(
        body["items"][0]["agent_hours"]["failed"],
        json!(5.0 / 3600.0)
    );
    for filter in [
        "account=other",
        "host=other",
        "project=other",
        "harness=claude-code",
    ] {
        let (_, _, body) = send(
            &app,
            "GET",
            &format!("/api/v0/activity/sessions?{range}&pixels=3&{filter}"),
            None,
        )
        .await;
        assert_eq!(body["items"], json!([]), "{filter}");
    }
}

#[tokio::test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse binds the tenant"
)]
async fn activity_pages_count_open_steps_only_while_running() {
    let database = DedicatedDatabase::new("activity-pages");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    let client = client_on(&database);
    let now = server_now();
    seed(&client, tenant, &format!("INSERT INTO core_session_fact \
        (tenant_id, session_id, start, last_activity_at, harness) \
        SELECT {{tenant:UUID}}, toFixedString(unhex(leftPad(hex(number),32,'0')),16), \
            {now} - INTERVAL 2 HOUR, if(number = 1, {now} - INTERVAL 10 SECOND, {now} - INTERVAL 1 HOUR), 'codex' \
        FROM numbers(1,101)")).await;
    seed(&client, tenant, &format!("INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, kind) \
        SELECT {{tenant:UUID}}, '{SESSION_STEPS_CONSUMER}', 1, session_id, 1, 'batch' FROM core_session_fact WHERE tenant_id = {{tenant:UUID}}")).await;
    seed(&client, tenant, "INSERT INTO core_session_step \
        (tenant_id, session_id, event_id, linker_version, generation, ts, start, kind, status, category) \
        SELECT {tenant:UUID}, session_id, session_id, 1, 1, start, start, 'tool_call', 'unknown', 'question' \
        FROM core_session_fact WHERE tenant_id = {tenant:UUID}").await;
    let path =
        "/api/v0/activity/sessions?from=2020-01-01T00:00:00Z&to=2100-01-01T00:00:00Z&pixels=10";
    let (status, _, body) = send(&app, "GET", path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["coverage"],
        json!({"sessions":100,"without_hooks":100,"without_telemetry":100,"untimed":99})
    );
    let rows = body["items"].as_array().expect("first page");
    assert_eq!(rows.len(), 100);
    assert!(
        rows[0]["seconds"]["waiting"]
            .as_f64()
            .expect("open question")
            >= 7200.0
    );
    assert_eq!(rows[1]["seconds"]["idle"], 3600.0);
    let after = body["next"].as_str().expect("next page");
    assert_eq!(rows[99]["session_id"], after);
    let (_, _, last) = send(&app, "GET", &format!("{path}&after={after}"), None).await;
    assert_eq!(last["items"].as_array().expect("last page").len(), 1);
    assert_eq!(
        last["items"][0]["session_id"],
        "00000000000000000000000000000065"
    );
    assert!(last["next"].is_null());

    for bad in [
        "sessions?pixels=0",
        "sessions?session_id=bad&pixels=1",
        "buckets?from=2020-01-01T00:00:00Z&to=2100-01-01T00:00:00Z&bucket_seconds=1",
        "repositories?harness=unknown",
    ] {
        let (status, _, _) = send(&app, "GET", &format!("/api/v0/activity/{bad}"), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse binds the tenant"
)]
async fn a_year_keeps_complete_sessions_beside_an_oversized_timeline() {
    let database = DedicatedDatabase::new("activity-year");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    let client = client_on(&database);
    seed(
        &client,
        tenant,
        "INSERT INTO core_session_fact \
        (tenant_id, session_id, harness, start, end, end_status) \
        SELECT {tenant:UUID}, toFixedString(toString(number),16), 'codex', \
            '2026-01-01 00:00:00', '2026-01-01 01:00:00', 'ok' FROM numbers(2)",
    )
    .await;
    seed(
        &client,
        tenant,
        &format!(
            "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, kind) \
        SELECT {{tenant:UUID}}, '{SESSION_STEPS_CONSUMER}', 1, session_id, 1, 'batch' \
        FROM core_session_fact WHERE tenant_id = {{tenant:UUID}}"
        ),
    )
    .await;
    seed(&client, tenant, "INSERT INTO core_session_step \
        (tenant_id, session_id, event_id, linker_version, generation, ts, start, end, kind, status) \
        WITH toDateTime64('2026-01-01 00:00:00',9,'UTC') AS base \
        SELECT {tenant:UUID}, toFixedString('0',16), toFixedString(toString(number),16), \
            1, 1, base, base, base + 10, 'tool_call', 'ok' FROM numbers(1000001)").await;

    let (status, _, body) = send(
        &app,
        "GET",
        "/api/v0/activity/repositories?from=2026-01-01T00:00:00Z&to=2027-01-01T00:00:00Z",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["coverage"]["omitted"], 1);
    assert_eq!(body["coverage"]["sessions"], 1);
    assert_eq!(body["items"][0]["agent_hours"]["idle"], 1.0);
    assert_eq!(body["items"][0]["agent_hours"]["tool"], 0.0);
}

#[tokio::test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse binds the tenant"
)]
async fn a_fork_and_a_child_count_only_their_own_time() {
    let database = DedicatedDatabase::new("activity-tree");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    let client = client_on(&database);
    seed(&client, tenant, "INSERT INTO core_session_fact \
        (tenant_id, session_id, root_session_id, parent_session_id, relation, harness, start, end, end_status, generation) \
        WITH toDateTime64('2026-01-01 00:00:00',9,'UTC') AS base, toFixedString('a',16) AS root \
        SELECT {tenant:UUID}, toFixedString(id,16), root, if(id='a', NULL, root), relation, \
            'codex', base + a, base + b, 'ok', generation \
        FROM values('id String,relation Nullable(String),a Int64,b Int64,generation UInt64', \
            ('a',NULL,0,2,1), ('a',NULL,0,8,2), ('b','subagent',3,12,1), ('c','fork',5,7,1))").await;
    seed(
        &client,
        tenant,
        &format!(
            "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, kind) \
        SELECT {{tenant:UUID}}, '{SESSION_STEPS_CONSUMER}', 1, session_id, 1, 'batch' \
        FROM core_session_fact FINAL WHERE tenant_id = {{tenant:UUID}}"
        ),
    )
    .await;
    seed(&client, tenant, "INSERT INTO core_session_step \
        (tenant_id, session_id, event_id, linker_version, generation, ts, start, end, kind, status, category, name) \
        WITH toDateTime64('2026-01-01 00:00:00',9,'UTC') AS base \
        SELECT {tenant:UUID}, toFixedString('a',16), toFixedString(name,16), 1, 1, base, \
            base + a, base + b, 'tool_call', status, category, name \
        FROM values('name String,category String,status String,a Int64,b Int64', \
            ('ask','question','error',0,1), ('wait_agent','agent_message','ok',1,3), \
            ('send_message','agent_message','ok',3,4), ('wait','agent_message','error',4,6), \
            ('background','shell','ok',6,12))").await;
    let (status, _, body) = send(
        &app,
        "GET",
        "/api/v0/activity/sessions?from=2026-01-01T00:00:00Z&to=2026-01-01T00:01:00Z&pixels=32",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["coverage"]["sessions"], 3);
    assert_eq!(
        body["items"][0]["seconds"],
        json!({"waiting":1.0,"failed":2.0,"subagents":2.0,"model":0.0,"tool":3.0,"idle":0.0})
    );
    assert_eq!(body["items"][1]["seconds"]["idle"], 9.0);
    assert_eq!(body["items"][2]["seconds"]["idle"], 2.0);
}
