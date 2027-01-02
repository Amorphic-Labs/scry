//! What the session routes read of a session's own facts: the first prompt that names an untitled
//! one, and the slow tags of its calls.

use serde_json::{Value, json};

use super::*;
use crate::api::sessions::tests::stored::new_id;
use scry_store::test_util::{store_session_batch_on, store_slow_thresholds_on};

/// The JSON body `GET {uri}` answers on `app`, which must succeed.
pub(super) async fn get_json(app: &Arc<App>, uri: &str) -> Value {
    let (status, _, body) = send(app, "GET", uri, None).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    body
}

/// How many statements on `database` read message text so far.
async fn count_prompt_reads(database: &DedicatedDatabase) -> u64 {
    query_log(
        &client_on(database),
        OwnQueries::InDatabase(database),
        "count()",
        "type = 'QueryFinish' AND query_kind = 'Select' \
         AND query LIKE '%FROM core_content_messages%' AND query NOT LIKE '%query_log%'",
    )
    .await
    .fetch_one()
    .await
    .expect("reads the query log")
}

#[tokio::test]
#[ignore = "needs the services"]
async fn an_untitled_sessions_first_prompt_is_on_the_web_apps_routes_in_one_read_a_page() {
    let database = DedicatedDatabase::new("first-prompt");
    let tenant = TenantId::from_uuid(uuid::Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    let writer = client_on(&database);
    write_ranked_sessions(&app, &writer, tenant).await;
    write_prompts(&app, &writer, tenant).await;
    count_calls(&app, &writer, tenant).await;
    let range = "from=2026-11-01T00:00:00Z&to=2026-11-02T00:00:00Z";
    let [root, child, titled, codex] = [21, 22, 23, 24].map(|n| hex_id_for(tenant, n));
    let line = |n| json!(format!("Rotate [secret:test-rule:0] {PROMPT_WORDS} of {n}"));
    // Each session an answer lists, by its id, with its title and first prompt.
    let names = |sessions: Vec<&Value>, id: &str| -> BTreeMap<String, (Value, Value)> {
        sessions
            .into_iter()
            .map(|session| {
                let id = session[id].as_str().expect("an id").to_owned();
                (
                    id,
                    (session["title"].clone(), session["first_prompt"].clone()),
                )
            })
            .collect()
    };
    let items = |answer: &Value| answer["items"].as_array().expect("items").clone();
    let untitled = |n| (Value::Null, line(n));
    let ship = (json!("Ship the parser"), Value::Null);
    let roots = BTreeMap::from([
        (root.clone(), untitled(21)),
        (titled.clone(), ship.clone()),
        (codex.clone(), untitled(24)),
    ]);

    let page = items(&get_json(&app, &format!("/api/v0/sessions?{range}")).await);
    let listed = page.iter().map(|item| &item["session"]).collect();
    assert_eq!(names(listed, "id"), roots);
    assert_eq!(
        count_prompt_reads(&database).await,
        1,
        "three rows, one read"
    );

    let detail = get_json(&app, &format!("/api/v0/sessions/{root}?include_tree=true")).await;
    assert_eq!(detail["session"]["first_prompt"], line(21));
    let nodes = detail["root_tree"]["nodes"].as_array().expect("nodes");
    // A subagent's prompt is its parent's model's, which no person typed.
    assert_eq!(
        names(nodes.iter().map(|node| &node["session"]).collect(), "id"),
        BTreeMap::from([
            (root.clone(), untitled(21)),
            (child.clone(), (Value::Null, Value::Null)),
        ])
    );

    let costliest =
        items(&get_json(&app, &format!("/api/v0/usage/sessions?{range}&tree=true")).await);
    assert_eq!(names(costliest.iter().collect(), "session_id"), roots);

    // A session with a title has nothing to read, nor has a subagent, nor a list asked for no
    // prompts.
    let before = count_prompt_reads(&database).await;
    let titled = get_json(&app, &format!("/api/v0/sessions/{titled}")).await;
    assert_eq!(titled["session"]["title"], ship.0);
    get_json(&app, &format!("/api/v0/sessions/{child}")).await;
    let unread = format!("/api/v0/sessions?{range}&first_prompts=false");
    let unread = items(&get_json(&app, &unread).await);
    assert_eq!(unread.len(), 3);
    for item in unread {
        assert_eq!(item["session"]["first_prompt"], Value::Null, "{item}");
    }
    assert_eq!(count_prompt_reads(&database).await, before);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_timeline_projects_canonical_slow_tags_on_each_page() {
    let app = app(site_tenant()).await;
    let SlowCallFixture {
        session,
        slow_call,
        equal_call,
    } = seed_slow_calls(&app).await;
    let path = format!("/api/v0/sessions/{session}/timeline");
    let first = get_json(&app, &format!("{path}?limit=1")).await;
    assert_eq!(first["items"].as_array().map(Vec::len), Some(1));
    assert_eq!(first["items"][0]["id"], json!(slow_call));
    let tag = |is_slow| {
        json!({
            "day": "2026-11-01", "threshold_ms": 100.0, "samples": 20, "is_slow": is_slow
        })
    };
    assert_eq!(first["items"][0]["slow"], tag(true));
    let token = first["next_page_token"]
        .as_str()
        .expect("the second call follows");
    let second = get_json(&app, &format!("{path}?limit=1&page_token={token}")).await;
    assert_eq!(second["items"].as_array().map(Vec::len), Some(1));
    assert_eq!(second["items"][0]["id"], json!(equal_call));
    assert_eq!(second["items"][0]["slow"], tag(false));
    assert_eq!(second["next_page_token"], Value::Null);
}

#[derive(Debug)]
struct SlowCallFixture {
    session: Box<str>,
    slow_call: Box<str>,
    equal_call: Box<str>,
}

/// A session and its two calls, above and at a unique model's threshold from another session.
async fn seed_slow_calls(app: &Arc<App>) -> SlowCallFixture {
    let tenant = site_tenant();
    let (baseline, session, slow_call, equal_call) = (new_id(), new_id(), new_id(), new_id());
    let model = format!("slow-{}", new_id());
    let writer = raw_client();
    writer.query(
        "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness) VALUES \
         ({tenant:UUID}, unhex({session:String}), '2026-11-01 00:00:00', 'claude-code.otel', 'claude-code')"
    ).param("tenant", tenant.to_string()).param("session", &session)
        .execute().await.expect("inserts the viewed session");
    // The first OTel-only call's display span crosses midnight; its canonical day does not.
    let timings: Vec<_> = (0..20)
        .map(|_| (new_id(), "2026-10-31 12:00:00", &baseline, 100))
        .chain([
            (slow_call.clone(), "2026-11-01 00:00:00", &session, 101),
            (equal_call.clone(), "2026-11-01 00:00:01", &session, 100),
        ])
        .collect();
    writer
        .query(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
             requested_model, duration_ms) SELECT {tenant:UUID}, unhex(timing.call), \
             toDateTime64(timing.ts, 9, 'UTC'), 'claude-code.otel', unhex(timing.session), \
             {model:String}, timing.duration_ms FROM (SELECT arrayJoin({timings:Array(Tuple(\
             call String, ts String, session String, duration_ms UInt64))}) AS timing) AS calls",
        )
        .param("tenant", tenant.to_string())
        .param("model", model)
        .param("timings", timings)
        .execute()
        .await
        .expect("inserts model timings");
    let viewed = session.parse().expect("a session id");
    store_call_lines_on(
        &writer,
        tenant,
        &[baseline.parse().expect("a session id"), viewed],
    )
    .await;
    store_session_facts_on(&app.stores, tenant, &[&session]).await;
    store_session_batch_on(
        &writer,
        tenant,
        viewed,
        (
            scry_query::SESSION_STEPS_CONSUMER,
            scry_query::SESSION_STEPS_VERSION,
        ),
        &scry_query::session_steps_insert_sql(scry_query::SESSIONS_PARAM_SQL),
    )
    .await;
    let viewed_day = "2026-11-01".parse().expect("a date");
    store_slow_thresholds_on(&writer, tenant, &[viewed_day]).await;
    SlowCallFixture {
        session: session.into_boxed_str(),
        slow_call: slow_call.into_boxed_str(),
        equal_call: equal_call.into_boxed_str(),
    }
}
