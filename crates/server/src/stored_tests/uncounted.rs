//! What `GET /uncounted` lists.

use std::path::Path;

use scry_pipeline::{UnreadPath, UnreadPathReason};
use serde_json::{Value, json};

use super::*;

/// The answer of `GET /uncounted` with `query`.
async fn uncounted(app: &Arc<App>, query: &str) -> Value {
    let response = crate::router(Arc::clone(app))
        .oneshot(
            Request::get(format!("/api/v0/uncounted?{query}"))
                .body(Body::empty())
                .expect("a valid request"),
        )
        .await
        .expect("the router is infallible");
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("reads the body");
    serde_json::from_slice(&body).expect("JSON")
}

/// A row of `core_uncounted_record`, written at `minute` past midnight on 1 January 2026.
#[derive(Clone, Copy)]
struct Uncounted {
    session: u128,
    file: &'static str,
    line: u64,
    reason: &'static str,
    kind: Option<&'static str>,
    call: Option<u128>,
    minute: u32,
}

fn hex(id: u128) -> String {
    format!("{id:032x}")
}

/// Writes `row` as `tenant`'s with the id `id`.
async fn write_uncounted(client: &clickhouse::Client, tenant: TenantId, id: u128, row: Uncounted) {
    let Uncounted {
        session,
        file,
        line,
        reason,
        kind,
        call,
        minute,
    } = row;
    let or_null = |value: Option<String>| value.unwrap_or_else(|| "NULL".to_owned());
    client
        .query(&format!(
            "INSERT INTO core_uncounted_record (tenant_id, event_id, ts, stream, session_id, \
                 record_kind, llm_call_id, reason, file, line, source_offset) \
             VALUES ('{tenant}', unhex('{}'), '2026-01-01 00:{minute:02}:00', \
                 'claude-code.transcript', unhex('{}'), {}, {}, '{reason}', '{file}', {line}, 70)",
            hex(id),
            hex(session),
            or_null(kind.map(|kind| format!("'{kind}'"))),
            or_null(call.map(|call| format!("unhex('{}')", hex(call)))),
        ))
        .execute()
        .await
        .expect("inserts");
}

async fn write_tree(client: &clickhouse::Client, tenant: TenantId, root: u128, child: u128) {
    let in_a = Uncounted {
        session: root,
        file: "/work/a.jsonl",
        line: 3,
        reason: "damaged",
        kind: None,
        call: None,
        minute: 1,
    };
    let in_b = Uncounted {
        session: child,
        file: "/work/b.jsonl",
        line: 9,
        reason: "implausible_tokens",
        kind: Some("assistant"),
        call: Some(9),
        minute: 2,
    };
    for (id, row) in (1..).zip([
        in_a,
        in_b,
        Uncounted {
            line: 5,
            reason: "unknown_kind",
            kind: Some("brand-new"),
            minute: 3,
            ..in_a
        },
        Uncounted {
            line: 6,
            reason: "too_large",
            kind: Some("user"),
            minute: 4,
            ..in_a
        },
        // Another line of the second's reply, which counts once.
        Uncounted {
            line: 10,
            minute: 0,
            ..in_b
        },
    ]) {
        write_uncounted(client, tenant, id, row).await;
    }
    client
        .query(&format!(
            "INSERT INTO core_session_fact (tenant_id, session_id, root_session_id, generation) \
             VALUES ('{tenant}', unhex('{}'), unhex('{}'), 1)",
            hex(child),
            hex(root)
        ))
        .execute()
        .await
        .expect("inserts");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn what_isnt_counted_is_listed_with_its_file_line_and_reason() {
    let database = DedicatedDatabase::new("uncounted");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    let client = client_on(&database);
    let (root, child) = (random(), random());
    write_tree(&client, tenant, root, child).await;
    let (folder, stream) = ("/work/locked", "claude-code.transcript");
    app.unread_paths.replace(
        Path::new("/work"),
        "*.jsonl",
        BTreeMap::from([(
            folder.into(),
            UnreadPath {
                stream: stream.parse().expect("a valid stream"),
                reason: UnreadPathReason::Unreadable,
            },
        )]),
    );

    let range = "from=2026-01-01T00:00:00Z&to=2026-01-02T00:00:00Z";
    let all = uncounted(&app, range).await;
    assert_eq!(
        (&all["record_count"], &all["reply_count"]),
        (&json!(5), &json!(2))
    );
    assert_eq!(
        all["records"][2],
        json!({
            "id": hex(2), "at": "2026-01-01T00:02:00Z", "harness": "claude-code",
            "session_id": hex(child), "record_kind": "assistant", "reason": "implausible_tokens",
            "may_be_reply": true, "file": "/work/b.jsonl", "line": 9, "offset": 70,
        })
    );
    assert_eq!(all["paths"][0]["path"], json!(folder));
    assert_eq!(all["paths"][0]["reason"], json!("unreadable"));

    // A page names every record it leaves out, and a session its tree's.
    let page = uncounted(&app, &format!("{range}&limit=1")).await;
    assert_eq!(page["records"].as_array().map(Vec::len), Some(1));
    assert_eq!(page["record_count"], json!(5));
    let token = page["next_page_token"].as_str().expect("more records");
    let rest = uncounted(&app, &format!("{range}&page_token={token}")).await;
    assert_eq!(
        rest["records"],
        json!(&all["records"].as_array().expect("a page")[1..])
    );
    assert_eq!(rest["next_page_token"], Value::Null);
    assert_eq!(rest["reply_count"], json!(2));
    let tree = uncounted(&app, &format!("{range}&session_id={}", hex(root))).await;
    assert_eq!(tree["record_count"], json!(5));
    assert_eq!(tree["own_reply_count"], json!(1));
    assert_eq!(tree["paths"], json!([]));
    let alone = uncounted(&app, &format!("{range}&session_id={}", hex(child))).await;
    assert_eq!(alone["record_count"], json!(2));
    assert_eq!(alone["own_reply_count"], json!(1));
    let none = uncounted(&app, "from=2025-01-01T00:00:00Z&to=2025-01-02T00:00:00Z").await;
    assert_eq!(
        (&none["record_count"], &none["records"]),
        (&json!(0), &json!([]))
    );
}
