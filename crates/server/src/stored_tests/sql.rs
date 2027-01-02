//! What SQL typed by a person may read: `POST /api/v0/query` runs it as the ClickHouse reader user,
//! which ClickHouse itself confines to the tables `GET /api/v0/schema` lists and one tenant's rows.

use serde_json::{Value, json};

use super::*;

/// The answer to `sql` over 2026-01-01, with its status.
async fn query(app: &Arc<App>, sql: &str) -> (StatusCode, Value) {
    let body = json!({
        "query": { "source": "sql", "sql": sql, "parameters": [] },
        "group_by": [],
        "range_start": "2026-01-01T00:00:00Z",
        "range_end": "2026-01-02T00:00:00Z",
    });
    let (status, _, answer) = send(app, "POST", "/api/v0/query", Some(&body.to_string())).await;
    (status, answer)
}

/// The rows `sql` reads.
async fn rows(app: &Arc<App>, sql: &str) -> Value {
    let (status, answer) = query(app, sql).await;
    assert_eq!(status, StatusCode::OK, "{sql}: {answer}");
    answer["rows"].clone()
}

/// The type of the refusal of `sql` and its message: ClickHouse's own where it refused.
async fn refusal(app: &Arc<App>, sql: &str) -> (String, String) {
    let (status, refused) = query(app, sql).await;
    assert!(status.is_client_error(), "{sql}: {refused}");
    let message = match refused["errors"][0]["message"].as_str() {
        Some(message) => message,
        None => refused["detail"].as_str().expect("a detail"),
    };
    let kind = refused["type"].as_str().expect("a type");
    (kind.to_owned(), message.to_owned())
}

