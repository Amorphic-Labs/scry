//! The metric tools: `list_metrics` answers as `GET /api/v0/metrics` does, and `query_metric` as
//! `GET /api/v0/metrics/{metric_id}` does, a page of series at a time.

use std::sync::Arc;

use axum::extract::State;
use chrono::{DateTime, Utc};
use rmcp::model::{JsonObject, Tool};
use scry_query::{
    BUCKETS_MAX, DEFAULT_PAGE_SIZE, MetricQuery, PAGE_SIZE_MAX, POINTS_MAX, QueryShape, Registry,
    TimeRange, TimeZone, TimeZones,
};
use scry_schema::MetricId;
use serde::Deserialize;
use serde_json::json;

use super::answer::{self, Answer, Listed, query_value};
use super::tools::{
    NoArguments, arguments, no_arguments, object, output_schema, read_only_hints, tool,
};
use crate::caller::Caller;
use crate::features::metric_app_path;
use crate::metrics::{
    self, Interface, MetricList, MetricPageAnswer, MetricRequest, MetricResponse, SortDirection,
};
use crate::monitors::ReadStatsBody;
use crate::{App, Problem, ProblemKind};

/// The name of the tool that lists the metrics.
pub(super) const LIST_METRICS: &str = "list_metrics";

/// The name of the tool that answers one metric.
pub(super) const QUERY_METRIC: &str = "query_metric";

/// `list_metrics`' description and arguments.
pub(super) fn list_metrics_tool(_registry: &Registry, _time_zones: &TimeZones) -> Tool {
    tool(
        LIST_METRICS,
        format!(
            "Lists every registry metric scry computes: its id, what it measures, its values and, \
             while they fit one answer, its dimensions (which `{QUERY_METRIC}` filters and groups \
             by), each with a description, and the time zones a bucketed query may cut its \
             buckets in; `cut` names the metrics whose dimensions it left out."
        ),
        no_arguments(),
        output_schema::<MetricList>(),
        read_only_hints(),
    )
}

/// Lists the metrics, as `GET /api/v0/metrics` does, the last metrics' dimensions giving way to
/// the answer budget, so no metric is dropped.
pub(super) async fn list_metrics(
    app: &Arc<App>,
    arguments_object: JsonObject,
) -> Result<Answer, Problem> {
    let NoArguments {} = arguments(arguments_object)?;
    let axum::Json(list) = metrics::list_metrics(State(Arc::clone(app))).await;
    Ok(Answer::new(
        &list,
        Listed::Detailed {
            key: "metrics",
            name: "id",
            detail: "dimensions",
            rest: "`GET /api/v0/metrics` lists them".to_owned(),
        },
    ))
}

