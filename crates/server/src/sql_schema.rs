//! The tables and columns a query's SQL may read, those the site's reader user is granted, for
//! `POST /api/v0/query` and MCP's `query_sql`.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use scry_store::server::mcp::{ReadableColumn, ReadableTable};
use serde::Serialize;
use utoipa::ToSchema;

use crate::{App, Problem};

/// The tables a query's SQL may read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct SqlSchema {
    /// The tables and views, by name.
    pub(crate) tables: Vec<SqlTable>,
}

/// A table or view a query's SQL may read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct SqlTable {
    /// Its name, as the SQL writes it.
    pub(crate) name: String,
    /// Its ClickHouse engine, such as `ReplacingMergeTree` or `View`.
    pub(crate) engine: String,
    /// The columns its rows are sorted by, which a filter reads fastest; empty for a view.
    pub(crate) sorting_key: String,
    /// What it holds; absent when it has no comment, as a column's is.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub(crate) comment: Option<String>,
    /// Its columns, in the table's order.
    pub(crate) columns: Vec<SqlColumn>,
}

/// A column of a table a query's SQL may read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct SqlColumn {
    /// Its name, as the SQL writes it.
    pub(crate) name: String,
    /// Its ClickHouse type, such as `LowCardinality(String)`.
    pub(crate) r#type: String,
    /// What it holds; absent when it has no comment, which keeps the schema within MCP's answer
    /// budget, since most columns have none.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub(crate) comment: Option<String>,
}

