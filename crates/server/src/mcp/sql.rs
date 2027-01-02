//! The SQL tools: `describe_schema` answers as `GET /api/v0/schema` does, and `query_sql` as
//! `POST /api/v0/query` does for SQL, as the ClickHouse reader user, which ClickHouse itself
//! confines, within the answer budget.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use chrono::{DateTime, Utc};
use rmcp::model::{JsonObject, Tool};
use scry_query::{Registry, TimeZones};
use scry_store::server::mcp::SqlLimits;
use serde::Deserialize;
use serde_json::json;
use utoipa::{PartialSchema as _, ToSchema};

use super::answer::{ANSWER_BYTES_MAX, Answer, Listed};
use super::tools::{
    NoArguments, arguments, no_arguments, output_schema, read_only_hints, self_contained_schema,
    tool,
};
use crate::caller::Caller;
use crate::monitors::{self, MonitorQuery, QueryAnswerBody, QueryRequest};
use crate::sql_schema::{self, SqlSchema};
use crate::{App, Problem};

/// The name of the tool that lists the tables.
pub(super) const DESCRIBE_SCHEMA: &str = "describe_schema";

/// The name of the tool that runs SQL.
pub(super) const QUERY_SQL: &str = "query_sql";

/// The most rows and bytes one answer carries, the rest dropped and the answer saying so, and
/// how long a query may run before it is stopped. A row takes at least 12 bytes of the store's
/// answer text (`{"row":[1]}` and a newline), so the row limit stays under the byte limit's
/// 6,666 rows, where it can still bind.
const LIMITS: SqlLimits = SqlLimits {
    rows: 5_000,
    bytes: ANSWER_BYTES_MAX,
    timeout: Duration::from_secs(30),
};

/// `describe_schema`'s description and arguments.
pub(super) fn describe_schema_tool(_registry: &Registry, _time_zones: &TimeZones) -> Tool {
    tool(
        DESCRIBE_SCHEMA,
        format!(
            "Lists every table and view `{QUERY_SQL}` may read, by name: each with its engine, \
             the columns its rows are sorted by (filter on them to read fast), and its columns \
             and their ClickHouse types while they fit one answer; `cut` names the tables whose \
             columns it left out and how to read them."
        ),
        no_arguments(),
        output_schema::<SqlSchema>(),
        read_only_hints(),
    )
}

/// Lists the tables, as `GET /api/v0/schema` does: every one by name, the last ones' columns
/// giving way to the answer budget.
pub(super) async fn describe_schema(
    app: &Arc<App>,
    arguments_object: JsonObject,
) -> Result<Answer, Problem> {
    let NoArguments {} = arguments(arguments_object)?;
    let axum::Json(described) = sql_schema::describe_schema(State(Arc::clone(app))).await?;
    Ok(Answer::new(
        &described,
        Listed::Detailed {
            key: "tables",
            name: "name",
            detail: "columns",
            rest: format!(
                "`{QUERY_SQL}` reads them: SELECT table, name, type FROM system.columns \
                 WHERE database = currentDatabase() AND table IN (…)"
            ),
        },
    ))
}

/// `query_sql`'s description and arguments.
pub(super) fn query_sql_tool(_registry: &Registry, _time_zones: &TimeZones) -> Tool {
    tool(
        QUERY_SQL,
        format!(
            "Runs one read-only ClickHouse SQL statement over the tables and views \
             `{DESCRIBE_SCHEMA}` lists, limited to your own rows. The views read the range \
             `from` to `to`; a SETTINGS clause that sets SQL_scry_from or SQL_scry_to \
             (nanoseconds since the epoch) overrides it. Answers with the column names and the \
             rows, each an array in column order, at most {} rows and \
             {ANSWER_BYTES_MAX} bytes of them, with `is_truncated` when rows were dropped; a \
             query is stopped after {} s. A FixedString, such as an event_id, reads as its \
             bytes in lowercase hex; another string's bytes that aren't UTF-8 read as U+FFFD. \
             ClickHouse refuses writes, other settings, raw_* and core_content_* tables, other \
             databases, the system tables besides tables and columns, and table functions that \
             read a source. SQL views such as `llm_usage_lines` can miss calls that Usage \
             recovers from a fork when its original is missing.",
            LIMITS.rows,
            LIMITS.timeout.as_secs()
        ),
        self_contained_schema(json!(SqlArguments::schema())),
        output_schema::<QueryAnswerBody>(),
        read_only_hints(),
    )
}