/// `query_metric`'s description and arguments: `metric_id` names one of `registry`'s metrics,
/// and `time_zone` one of `time_zones`.
pub(super) fn query_metric_tool(registry: &Registry, time_zones: &TimeZones) -> Tool {
    let metric_ids: Vec<String> = registry.iter().map(|def| def.id.to_string()).collect();
    let zones: Vec<&str> = time_zones.iter().map(TimeZone::as_str).collect();
    let schema = json!({
        "type": "object",
        "properties": {
            "metric_id": {
                "type": "string",
                "enum": metric_ids,
                "description": format!("The metric, such as `scry.tokens`; `{LIST_METRICS}` describes each."),
            },
            "from": {
                "type": "string",
                "format": "date-time",
                "description": "The range's start, RFC 3339 with an offset; included.",
            },
            "to": {
                "type": "string",
                "format": "date-time",
                "description": "The range's end, RFC 3339 with an offset; excluded.",
            },
            "bucket": {
                "type": "string",
                "pattern": "^[0-9]+[mhdw]$",
                "description": format!(
                    "The span of each point: a count and a unit, `m`, `h`, `d` or `w` (`15m`, `1h`, `1d`, `1w`), in `time_zone`'s calendar; omit it for one total per series. A count of minutes divides an hour (1 to 30) and a count of hours divides a day (1 to 12). The range may hold at most {BUCKETS_MAX} buckets, counting a day as 24 hours and keeping three for the partial first and last buckets and a daylight-saving change, and a page at most {POINTS_MAX} points over its series."
                ),
            },
            "time_zone": {
                "type": "string",
                "enum": zones,
                "description": "The IANA time zone whose calendar cuts the buckets; the first listed when omitted. Only with `bucket`.",
            },
            "filter": {
                "type": "array",
                "items": { "type": "string", "pattern": "^[A-Za-z0-9_]+:" },
                "description": "Equality filters on the metric's dimensions, each `dimension:value`: one dimension's filters match any of their values, and every filtered dimension must match. A filter may name a dimension `group_by` drops.",
            },
            "group_by": {
                "type": "array",
                "items": { "type": "string", "pattern": "^[A-Za-z0-9_]+$" },
                "uniqueItems": true,
                "description": "The dimensions to keep; omit it to keep every one, and pass [] to compute the values over every group merged. A metric may require some.",
            },
            "count_table": { "type": "string", "description": "Pin a counted metric to the decimal table identifier of an earlier answer." },
            "table": {
                "type": "object",
                "properties": {
                    "order": { "type": "string", "description": "The value to order by." },
                    "direction": {
                        "type": "string",
                        "enum": ["ascending", "descending"],
                        "description": "Which end comes first; descending when omitted.",
                    },
                },
                "required": ["order"],
                "additionalProperties": false,
                "description": "Makes the answer a table: one row per group, ordered by one value. Takes no `bucket`.",
            },
            "limit": {
                "type": "integer",
                "minimum": 1,
                "maximum": PAGE_SIZE_MAX,
                "description": format!("How many series a page holds; {DEFAULT_PAGE_SIZE} when omitted. A page holds fewer when its points would pass {POINTS_MAX} or its answer the answer budget, and may still have a next page."),
            },
            "page_token": {
                "type": "string",
                "description": "Reads the next page: the `next_page_token` of the previous answer to the same arguments, `limit` aside. Omit it for the first page; the answer's `next_page_token` is null on the last.",
            },
        },
        "required": ["metric_id", "from", "to"],
        "additionalProperties": false,
    });
    tool(
        QUERY_METRIC,
        "Answers one registry metric over a time range: a page of series, one per group of the \
         kept dimensions, each a point per bucket, or one total per group without a bucket. \
         Pass the answer's `next_page_token` as `page_token` for the next page."
            .to_owned(),
        object(schema),
        output_schema::<MetricResponse>(),
        read_only_hints(),
    )
}

/// Answers a page of a metric, as `GET /api/v0/metrics/{metric_id}` does.
pub(super) async fn query_metric(
    app: &Arc<App>,
    caller: Caller,
    arguments_object: JsonObject,
) -> Result<Answer, Problem> {
    let mut request = metric_request(arguments_object, &app.time_zones)?;
    let app_path = metric_app_path(&request.metric)
        .map(|path| format!("{path}?{}", view_params(&request.query)));
    let MetricPageAnswer {
        response,
        read,
        usage,
    } = metrics::answer(app, caller, request.clone(), Interface::Mcp).await?;
    let read = read.map(ReadStatsBody::from);
    request.table = usage.map(|read| read.number);
    let mut answer = crate::normalize::run_off_workers(move || {
        Answer::new(&response, Listed::Series(request)).with_read(read)
    })
    .await;
    answer.usage = usage;
    Ok(match app_path {
        Some(path) => answer.with_app_path(path),
        None => answer,
    })
}

/// The web app's query parameters of `query`: its range, and its zone when it has buckets.
fn view_params(query: &MetricQuery) -> String {
    let range = answer::range_param(query.range);
    match &query.shape {
        QueryShape::Series { time_zone, .. } => {
            format!("{range}&zone={}", query_value(time_zone.as_str()))
        }
        QueryShape::Totals | QueryShape::Table(_) => range,
    }
}

/// `query_metric`'s arguments: the metric API's path and query parameters, with `filter` and
/// `group_by` lists and the table's `order` and `direction` one object.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MetricArguments {
    metric_id: String,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    bucket: Option<String>,
    time_zone: Option<String>,
    #[serde(default)]
    filter: Vec<String>,
    group_by: Option<Vec<String>>,
    count_table: Option<String>,
    table: Option<TableArguments>,
    limit: Option<u32>,
    page_token: Option<String>,
}

/// A metric query's table: the value it is ordered by and which end comes first.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TableArguments {
    order: String,
    direction: Option<SortDirection>,
}