/// Lists the tables and columns a query's SQL may read.
#[utoipa::path(
    get,
    path = "/api/v0/schema",
    tag = "monitors",
    responses(
        (status = 200, description = "The tables", body = SqlSchema),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn describe_schema(
    State(app): State<Arc<App>>,
) -> Result<Json<SqlSchema>, Problem> {
    let clickhouse = &app.stores.clickhouse;
    let tables = clickhouse.fetch_tables().await.map_err(Problem::internal)?;
    let columns = clickhouse
        .fetch_columns()
        .await
        .map_err(Problem::internal)?;
    Ok(Json(SqlSchema::new(tables, columns)))
}

impl SqlSchema {
    /// `tables`, each with its own of `columns`.
    fn new(tables: Vec<ReadableTable>, columns: Vec<ReadableColumn>) -> Self {
        let mut by_table: BTreeMap<String, Vec<SqlColumn>> = BTreeMap::new();
        for ReadableColumn {
            table,
            name,
            r#type,
            comment,
        } in columns
        {
            by_table.entry(table).or_default().push(SqlColumn {
                name,
                r#type,
                comment: (!comment.is_empty()).then_some(comment),
            });
        }
        let tables = tables
            .into_iter()
            .map(
                |ReadableTable {
                     name,
                     engine,
                     sorting_key,
                     mut comment,
                 }| {
                    if matches!(name.as_str(), "llm_usage_lines" | "llm_calls" | "llm_call_idle_gaps") {
                        comment.push_str(" Saved SQL and SQL monitors can miss calls that Usage recovers from a fork when its original is missing.");
                    }
                    SqlTable {
                    columns: by_table.remove(&name).unwrap_or_default(),
                    name,
                    engine,
                    sorting_key,
                    comment: (!comment.is_empty()).then_some(comment),
                    }
                },
            )
            .collect();
        Self { tables }
    }
}

#[cfg(test)]
mod tests {
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode};
    use scry_store::test_util::site_tenant;
    use tower::ServiceExt as _;

    use super::*;
    use crate::router;
    use crate::stored_tests::app;

    #[test]
    fn each_table_holds_its_own_columns_in_order() {
        let table = |name: &str| ReadableTable {
            name: name.to_owned(),
            engine: "MergeTree".to_owned(),
            sorting_key: "tenant_id, ts".to_owned(),
            comment: String::new(),
        };
        let column = |table: &str, name: &str| ReadableColumn {
            table: table.to_owned(),
            name: name.to_owned(),
            r#type: "String".to_owned(),
            comment: String::new(),
        };
        let schema = SqlSchema::new(
            vec![table("a"), table("b")],
            vec![column("a", "y"), column("a", "x"), column("b", "z")],
        );
        let names: Vec<(&str, Vec<&str>)> = schema
            .tables
            .iter()
            .map(|t| {
                (
                    t.name.as_str(),
                    t.columns.iter().map(|c| c.name.as_str()).collect(),
                )
            })
            .collect();
        assert_eq!(names, [("a", vec!["y", "x"]), ("b", vec!["z"])]);
    }

    #[test]
    fn the_sql_library_explains_why_the_same_range_can_cost_less() {
        let schema = SqlSchema::new(
            vec![ReadableTable {
                name: "llm_usage_lines".to_owned(),
                engine: "View".to_owned(),
                sorting_key: String::new(),
                comment: "Priced lines.".to_owned(),
            }],
            vec![],
        );
        let comment = schema.tables[0]
            .comment
            .as_ref()
            .expect("the view's description");
        assert!(comment.contains("Priced lines."));
        assert!(comment.contains("SQL monitors"));
        assert!(comment.contains("fork"));
        assert!(comment.contains("Usage"));
    }

    #[test]
    fn a_table_or_column_carries_its_comment_only_when_it_has_one() {
        let column = |name: &str, comment: &str| ReadableColumn {
            table: "a".to_owned(),
            name: name.to_owned(),
            r#type: "String".to_owned(),
            comment: comment.to_owned(),
        };
        let table = |name: &str, comment: &str| ReadableTable {
            name: name.to_owned(),
            engine: "MergeTree".to_owned(),
            sorting_key: "tenant_id".to_owned(),
            comment: comment.to_owned(),
        };
        let schema = SqlSchema::new(
            vec![table("a", "What a holds."), table("b", "")],
            vec![column("x", "What x holds."), column("y", "")],
        );
        let json = serde_json::to_value(&schema).expect("serializes");
        assert_eq!(
            json["tables"],
            serde_json::json!([
                {
                    "name": "a", "engine": "MergeTree", "sorting_key": "tenant_id",
                    "comment": "What a holds.",
                    "columns": [
                        { "name": "x", "type": "String", "comment": "What x holds." },
                        { "name": "y", "type": "String" },
                    ],
                },
                { "name": "b", "engine": "MergeTree", "sorting_key": "tenant_id", "columns": [] },
            ])
        );
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn the_schema_lists_the_granted_tables_with_their_columns_and_never_content() {
        let request = Request::get("/api/v0/schema")
            .body(Body::empty())
            .expect("a valid request");
        let response = router(app(site_tenant()).await)
            .oneshot(request)
            .await
            .expect("the router is infallible");
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("reads the body");
        let schema: serde_json::Value = serde_json::from_slice(&body).expect("JSON");
        let tables = schema["tables"].as_array().expect("a table list");
        let names: Vec<&str> = tables
            .iter()
            .map(|t| t["name"].as_str().expect("a name"))
            .collect();
        assert!(names.contains(&"core_llm_call"), "{names:?}");
        assert!(names.contains(&"monitor_runs"), "{names:?}");
        assert!(
            names
                .iter()
                .all(|n| !n.starts_with("raw_") && !n.starts_with("core_content_")),
            "{names:?}"
        );
        let llm_call = tables
            .iter()
            .find(|t| t["name"] == "core_llm_call")
            .expect("core_llm_call");
        assert!(
            llm_call["sorting_key"]
                .as_str()
                .is_some_and(|key| key.starts_with("tenant_id")),
            "{llm_call}"
        );
        let first = &llm_call["columns"][0];
        assert_eq!(first["name"], "tenant_id");
        assert_eq!(first["type"], "UUID");
    }
}