/// The arguments of the tool that runs SQL.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct SqlArguments {
    /// One ClickHouse SELECT statement, without a FORMAT clause.
    sql: String,
    /// The start of the range the views read, RFC 3339 with an offset; included.
    from: DateTime<Utc>,
    /// The end of the range the views read, RFC 3339 with an offset; excluded.
    to: DateTime<Utc>,
}

/// Runs the caller's SQL over the range, as `POST /api/v0/query` does, within the budget.
pub(super) async fn query_sql(
    app: &Arc<App>,
    caller: Caller,
    arguments_object: JsonObject,
) -> Result<Answer, Problem> {
    let SqlArguments { sql, from, to } = arguments(arguments_object)?;
    let request = QueryRequest {
        query: MonitorQuery::Sql {
            sql,
            parameters: Vec::new(),
        },
        group_by: Vec::new(),
        range_start: from,
        range_end: to,
    };
    let (answer, _) = monitors::answer_query(app, caller, request, LIMITS)
        .await
        .map_err(|problem| problem.rename_fields(argument_field))?;
    let read = answer.read;
    Ok(Answer::new(&answer, Listed::Rows).with_read(read))
}

/// The argument `query_sql` takes the field of `POST /api/v0/query`'s body at `field` from.
fn argument_field(field: &str) -> Option<&'static str> {
    match field {
        "/query/sql" => Some("/sql"),
        "/range_start" => Some("/from"),
        "/range_end" => Some("/to"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use rmcp::RoleClient;
    use rmcp::model::CallToolResult;
    use rmcp::service::RunningService;
    use scry_store::test_util::{DedicatedDatabase, TestStores, random, site_tenant};
    use uuid::Uuid;

    use super::*;
    use crate::features::migration_sets;
    use crate::mcp::answer::ANSWER_BYTES_MAX;
    use crate::mcp::tools::tests::{call, connect, insert_calls, problem};
    use crate::stored_tests::app;

    #[test]
    fn the_description_states_the_limits() {
        let registry = crate::features::registry().expect("unique ids");
        let zones = scry_query::test_util::time_zones(&["UTC"]);
        let description = query_sql_tool(&registry, &zones)
            .description
            .expect("a description");
        assert!(description.contains("llm_usage_lines") && description.contains("fork"));
        for limit in ["5000 rows", "80000 bytes", "30 s"] {
            assert!(description.contains(limit), "{limit}: {description}");
        }
        // `describe_schema` lists views too, such as `monitor_runs`.
        assert!(
            description.contains(&format!(
                "over the tables and views `{DESCRIBE_SCHEMA}` lists"
            )),
            "{description}"
        );
    }

    /// An MCP client of this worktree's test databases, as the site's tenant, whom their reader
    /// reads.
    async fn client() -> RunningService<RoleClient, ()> {
        connect(app(site_tenant()).await).await
    }

    /// `query_sql`'s answer to `sql` over 2026-01-01.
    async fn query(client: &RunningService<RoleClient, ()>, sql: &str) -> CallToolResult {
        call(
            client,
            QUERY_SQL,
            json!({ "sql": sql, "from": "2026-01-01T00:00:00Z", "to": "2026-01-02T00:00:00Z" }),
        )
        .await
    }

    /// The message of the refusal `answer` carries: ClickHouse's own, as `POST /api/v0/query`
    /// answers it, or the detail of its own problem.
    fn refusal(answer: &CallToolResult) -> (String, String) {
        let refused = problem(answer);
        let kind = refused["type"].as_str().expect("a kind").to_owned();
        let message = match refused["errors"][0]["message"].as_str() {
            Some(message) => {
                assert_eq!(refused["errors"][0]["field"], "/sql");
                message
            }
            None => refused["detail"].as_str().expect("a detail"),
        };
        (kind, message.to_owned())
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn clickhouse_refuses_what_the_reader_may_not_do_and_the_caller_reads_why() {
        let client = client().await;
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
            let (refused_kind, message) = refusal(&query(&client, &sql).await);
            assert_eq!(refused_kind, kind, "{sql}");
            assert!(message.contains(code), "{sql}: {message}");
        }
        client.cancel().await.expect("the client stops");
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn the_system_tables_clickhouse_leaves_readable_list_only_the_granted_tables() {
        let client = client().await;
        let answer = query(
            &client,
            "SELECT name FROM system.tables WHERE database != currentDatabase() \
             OR NOT (startsWith(name, 'core_') OR startsWith(name, 'feat_') OR engine = 'View' \
                OR engine = 'Dictionary') \
             OR startsWith(name, 'core_content_') \
             UNION ALL SELECT name FROM system.databases WHERE name != currentDatabase()",
        )
        .await;
        assert_eq!(answer.structured_content.expect("rows")["rows"], json!([]));
        // The view isn't empty: it lists a granted table.
        let granted = query(
            &client,
            "SELECT name FROM system.tables WHERE database = currentDatabase() \
             AND name = 'core_llm_call'",
        )
        .await;
        assert_eq!(
            granted.structured_content.expect("rows")["rows"],
            json!([["core_llm_call"]])
        );
        client.cancel().await.expect("the client stops");
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn describe_schema_answers_the_tables_query_sql_reads() {
        let client = client().await;
        let answer = call(&client, DESCRIBE_SCHEMA, json!({})).await;
        assert_eq!(answer.is_error, Some(false));
        let content = answer.structured_content.expect("an answer");
        let described: Vec<&str> = content["tables"]
            .as_array()
            .expect("a table list")
            .iter()
            .map(|table| table["name"].as_str().expect("a name"))
            .collect();
        let listed = query(
            &client,
            "SELECT name FROM system.tables WHERE database = currentDatabase() ORDER BY name",
        )
        .await;
        let listed = listed.structured_content.expect("rows")["rows"].clone();
        let listed: Vec<&str> = listed
            .as_array()
            .expect("rows")
            .iter()
            .map(|row| row[0].as_str().expect("a name"))
            .collect();
        assert_eq!(described, listed);
        // Every table is named; columns the budget leaves out are named in the cut.
        let emptied: Vec<&str> = content["tables"]
            .as_array()
            .expect("a table list")
            .iter()
            .filter(|table| table["columns"].as_array().is_some_and(Vec::is_empty))
            .map(|table| table["name"].as_str().expect("a name"))
            .collect();
        match content["cut"].as_str() {
            Some(cut) => assert!(
                emptied
                    .iter()
                    .all(|name| cut.contains(&format!("`{name}`"))),
                "{cut}"
            ),
            None => assert_eq!(emptied, Vec::<&str>::new()),
        }
        assert!(serde_json::to_vec(&content).expect("JSON").len() <= ANSWER_BYTES_MAX);
        assert_eq!(content["app_url"], serde_json::Value::Null);
        client.cancel().await.expect("the client stops");
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn the_reader_never_returns_another_tenants_rows() {
        let client = client().await;
        let other = Uuid::from_u128(random());
        let site = site_tenant().as_uuid().to_string();
        let marker = format!("test.m{:08x}", random() >> 96);
        insert_calls(other, &marker, 0).await;
        insert_calls(*site_tenant().as_uuid(), &marker, 0).await;

        // Asking for the other tenant by name, by its rows' model, or for every tenant.
        for (sql, rows) in [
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
            let answer = query(&client, &sql).await;
            assert_eq!(answer.is_error, Some(false), "{sql}");
            let content = answer.structured_content.expect("rows");
            assert_eq!(content["rows"], rows, "{sql}");
        }
        client.cancel().await.expect("the client stops");
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn the_views_read_the_range_and_the_answer_says_what_it_read() {
        let client = client().await;
        // A view reads the range's settings; an empty read of `errors` shows its query sends them.
        let answer = query(
            &client,
            "SELECT getSetting('SQL_scry_from') AS start, getSetting('SQL_scry_to') AS end \
             FROM errors LIMIT 0 \
             UNION ALL SELECT getSetting('SQL_scry_from'), getSetting('SQL_scry_to')",
        )
        .await;
        let content = answer.structured_content.expect("rows");
        assert_eq!(
            content["rows"],
            json!([["1767225600000000000", "1767312000000000000"]])
        );
        assert_eq!(content["columns"], json!(["start", "end"]));
        assert!(content["cost"]["rows_read"].as_u64().is_some(), "{content}");
        assert_eq!(content["cost"]["rows_read"], content["read"]["rows_read"]);
        assert_eq!(content["cut"], serde_json::Value::Null);
        client.cancel().await.expect("the client stops");
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn an_answer_past_the_budget_keeps_the_rows_that_fit_and_says_so() {
        let client = client().await;
        // Rows of 2 KiB each, about 2 MB in all, so the answer arrives in many chunks and rows
        // are split across them.
        let wide = "x?".repeat(1024);
        let rows = |count: usize| {
            format!("SELECT arrayJoin(range({count})) AS n, repeat('x?', 1024) AS s")
        };
        let all = query(&client, &rows(30)).await;
        let all = all.structured_content.expect("rows");
        assert_eq!(all["columns"], json!(["n", "s"]));
        assert_eq!(all["rows"].as_array().map(Vec::len), Some(30));
        assert_eq!(all["rows"][29], json!([29, wide]));
        assert_eq!(all["is_truncated"], json!(false));
        assert_eq!(all["cut"], serde_json::Value::Null);

        let cut = query(&client, &rows(1000)).await;
        let text = cut.content[0].as_text().expect("a text mirror").text.len();
        assert!(text <= ANSWER_BYTES_MAX, "{text}");
        let cut = cut.structured_content.expect("rows");
        let kept = cut["rows"].as_array().map_or(0, Vec::len);
        assert!((30..40).contains(&kept), "{kept}");
        assert_eq!(cut["rows"][kept - 1], json!([kept - 1, wide]));
        assert_eq!(cut["is_truncated"], json!(true));
        assert!(
            cut["cut"]
                .as_str()
                .is_some_and(|note| note.starts_with(&format!("kept the first {kept} rows"))),
            "{}",
            cut["cut"]
        );
        client.cancel().await.expect("the client stops");
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn an_answer_of_narrow_rows_holds_at_most_the_row_limit() {
        let client = client().await;
        // One digit a row, so the byte limit doesn't bind first.
        let rows = |count: usize| format!("SELECT arrayJoin(range({count})) % 10 AS n");
        let all = query(&client, &rows(LIMITS.rows)).await;
        let all = all.structured_content.expect("rows");
        assert_eq!(all["rows"].as_array().map(Vec::len), Some(LIMITS.rows));
        assert_eq!(all["is_truncated"], json!(false));
        assert_eq!(all["cut"], serde_json::Value::Null);

        let cut = query(&client, &rows(LIMITS.rows + 1)).await;
        let cut = cut.structured_content.expect("rows");
        assert_eq!(cut["rows"].as_array().map(Vec::len), Some(LIMITS.rows));
        assert_eq!(
            cut["rows"][LIMITS.rows - 1],
            json!([(LIMITS.rows - 1) % 10])
        );
        assert_eq!(cut["is_truncated"], json!(true));
        assert!(
            cut["cut"].as_str().is_some_and(
                |note| note.starts_with(&format!("kept the first {} rows", LIMITS.rows))
            ),
            "{}",
            cut["cut"]
        );
        client.cancel().await.expect("the client stops");
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_binary_id_reads_as_its_lowercase_hex() {
        let client = client().await;
        let marker = format!("test.m{:08x}", random() >> 96);
        insert_calls(*site_tenant().as_uuid(), &marker, 0).await;
        let answer = query(
            &client,
            &format!(
                "SELECT event_id, hex(event_id) FROM core_llm_call WHERE served_model = '{marker}'"
            ),
        )
        .await;
        assert_eq!(answer.is_error, Some(false));
        let content = answer.structured_content.expect("rows");
        let rows = content["rows"].as_array().expect("a row list");
        assert_eq!(rows.len(), 2);
        for row in rows {
            let hex = row[1].as_str().expect("hex text");
            assert!(
                hex.len() == 32 && hex.bytes().all(|b| b.is_ascii_hexdigit()),
                "{hex}"
            );
            assert_eq!(row[0], json!(hex.to_ascii_lowercase()));
        }
        client.cancel().await.expect("the client stops");
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_refused_argument_is_named_as_the_tool_takes_it() {
        let client = client().await;
        let range = |sql: &str, from: &str, to: &str| json!({ "sql": sql, "from": from, "to": to });
        let (day, next_day) = ("2026-01-01T00:00:00Z", "2026-01-02T00:00:00Z");
        for (arguments, field) in [
            (range("SELECT 1", next_day, day), "/to"),
            (range("", day, next_day), "/sql"),
            (range("SELECT '\0'", day, next_day), "/sql"),
            (range("SELECT no_such_function()", day, next_day), "/sql"),
        ] {
            let refused = problem(&call(&client, QUERY_SQL, arguments.clone()).await);
            assert_eq!(refused["errors"][0]["field"], field, "{arguments}");
        }
        client.cancel().await.expect("the client stops");
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_format_clause_is_refused_with_a_message_that_says_to_leave_it_out() {
        let client = client().await;
        for sql in [
            "SELECT 1 FORMAT CSV",
            "SELECT 1 FORMAT JSON",
            "SELECT 1 FORMAT TSV",
            "SELECT 1 FORMAT Pretty",
            "SELECT toUInt8(1) FORMAT RowBinary",
        ] {
            let (kind, message) = refusal(&query(&client, sql).await);
            assert_eq!(kind, "/problems/validation", "{sql}");
            assert!(
                message.contains("leave the FORMAT clause out"),
                "{sql}: {message}"
            );
        }
        client.cancel().await.expect("the client stops");
    }
}