/// The metric request of a `query_metric` call, or the problem of arguments that make none.
fn metric_request(
    arguments_object: JsonObject,
    time_zones: &TimeZones,
) -> Result<MetricRequest, Problem> {
    let MetricArguments {
        metric_id,
        from,
        to,
        bucket,
        time_zone,
        filter,
        group_by,
        count_table,
        table,
        limit,
        page_token,
    } = arguments(arguments_object)?;
    let metric: MetricId = metric_id.parse().map_err(|_| {
        Problem::detailed(
            ProblemKind::NotFound,
            format!("no metric has the id `{metric_id}`"),
        )
    })?;
    let range = TimeRange::new(from, to)?;
    let bucket = bucket.as_deref().map(metrics::parse_bucket).transpose()?;
    let time_zone = time_zone
        .as_deref()
        .map(|name| metrics::parse_time_zone(time_zones, name))
        .transpose()?;
    let table = match table {
        Some(TableArguments { order, direction }) => {
            let order = metrics::parse_value(Interface::Mcp.order(), &order)?;
            metrics::table_order(Some(order), direction)?
        }
        None => None,
    };
    let filters = filter
        .iter()
        .map(String::as_str)
        .map(metrics::parse_filter)
        .collect::<Result<_, _>>()?;
    let group_by = group_by
        .map(|names| {
            names
                .iter()
                .map(String::as_str)
                .map(metrics::parse_kept_dimension)
                .collect::<Result<_, _>>()
        })
        .transpose()?;
    let size = limit
        .map(metrics::page_size)
        .transpose()?
        .unwrap_or_default();
    let token = page_token
        .as_deref()
        .map(str::parse)
        .transpose()
        .map_err(|_| metrics::page_token_problem())?;
    let shape = metrics::query_shape(bucket, time_zone, table, time_zones, Interface::Mcp)?;
    let request = MetricRequest::new(metric, range, shape, filters, group_by, size, token)?;
    let number = count_table
        .as_deref()
        .map(metrics::parse_table)
        .transpose()?;
    request.with_table(number)
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;
    use rmcp::RoleClient;
    use rmcp::service::RunningService;
    use scry_platform::Principal;
    use scry_query::Page;
    use scry_schema::{SessionId, TenantId};
    use scry_store::test_util::{DedicatedDatabase, random, site_tenant, store_call_lines_on};
    use tracing_subscriber::fmt::format::FmtSpan;
    use uuid::Uuid;

    use super::*;
    use crate::mcp::tools::tests::{call, connect, insert_calls, problem, route_body};
    use crate::stored_tests::{Captured, app, app_reading, client_on, raw_client, send, tokens_id};

    /// The session of the calls these tests write, which name none: the `session_id` column's
    /// zero default.
    const NO_SESSION: SessionId = SessionId::from_bytes([0; 16]);

    /// The zones the tests' install lists.
    fn zones() -> TimeZones {
        scry_query::test_util::time_zones(&["UTC", "America/Los_Angeles"])
    }

    fn name(text: &str) -> scry_query::ColumnName {
        text.parse().expect("a plain identifier")
    }

    /// The query of a `scry.tokens` call with `arguments`, a JSON object literal.
    fn query_of(arguments: serde_json::Value) -> MetricQuery {
        let mut arguments = object(arguments);
        arguments.insert("metric_id".to_owned(), json!("scry.tokens"));
        let request = metric_request(arguments, &zones()).expect("the arguments parse");
        assert_eq!(request.metric, tokens_id());
        request.query
    }

    #[test]
    fn query_metric_takes_a_registry_metric_the_range_the_bucket_filters_and_a_page() {
        let registry = crate::features::registry().expect("unique ids");
        let tool = query_metric_tool(&registry, &zones());
        let schema = serde_json::Value::Object((*tool.input_schema).clone());
        let ids: Vec<String> = registry.iter().map(|def| def.id.to_string()).collect();
        assert!(ids.contains(&"scry.tokens".to_owned()));
        assert_eq!(schema["properties"]["metric_id"]["enum"], json!(ids));
        assert_eq!(
            schema["properties"]["limit"]["maximum"],
            json!(PAGE_SIZE_MAX)
        );
        assert_eq!(
            schema["properties"]["time_zone"]["enum"],
            json!(["UTC", "America/Los_Angeles"])
        );
        assert_eq!(schema["required"], json!(["metric_id", "from", "to"]));
        assert_eq!(schema["additionalProperties"], json!(false));
        let output = tool.output_schema.expect("an output schema");
        assert!(output["properties"]["series"].is_object(), "{output:?}");
        assert!(output["properties"]["cut"].is_object(), "{output:?}");
    }

    #[test]
    fn metric_arguments_parse_to_the_query_the_metric_route_builds() {
        let at = |text: &str| text.parse::<DateTime<Utc>>().expect("a valid time");
        let range = TimeRange::new(at("2025-12-31T22:00:00Z"), at("2026-01-02T00:00:00Z"))
            .expect("a valid range");
        let filter = |dimension: &str, value: &str| scry_query::DimensionFilter {
            dimension: name(dimension),
            value: value.to_owned(),
        };
        assert_eq!(
            query_of(json!({
                "from": "2026-01-01T00:00:00+02:00",
                "to": "2026-01-02T00:00:00Z",
                "bucket": "1h",
                "time_zone": "America/Los_Angeles",
                "filter": ["model:a:b", "harness:codex", "model:c"],
                "group_by": ["model"],
                "limit": 7,
            })),
            MetricQuery {
                range,
                shape: QueryShape::Series {
                    bucket: "1h".parse().expect("a bucket"),
                    time_zone: zones().get("America/Los_Angeles").expect("a known zone"),
                },
                group_by: Some(Box::new([name("model")])),
                filters: Box::new([
                    filter("model", "a:b"),
                    filter("harness", "codex"),
                    filter("model", "c"),
                ]),
                page: Page {
                    offset: 0,
                    size: scry_query::PageSize::new(7).expect("a valid size"),
                },
            }
        );

        let table = |table: serde_json::Value| {
            query_of(json!({
                "from": "2026-01-01T00:00:00+02:00",
                "to": "2026-01-02T00:00:00Z",
                "table": table,
            }))
        };
        let ordered = table(json!({ "order": "tokens" }));
        assert_eq!(ordered.group_by, None);
        assert_eq!(ordered.page, Page::default());
        assert_eq!(
            ordered.shape,
            QueryShape::Table(scry_query::TableOrder {
                value: name("tokens"),
                direction: scry_query::SortDirection::Descending,
            })
        );
        assert_eq!(
            table(json!({ "order": "tokens", "direction": "ascending" })).shape,
            QueryShape::Table(scry_query::TableOrder {
                value: name("tokens"),
                direction: scry_query::SortDirection::Ascending,
            })
        );
    }

    #[test]
    fn an_empty_group_by_keeps_no_dimension_and_an_absent_one_keeps_every_one() {
        let range = json!({ "from": "2026-01-01T00:00:00Z", "to": "2026-01-02T00:00:00Z" });
        assert_eq!(query_of(range.clone()).group_by, None);
        let mut merged = object(range);
        merged.insert("group_by".to_owned(), json!([]));
        assert_eq!(
            query_of(merged.into()).group_by,
            Some(Box::new([]) as Box<[scry_query::ColumnName]>)
        );
    }

    #[test]
    fn the_link_shows_the_range_and_a_bucketed_queries_zone() {
        let bucketed = query_of(json!({
            "from": "2026-01-01T00:00:00.5Z",
            "to": "2026-01-02T00:00:00Z",
            "bucket": "1h",
            "time_zone": "America/Los_Angeles",
        }));
        assert_eq!(
            view_params(&bucketed),
            "range=2026-01-01T00:00:00Z/2026-01-02T00:00:00Z&zone=America/Los_Angeles"
        );
        let totals =
            query_of(json!({ "from": "2026-01-01T00:00:00Z", "to": "2026-01-02T00:00:00Z" }));
        assert_eq!(
            view_params(&totals),
            "range=2026-01-01T00:00:00Z/2026-01-02T00:00:00Z"
        );
        // The web app takes no fractional second, so a fractional range rounds outward and
        // never links to an empty one.
        let fractional = query_of(json!({
            "from": "2026-01-01T00:00:00.100Z",
            "to": "2026-01-01T00:00:00.900Z",
        }));
        assert_eq!(
            view_params(&fractional),
            "range=2026-01-01T00:00:00Z/2026-01-01T00:00:01Z"
        );
        // URLSearchParams reads `Etc/GMT+12` as `Etc/GMT 12`, and `Etc/GMT%2B12` as the zone.
        let zones = scry_query::test_util::time_zones(&["UTC", "Etc/GMT+12"]);
        let arguments = object(json!({
            "metric_id": "scry.tokens",
            "from": "2026-01-01T00:00:00Z",
            "to": "2026-01-02T00:00:00Z",
            "bucket": "1h",
            "time_zone": "Etc/GMT+12",
        }));
        let request = metric_request(arguments, &zones).expect("the arguments parse");
        assert_eq!(
            view_params(&request.query),
            "range=2026-01-01T00:00:00Z/2026-01-02T00:00:00Z&zone=Etc/GMT%2B12"
        );
    }

    #[test]
    fn metric_arguments_that_dont_make_a_query_are_a_problem_naming_it() {
        let range = json!({
            "metric_id": "scry.tokens",
            "from": "2026-01-01T00:00:00Z",
            "to": "2026-01-02T00:00:00Z",
        });
        let with = |key: &str, value: serde_json::Value| {
            let mut arguments = object(range.clone());
            arguments.insert(key.to_owned(), value);
            arguments
        };
        let page_token =
            "`page_token` must be the `next_page_token` of an earlier answer to this query";
        for (arguments, kind, detail) in [
            (
                JsonObject::new(),
                "invalid-request",
                "the arguments don't parse: missing field `metric_id`",
            ),
            (
                with("metric_id", json!("not an id")),
                "not-found",
                "no metric has the id `not an id`",
            ),
            (
                with("filters", json!({ "model": "a" })),
                "invalid-request",
                "the arguments don't parse: unknown field `filters`, expected one of `metric_id`, `from`, `to`, `bucket`, `time_zone`, `filter`, `group_by`, `count_table`, `table`, `limit`, `page_token`",
            ),
            (
                with("bucket", json!("0h")),
                "invalid-request",
                "`bucket` must be a count and a unit, `m`, `h`, `d` or `w`, such as `1h`",
            ),
            (
                with("time_zone", json!("Mars/Olympus")),
                "invalid-request",
                "`time_zone` must be one of this install's time zones (`UTC`, `America/Los_Angeles`), not `Mars/Olympus`",
            ),
            (
                with("table", json!({ "order": "tokens", "limit": 5 })),
                "invalid-request",
                "the arguments don't parse: unknown field `limit`, expected `order` or `direction`",
            ),
            (
                with("limit", json!(1001)),
                "invalid-request",
                "`limit` must be a whole number from 1 to 1000",
            ),
            (
                with("page_token", json!("zz")),
                "invalid-request",
                page_token,
            ),
            (
                with("page_token", json!("0".repeat(32))),
                "invalid-request",
                page_token,
            ),
            (
                with("table", json!({ "order": "x y" })),
                "invalid-request",
                "`table.order` must name a value, a name of ASCII letters, digits and `_`, not `x y`",
            ),
            (
                with("filter", json!(["model"])),
                "invalid-request",
                "`filter` must be `dimension:value`",
            ),
            (
                with("time_zone", json!("UTC")),
                "invalid-request",
                "`time_zone` needs `bucket`",
            ),
            (
                with("from", json!("2026-01-03T00:00:00Z")),
                "invalid-request",
                "`to` must be after `from`",
            ),
            (
                {
                    let mut arguments = with("bucket", json!("1h"));
                    arguments.insert("table".to_owned(), json!({ "order": "tokens" }));
                    arguments
                },
                "invalid-request",
                "`table` takes no `bucket`",
            ),
            (
                with("table", json!({ "order": "tokens", "direction": "up" })),
                "invalid-request",
                "the arguments don't parse: unknown variant `up`, expected `ascending` or `descending`",
            ),
        ] {
            let problem = json!(
                metric_request(arguments, &zones()).expect_err("the arguments make no query")
            );
            assert_eq!(problem["type"], format!("/problems/{kind}"));
            assert_eq!(problem["detail"], detail);
        }
    }

    /// The status and JSON body of `GET /api/v0/metrics/scry.tokens?{query}` on `app`.
    async fn get_tokens(app: &Arc<App>, query: &str) -> (StatusCode, serde_json::Value) {
        let uri = format!("/api/v0/metrics/scry.tokens?{query}");
        let (status, _, body) = send(app, "GET", &uri, None).await;
        (status, body)
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn query_metric_answers_as_the_metric_route_and_links_to_its_page() {
        // The feature reader reads only the site's tenant; the model keeps other runs' rows out.
        let model = format!("test.m{:08x}", random() >> 96);
        let app = app(site_tenant()).await;
        let client = connect(Arc::clone(&app)).await;
        let mut args = json!({
            "metric_id": "scry.tokens",
            "from": "2026-01-01T00:00:00Z",
            "to": "2026-01-01T02:00:00Z",
            "bucket": "1h",
            "filter": ["kind:output", format!("model:{model}")],
        });
        let cold = call(&client, QUERY_METRIC, args.clone()).await;
        assert_eq!(problem(&cold)["status"], 503);
        insert_calls(*site_tenant().as_uuid(), &model, 7).await;
        insert_calls(Uuid::from_u128(random()), &model, 1000).await;
        store_call_lines_on(
            &raw_client(),
            site_tenant(),
            &[
                SessionId::from_bytes([1; 16]),
                SessionId::from_bytes([2; 16]),
            ],
        )
        .await;
        crate::stored_tests::count_calls(&app, &raw_client(), site_tenant()).await;
        let answer = call(&client, QUERY_METRIC, args.clone()).await;
        assert_eq!(answer.is_error, Some(false));
        let content = answer.structured_content.expect("an answer");
        let (status, routed) = get_tokens(
            &app,
            &format!(
                "from=2026-01-01T00:00:00Z&to=2026-01-01T02:00:00Z&bucket=1h\
                 &filter=kind:output&filter=model:{model}"
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(route_body(content.clone()), routed);
        // Only this tenant's calls, one series per harness, each call in its own hour and the
        // other hour filled with 0.
        let values: Vec<&serde_json::Value> = routed["series"]
            .as_array()
            .expect("a series list")
            .iter()
            .flat_map(|series| series["points"].as_array().expect("a point list"))
            .map(|point| &point["values"])
            .collect();
        assert_eq!(
            values,
            [&json!([0.0]), &json!([7.0]), &json!([7.0]), &json!([0.0])]
        );

        let base = content["app_url"].as_str().expect("a link");
        assert!(base.starts_with("http://127.0.0.1:"), "{base}");
        assert!(
            base.ends_with("/usage?range=2026-01-01T00:00:00Z/2026-01-01T02:00:00Z&zone=UTC"),
            "{base}"
        );
        let cost = &content["cost"];
        assert!(
            cost["rows_read"].as_u64().is_some_and(|rows| rows >= 2),
            "{cost}"
        );
        assert!(
            cost["bytes_read"].as_u64().is_some_and(|bytes| bytes > 0),
            "{cost}"
        );
        assert!(cost["elapsed_ms"].is_u64(), "{cost}");
        assert_eq!(content["cut"], serde_json::Value::Null);
        args["count_table"] = routed["table"].clone();
        app.counters
            .get(site_tenant())
            .expect("counter")
            .invalidate()
            .await;
        let gone = call(&client, QUERY_METRIC, args).await;
        assert_eq!(problem(&gone)["status"], 410);
        client.cancel().await.expect("the client stops");
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_metric_query_through_the_tool_runs_in_a_query_span() {
        let app = app(site_tenant()).await;
        crate::stored_tests::count_usage(&app, site_tenant()).await;
        let captured = Captured::default();
        let writer = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_span_events(FmtSpan::NEW)
            .with_writer(move || writer.clone())
            .finish();
        let traced = tracing::subscriber::set_default(subscriber);
        let arguments = object(json!({
            "metric_id": "scry.tokens",
            "from": "2026-01-01T00:00:00Z",
            "to": "2026-01-02T00:00:00Z",
        }));
        query_metric(&app, Caller(Principal::Local), arguments)
            .await
            .expect("answers the metric");
        drop(traced);
        let traces = String::from_utf8(captured.0.lock().expect("no writer panicked").clone())
            .expect("text");
        assert!(traces.contains("query{metric=scry.tokens}"), "{traces}");
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn list_metrics_answers_as_the_route() {
        let app = app(TenantId::from_uuid(Uuid::from_u128(random()))).await;
        let client = connect(Arc::clone(&app)).await;
        let answer = call(&client, LIST_METRICS, json!({})).await;
        let (_, _, routed) = send(&app, "GET", "/api/v0/metrics", None).await;
        let content = answer.structured_content.expect("an answer");
        // Every metric stays; past the budget, the last ones' dimensions give way.
        let cut = content["cut"].as_str().unwrap_or_default().to_owned();
        let mut expected = routed.clone();
        for metric in expected["metrics"].as_array_mut().expect("metrics") {
            if cut.contains(&format!("`{}`", metric["id"].as_str().expect("an id"))) {
                metric["dimensions"] = json!([]);
            }
        }
        assert_eq!(route_body(content.clone()), expected);
        assert!(
            cut.is_empty() || cut.ends_with("`GET /api/v0/metrics` lists them"),
            "{cut}"
        );
        assert_eq!(content["app_url"], serde_json::Value::Null);
        let refused = call(&client, LIST_METRICS, json!({ "x": 1 })).await;
        assert_eq!(problem(&refused)["type"], "/problems/invalid-request");
        client.cancel().await.expect("the client stops");
    }

    /// Reads every page of `arguments`, a `query_metric` call, and answers each page's
    /// series and cut.
    async fn read_pages(
        client: &RunningService<RoleClient, ()>,
        arguments: &serde_json::Value,
    ) -> Vec<(Vec<serde_json::Value>, serde_json::Value)> {
        let mut pages = Vec::new();
        let mut token: Option<String> = None;
        loop {
            assert!(pages.len() < 20, "more pages than expected");
            let mut page_arguments = arguments.clone();
            if let Some(token) = &token {
                page_arguments["page_token"] = json!(token);
            }
            let answer = call(client, QUERY_METRIC, page_arguments).await;
            let content = answer.structured_content.expect("an answer");
            pages.push((
                content["series"].as_array().expect("a series list").clone(),
                content["cut"].clone(),
            ));
            token = content["next_page_token"].as_str().map(str::to_owned);
            if token.is_none() {
                return pages;
            }
        }
    }

    // A page of 100 series of 100 minutes each is far past the answer budget: each answer keeps
    // the series that fit and its token reads on from the first it dropped, so the pages hold
    // every series once, in the route's order.
    #[tokio::test]
    #[ignore = "needs the services"]
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "ClickHouse placeholders, not format arguments"
    )]
    async fn a_page_past_the_budget_moves_its_last_series_to_the_next_page() {
        let database = DedicatedDatabase::new("points");
        let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
        let app = app_reading((*database).clone(), tenant).await;
        client_on(&database)
            .query(
                "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, served_model, output) \
                 SELECT {tenant:UUID}, toFixedString(unhex(leftPad(hex(number), 32, '0')), 16), \
                 '2026-01-01 00:10:00', 'codex.rollout', concat('m-', leftPad(toString(number), \
                 3, '0')), 1 FROM numbers(101)",
            )
            .param("tenant", tenant.to_string())
            .execute()
            .await
            .expect("inserts the calls");
        store_call_lines_on(&client_on(&database), tenant, &[NO_SESSION]).await;
        crate::stored_tests::count_calls(&app, &client_on(&database), tenant).await;
        let (status, whole) = get_tokens(
            &app,
            "from=2026-01-01T00:00:00Z&to=2026-01-01T01:40:00Z&bucket=1m",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(whole["series"].as_array().map(Vec::len), Some(100));

        let client = connect(Arc::clone(&app)).await;
        let pages = read_pages(
            &client,
            &json!({
                "metric_id": "scry.tokens",
                "from": "2026-01-01T00:00:00Z",
                "to": "2026-01-01T01:40:00Z",
                "bucket": "1m",
            }),
        )
        .await;
        let models: Vec<String> = pages
            .iter()
            .flat_map(|(series, _)| series)
            .map(|series| {
                series["dimensions"][0]
                    .as_str()
                    .expect("a model")
                    .to_owned()
            })
            .collect();
        let expected: Vec<String> = (0..101).map(|n| format!("m-{n:03}")).collect();
        assert_eq!(models, expected);
        assert!(pages.len() > 2, "{}", pages.len());
        let (first, cut) = &pages[0];
        assert_eq!(
            first[..],
            whole["series"].as_array().expect("series")[..first.len()]
        );
        assert_eq!(
            cut,
            &json!(format!(
                "kept {} of the page's 100 series to fit the 80000-byte answer budget; \
                 `next_page_token` reads the rest, and `filter` or `group_by` narrows the answer",
                first.len()
            ))
        );
        client.cancel().await.expect("the client stops");
    }

    // Seven models, read three series a page: the pages hold every series of the one-page
    // answer once, in its order, for a series, totals and a table, and the last has no token.
    #[tokio::test]
    #[ignore = "needs the services"]
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "ClickHouse placeholders, not format arguments"
    )]
    async fn the_pages_of_every_shape_hold_each_series_once_in_order() {
        let database = DedicatedDatabase::new("pages");
        let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
        let app = app_reading((*database).clone(), tenant).await;
        client_on(&database)
            .query(
                "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, served_model, output) \
                 SELECT {tenant:UUID}, toFixedString(unhex(leftPad(hex(number), 32, '0')), 16), \
                 '2026-01-01 00:10:00', 'codex.rollout', concat('m-', toString(number % 7)), \
                 number FROM numbers(14)",
            )
            .param("tenant", tenant.to_string())
            .execute()
            .await
            .expect("inserts the calls");
        store_call_lines_on(&client_on(&database), tenant, &[NO_SESSION]).await;
        crate::stored_tests::count_calls(&app, &client_on(&database), tenant).await;
        let range = "from=2026-01-01T00:00:00Z&to=2026-01-01T02:00:00Z";
        // Descending, the table's order is the reverse of the dimensions'.
        for shape in ["&bucket=1h", "", "&order=tokens&direction=descending"] {
            let (status, whole) = get_tokens(&app, &format!("{range}{shape}&limit=1000")).await;
            assert_eq!(status, StatusCode::OK, "{shape}");
            assert_eq!(whole["series"].as_array().map(Vec::len), Some(7), "{shape}");
            assert_eq!(whole["next_page_token"], serde_json::Value::Null, "{shape}");

            let mut series = Vec::new();
            let mut sizes = Vec::new();
            let mut token: Option<String> = None;
            loop {
                // Each page holds a series at least, so a page past the seventh repeats one.
                assert!(
                    sizes.len() < 7,
                    "{shape}: more pages than series, of sizes {sizes:?}"
                );
                let page_token = token.map_or_default(|t| format!("&page_token={t}"));
                let (status, page) =
                    get_tokens(&app, &format!("{range}{shape}&limit=3{page_token}")).await;
                assert_eq!(status, StatusCode::OK, "{shape}");
                let listed = page["series"].as_array().expect("a series list");
                sizes.push(listed.len());
                series.extend(listed.iter().cloned());
                token = page["next_page_token"].as_str().map(str::to_owned);
                if token.is_none() {
                    break;
                }
            }
            assert_eq!(sizes, [3, 3, 1], "{shape}");
            assert_eq!(json!(series), whole["series"], "{shape}");
        }

        // A merged series is one page, its empty buckets answered with no records.
        let (status, merged) = get_tokens(
            &app,
            &format!("{range}&bucket=1h&group_by=&filter=model:none&limit=1"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            merged["series"],
            json!([{
                "dimensions": [],
                "points": [
                    { "start": "2026-01-01T00:00:00Z", "samples": 0, "values": [0.0] },
                    { "start": "2026-01-01T01:00:00Z", "samples": 0, "values": [0.0] },
                ],
            }])
        );
        assert_eq!(merged["next_page_token"], serde_json::Value::Null);
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_token_of_another_query_is_refused_through_the_route_and_the_tool() {
        let app = app(TenantId::from_uuid(Uuid::from_u128(random()))).await;
        let token = MetricRequest {
            table: None,
            metric: tokens_id(),
            query: query_of(json!({
                "from": "2026-01-01T00:00:00Z",
                "to": "2026-01-01T16:40:00Z",
                "bucket": "1m",
            })),
        }
        .next_page_token(99);
        let other = "from=2026-01-01T00:00:00Z&to=2026-01-01T16:40:00Z&bucket=2m";
        let (status, routed) = get_tokens(&app, &format!("{other}&page_token={token}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let detail =
            "`page_token` must be the `next_page_token` of an earlier answer to this query";
        assert_eq!(routed["detail"], detail);
        let client = connect(app).await;
        let refused = call(
            &client,
            QUERY_METRIC,
            json!({
                "metric_id": "scry.tokens",
                "from": "2026-01-01T00:00:00Z",
                "to": "2026-01-01T16:40:00Z",
                "bucket": "2m",
                "page_token": token,
                "limit": 5,
            }),
        )
        .await;
        assert_eq!(problem(&refused)["detail"], detail);
        client.cancel().await.expect("the client stops");
    }
}