/// Two `core_llm_call` rows of `tenant` and `model` in the first hours of 2026-01-01.
async fn insert_calls(tenant: Uuid, model: &str) {
    let sql = format!(
        "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, served_model) \
         VALUES ('{tenant}', unhex('{:032x}'), '2026-01-01 00:10:00', 'codex.rollout', \
         '{model}'), ('{tenant}', unhex('{:032x}'), '2026-01-01 01:10:00', \
         'claude-code.transcript', '{model}')",
        random(),
        random()
    );
    raw_client()
        .query(&sql)
        .execute()
        .await
        .expect("inserts the calls");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn clickhouse_refuses_what_the_reader_may_not_do_and_the_caller_reads_why() {
    let app = app(site_tenant()).await;
    // Another site's database, whose tables exist and have a reader of their own.
    let other = DedicatedDatabase::new("mcp-other");
    TestStores::migrated((*other).clone(), &migration_sets()).await;
    let denied = "(ACCESS_DENIED)";
    let validation = "/problems/validation";
    for (sql, kind, code) in [
        // Writes and settings.
        (
            "INSERT INTO core_session (tenant_id) VALUES (generateUUIDv4())".to_owned(),
            validation,
            denied,
        ),
        (
            "ALTER TABLE core_session DELETE WHERE 1".to_owned(),
            validation,
            denied,
        ),
        (
            "CREATE TABLE t (a UInt8) ENGINE = Memory".to_owned(),
            validation,
            denied,
        ),
        (
            "SELECT 1 SETTINGS max_threads = 1".to_owned(),
            "/problems/setting-refused",
            "(READONLY)",
        ),
        // Tables it isn't granted, here and elsewhere.
        ("SELECT * FROM raw_otel_logs".to_owned(), validation, denied),
        (
            "SELECT * FROM core_content_messages".to_owned(),
            validation,
            denied,
        ),
        (
            "SELECT * FROM system.processes".to_owned(),
            validation,
            denied,
        ),
        (
            "SELECT * FROM system.query_log".to_owned(),
            validation,
            denied,
        ),
        (
            format!("SELECT * FROM {}.core_session", *other),
            validation,
            denied,
        ),
        // Table functions that read a source, and dictionaries.
        (
            "SELECT * FROM url('http://127.0.0.1:1/', CSV, 'a String')".to_owned(),
            validation,
            denied,
        ),
        ("SELECT * FROM file('x.csv')".to_owned(), validation, denied),
        (
            "SELECT * FROM remote('127.0.0.1', system.one)".to_owned(),
            validation,
            denied,
        ),
        ("SELECT * FROM zeros(2)".to_owned(), validation, denied),
    ] {
        let (refused_kind, message) = refusal(&app, &sql).await;
        assert_eq!(refused_kind, kind, "{sql}");
        assert!(message.contains(code), "{sql}: {message}");
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_system_tables_clickhouse_leaves_readable_list_only_the_granted_tables() {
    let app = app(site_tenant()).await;
    let answer = rows(
        &app,
        "SELECT name FROM system.tables WHERE database != currentDatabase() \
         OR NOT (startsWith(name, 'core_') OR startsWith(name, 'feat_') OR engine = 'View' \
            OR engine = 'Dictionary') \
         OR startsWith(name, 'core_content_') \
         UNION ALL SELECT name FROM system.databases WHERE name != currentDatabase()",
    )
    .await;
    assert_eq!(answer, json!([]));
    // The view isn't empty: it lists a granted table.
    let granted = rows(
        &app,
        "SELECT name FROM system.tables WHERE database = currentDatabase() \
         AND name = 'core_llm_call'",
    )
    .await;
    assert_eq!(granted, json!([["core_llm_call"]]));
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_reader_never_returns_another_tenants_rows() {
    let app = app(site_tenant()).await;
    let other = Uuid::from_u128(random());
    let site = site_tenant().as_uuid().to_string();
    let marker = format!("test.m{:08x}", random() >> 96);
    insert_calls(other, &marker).await;
    insert_calls(*site_tenant().as_uuid(), &marker).await;

    // Asking for the other tenant by name, by its rows' model, or for every tenant.
    for (sql, expected) in [
        (
            format!(
                "SELECT toString(tenant_id) FROM core_llm_call WHERE served_model = '{marker}'"
            ),
            json!([[site], [site]]),
        ),
        (
            format!("SELECT count() FROM core_llm_call WHERE tenant_id = '{other}'"),
            json!([[0]]),
        ),
        (
            format!("SELECT count() FROM core_llm_call WHERE served_model = '{marker}'"),
            json!([[2]]),
        ),
        (
            "SELECT DISTINCT toString(tenant_id) FROM core_llm_call".to_owned(),
            json!([[site]]),
        ),
    ] {
        let answer = rows(&app, &sql).await;
        assert_eq!(answer, expected, "{sql}");
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_binary_id_reads_as_its_lowercase_hex() {
    let app = app(site_tenant()).await;
    let marker = format!("test.m{:08x}", random() >> 96);
    insert_calls(*site_tenant().as_uuid(), &marker).await;
    let answer = rows(
        &app,
        &format!(
            "SELECT event_id, hex(event_id) FROM core_llm_call WHERE served_model = '{marker}'"
        ),
    )
    .await;
    let rows = answer.as_array().expect("a row list");
    assert_eq!(rows.len(), 2);
    for row in rows {
        let hex = row[1].as_str().expect("hex text");
        assert!(
            hex.len() == 32 && hex.bytes().all(|b| b.is_ascii_hexdigit()),
            "{hex}"
        );
        assert_eq!(row[0], json!(hex.to_ascii_lowercase()));
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_format_clause_is_refused_with_a_message_that_says_to_leave_it_out() {
    let app = app(site_tenant()).await;
    for sql in [
        "SELECT 1 FORMAT CSV",
        "SELECT 1 FORMAT JSON",
        "SELECT 1 FORMAT TSV",
        "SELECT 1 FORMAT Pretty",
        "SELECT toUInt8(1) FORMAT RowBinary",
    ] {
        let (kind, message) = refusal(&app, sql).await;
        assert_eq!(kind, "/problems/validation", "{sql}");
        assert!(
            message.contains("leave the FORMAT clause out"),
            "{sql}: {message}"
        );
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_schema_lists_the_tables_sql_reads() {
    let app = app(site_tenant()).await;
    let (_, _, schema) = send(&app, "GET", "/api/v0/schema", None).await;
    let described: Vec<Value> = schema["tables"]
        .as_array()
        .expect("a table list")
        .iter()
        .map(|table| json!([table["name"]]))
        .collect();
    let sql = "SELECT name FROM system.tables WHERE database = currentDatabase() ORDER BY name";
    assert_eq!(rows(&app, sql).await, json!(described));
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_views_read_the_requests_range() {
    let app = app(site_tenant()).await;
    // A view reads the range's settings; an empty read of `errors` shows its query sends them.
    let sql = "SELECT getSetting('SQL_scry_from') AS start, getSetting('SQL_scry_to') AS end \
               FROM errors LIMIT 0 \
               UNION ALL SELECT getSetting('SQL_scry_from'), getSetting('SQL_scry_to')";
    assert_eq!(
        rows(&app, sql).await,
        json!([["1767225600000000000", "1767312000000000000"]])
    );
}
