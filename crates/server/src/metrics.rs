//! `GET /api/v0/metrics`, the metric registry the UI and MCP read, and
//! `GET /api/v0/metrics/{metric_id}`, one registry metric over a time range.

use std::collections::BTreeSet;
use std::fmt;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::str::FromStr;
use std::sync::Arc;

use axum::extract::{FromRef, FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use chrono::{DateTime, FixedOffset, SecondsFormat, Utc};
use scry_query::{
    BUCKETS_MAX, ColumnName, CompileError, Dimension, DimensionFilter, InvalidCalendarBucketError,
    MetricDef, MetricPage, MetricQuery, MetricRow, PAGE_SIZE_MAX, Page, PageSize, QueryShape,
    Registry, TableOrder, TimeRange, TimeZone, TimeZones,
};
use scry_schema::{MetricId, ReadStats};
use scry_store::PageRead;
use serde::de::IntoDeserializer as _;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::instrument;
use utoipa::{IntoParams, ToSchema};

pub(crate) mod counted;

use crate::caller::Caller;
use crate::counter::UsageRead;
use crate::normalize::run_off_workers;
use crate::problem::RangeNames;
use crate::{App, Problem, ProblemKind};

/// The query of a metric request, as the OpenAPI document describes it. The route parses it
/// with `MetricRequest`, which reads repeated `filter` and `group_by` keys; a test keeps these
/// fields and [`QueryParam`] in step.
#[derive(Clone, Debug, PartialEq, Eq, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct MetricParams {
    /// Pin a counted metric to this decimal table identifier.
    pub(crate) table: Option<String>,
    /// The range's start, RFC 3339 with an offset; included.
    pub(crate) from: DateTime<FixedOffset>,
    /// The range's end, RFC 3339 with an offset; excluded.
    pub(crate) to: DateTime<FixedOffset>,
    /// The span of each point: a count and a unit, `m`, `h`, `d` or `w` (`15m`, `1h`, `1d`,
    /// `1w`), in `time_zone`'s calendar. A day starts at local midnight and a week on Monday.
    /// Absent for one total per series.
    #[param(pattern = "^[0-9]+[mhdw]$")]
    pub(crate) bucket: Option<String>,
    /// The IANA time zone whose calendar cuts the buckets, such as `America/Los_Angeles`: one of
    /// the install's, which `GET /api/v0/metrics` lists, and the list's first when absent.
    pub(crate) time_zone: Option<String>,
    /// Equality filters on the metric's dimensions, each `dimension:value`: one dimension's
    /// filters match any of their values, and every filtered dimension must match. A filter may
    /// name a dimension `group_by` drops.
    #[param(required = false)]
    pub(crate) filter: Vec<String>,
    /// The dimensions to keep, one per `group_by`: absent keeps every one, and one empty
    /// `group_by=` keeps none, so the values are computed over every group merged.
    #[param(required = false)]
    pub(crate) group_by: Vec<String>,
    /// A value to order a table by: the query then returns one row per group, largest first by
    /// default, and takes no `bucket`.
    pub(crate) order: Option<String>,
    /// Which end of `order` comes first; descending when absent. Only with `order`.
    #[param(inline)]
    pub(crate) direction: Option<SortDirection>,
    /// How many series a page holds, 1 to 1000; 100 when absent. A bucketed answer's page holds
    /// fewer when its series' points would pass 100,000, and may still have a next page.
    #[param(minimum = 1, maximum = 1000)]
    pub(crate) limit: Option<u32>,
    /// The `next_page_token` of the previous page's answer to this query; absent for the first
    /// page. `limit` may change between pages.
    pub(crate) page_token: Option<String>,
}

/// Which end of a table's order comes first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SortDirection {
    /// Smallest first.
    Ascending,
    /// Largest first.
    Descending,
}

impl From<SortDirection> for scry_query::SortDirection {
    fn from(direction: SortDirection) -> Self {
        match direction {
            SortDirection::Ascending => Self::Ascending,
            SortDirection::Descending => Self::Descending,
        }
    }
}

/// What a value counts, for display only: how it combines is its `is_additive` flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MetricUnit {
    /// Model tokens.
    Tokens,
    /// Tokens per second.
    TokensPerSecond,
    /// US dollars, in billionths.
    NanoUsd,
    /// Milliseconds.
    Milliseconds,
    /// Seconds.
    Seconds,
    /// Hours.
    Hours,
    /// A share of a whole, 0 to 1 (`0.45` is 45%).
    Ratio,
    /// A plain factor, such as attempts per call (`1.08`).
    Multiple,
    /// Percent, 0 to 100.
    Percent,
    /// A count of things.
    Count,
    /// An instant, as seconds since the Unix epoch.
    UnixSeconds,
    /// A size in bytes, which the app shows in binary units (KiB, MiB).
    Bytes,
}

impl From<scry_query::MetricUnit> for MetricUnit {
    fn from(unit: scry_query::MetricUnit) -> Self {
        match unit {
            scry_query::MetricUnit::Tokens => Self::Tokens,
            scry_query::MetricUnit::TokensPerSecond => Self::TokensPerSecond,
            scry_query::MetricUnit::NanoUsd => Self::NanoUsd,
            scry_query::MetricUnit::Milliseconds => Self::Milliseconds,
            scry_query::MetricUnit::Seconds => Self::Seconds,
            scry_query::MetricUnit::Hours => Self::Hours,
            scry_query::MetricUnit::Ratio => Self::Ratio,
            scry_query::MetricUnit::Multiple => Self::Multiple,
            scry_query::MetricUnit::Percent => Self::Percent,
            scry_query::MetricUnit::Count => Self::Count,
            scry_query::MetricUnit::UnixSeconds => Self::UnixSeconds,
            scry_query::MetricUnit::Bytes => Self::Bytes,
        }
    }
}

/// One named value a metric computes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct MetricValue {
    /// Its name, which `order` takes.
    pub(crate) name: String,
    /// What it counts.
    pub(crate) unit: MetricUnit,
    /// Whether it adds up across dimensions and buckets: true for sums and record counts, false
    /// for distinct counts, quantiles, ratios and latest readings, which a chart never stacks or
    /// sums.
    pub(crate) is_additive: bool,
    /// What it is in a bucket with no samples, so a chart knows whether a missing point means 0.
    pub(crate) empty_bucket: EmptyBucket,
    /// What it is, naming its aggregate, such as `p95 of request duration over calls`.
    pub(crate) description: String,
}

/// What a value is in a bucket with no samples, by the kind of value it is, whether or not it
/// adds up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EmptyBucket {
    /// 0: a sum, or a count of records or of distinct samples.
    Zero,
    /// Null: a quantile, a ratio or a latest reading.
    Gap,
}

impl From<&scry_query::MetricValue> for MetricValue {
    fn from(value: &scry_query::MetricValue) -> Self {
        Self {
            name: value.name.to_string(),
            unit: value.unit.into(),
            is_additive: value.is_additive,
            empty_bucket: value.empty_bucket.into(),
            description: value.description.to_string(),
        }
    }
}

impl From<scry_query::EmptyBucket> for EmptyBucket {
    fn from(empty_bucket: scry_query::EmptyBucket) -> Self {
        match empty_bucket {
            scry_query::EmptyBucket::Zero => Self::Zero,
            scry_query::EmptyBucket::Gap => Self::Gap,
        }
    }
}

/// One point's span: `count` calendar units in `time_zone`'s calendar.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct CalendarBucket {
    /// How many units one point spans.
    #[schema(minimum = 1)]
    pub(crate) count: u32,
    /// The calendar unit.
    pub(crate) unit: BucketUnit,
    /// The IANA time zone whose calendar cut the buckets, such as `America/Los_Angeles`.
    pub(crate) time_zone: String,
}

/// The calendar unit of a bucket.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BucketUnit {
    /// A minute.
    Minute,
    /// An hour.
    Hour,
    /// A day, from local midnight: 23 to 25 hours across a daylight-saving change.
    Day,
    /// A week, from Monday's local midnight.
    Week,
}

impl From<scry_query::BucketUnit> for BucketUnit {
    fn from(unit: scry_query::BucketUnit) -> Self {
        match unit {
            scry_query::BucketUnit::Minute => Self::Minute,
            scry_query::BucketUnit::Hour => Self::Hour,
            scry_query::BucketUnit::Day => Self::Day,
            scry_query::BucketUnit::Week => Self::Week,
        }
    }
}

impl CalendarBucket {
    /// `bucket` as cut in `time_zone`.
    fn new(bucket: scry_query::CalendarBucket, time_zone: &TimeZone) -> Self {
        Self {
            count: bucket.count().get(),
            unit: bucket.unit().into(),
            time_zone: time_zone.as_str().to_owned(),
        }
    }
}

/// A metric's answer: one series per combination of the kept dimensions' values.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct MetricResponse {
    /// Decimal table identifier for a counted metric. Pass it back on later pages.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) table: Option<String>,
    /// The metric's id.
    pub(crate) metric: String,
    /// The range's start.
    pub(crate) from: DateTime<Utc>,
    /// The range's end, excluded.
    pub(crate) to: DateTime<Utc>,
    /// The span of each point and the zone that cut it; null for one total per series.
    #[schema(required = true)]
    pub(crate) bucket: Option<CalendarBucket>,
    /// The kept dimensions' names, in the order each series lists its values.
    pub(crate) dimensions: Vec<String>,
    /// The values, in the order each point lists them.
    pub(crate) values: Vec<MetricValue>,
    /// The page's series: by their dimension values, or for a table in the table's order.
    pub(crate) series: Vec<MetricSeries>,
    /// The next page's token, which `page_token` takes; null on the last page.
    #[schema(required = true)]
    pub(crate) next_page_token: Option<String>,
}

/// The points of one combination of the kept dimensions' values.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct MetricSeries {
    /// The dimension values, in the order of `dimensions`; null where unknown.
    pub(crate) dimensions: Vec<Option<String>>,
    /// The points, by time: one per bucket of the range, or one for totals and tables.
    pub(crate) points: Vec<MetricPoint>,
    /// Usage in the range whose local day is unknown. Excluded from the dated points.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) undated: Option<UndatedUsage>,
}

/// The part of a counted series that cannot be assigned to a calendar bucket.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct UndatedUsage {
    /// Number of contributing samples.
    pub(crate) samples: u64,
    /// Values computed over the undated samples alone, in the metric's value order.
    pub(crate) values: Vec<Option<f64>>,
}

/// One point.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct MetricPoint {
    /// The bucket's start, or the range's start for totals. A day or week starts at local
    /// midnight, so the first may fall before the range's start.
    pub(crate) start: DateTime<Utc>,
    /// How many distinct samples (calls, tool calls, readings) the values were computed from.
    pub(crate) samples: u64,
    /// The values, in the order of `values`: with no samples, 0 for a value whose `empty_bucket` is
    /// `zero` and null for a `gap`. Integers are exact below 2^53.
    pub(crate) values: Vec<Option<f64>>,
}

/// Every metric the registry holds, and the time zones a query of one may name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct MetricList {
    /// The metrics, by id.
    pub(crate) metrics: Vec<MetricInfo>,
    /// The IANA time zones a metric query's `time_zone` may name, in the install's order; a
    /// query that names none takes the first.
    #[schema(min_items = 1)]
    pub(crate) time_zones: Vec<String>,
}

impl MetricList {
    /// The metrics of `registry`, by id, and `time_zones`, in order.
    pub(crate) fn new(registry: &Registry, time_zones: &TimeZones) -> Self {
        Self {
            metrics: registry.iter().map(MetricInfo::from).collect(),
            time_zones: time_zones
                .iter()
                .map(|zone| zone.as_str().to_owned())
                .collect(),
        }
    }
}

/// One registry metric, as a chart, a monitor or an MCP tool describes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct MetricInfo {
    /// Its id, such as `scry.tokens`.
    pub(crate) id: String,
    /// What it measures.
    pub(crate) description: String,
    /// The dimensions its series are grouped by, in output order.
    pub(crate) dimensions: Vec<DimensionInfo>,
    /// The values it computes, in output order.
    pub(crate) values: Vec<MetricValue>,
}

impl From<&MetricDef> for MetricInfo {
    fn from(def: &MetricDef) -> Self {
        Self {
            id: def.id.to_string(),
            description: def.description.to_string(),
            dimensions: def.dimensions.iter().map(DimensionInfo::from).collect(),
            values: def.values.iter().map(MetricValue::from).collect(),
        }
    }
}

/// One dimension of a metric.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct DimensionInfo {
    /// Its name, which filters and `group_by` use.
    pub(crate) name: String,
    /// What it is.
    pub(crate) description: String,
    /// How sensitive its values are.
    pub(crate) class: DataClass,
    /// Whether every query, and so every monitor, must keep it, as spend keeps its billing kind.
    pub(crate) is_required: bool,
}

impl From<&Dimension> for DimensionInfo {
    fn from(dimension: &Dimension) -> Self {
        Self {
            name: dimension.name.to_string(),
            description: dimension.description.to_string(),
            class: dimension.class.into(),
            is_required: dimension.is_required,
        }
    }
}

/// How sensitive a field is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DataClass {
    /// Counts, times, ids and names that identify no person.
    Meta,
    /// Names a person, host, path or account.
    Identity,
    /// Prompts, responses, tool input and output, bodies.
    Content,
    /// A credential.
    Secret,
}

impl From<scry_schema::DataClass> for DataClass {
    fn from(class: scry_schema::DataClass) -> Self {
        match class {
            scry_schema::DataClass::Meta => Self::Meta,
            scry_schema::DataClass::Identity => Self::Identity,
            scry_schema::DataClass::Content => Self::Content,
            scry_schema::DataClass::Secret => Self::Secret,
        }
    }
}

/// Lists every registry metric, and the time zones a query of one may name.
#[utoipa::path(
    get,
    path = "/api/v0/metrics",
    responses(
        (status = 200, description = "The registry", body = MetricList),
    )
)]
pub(crate) async fn list_metrics(State(app): State<Arc<App>>) -> axum::Json<MetricList> {
    axum::Json(MetricList::new(&app.registry, &app.time_zones))
}

/// Answers one registry metric over `[from, to)`.
#[utoipa::path(
    get,
    path = "/api/v0/metrics/{metric_id}",
    params(("metric_id" = String, Path, description = "The metric's id, such as `scry.tokens`"), MetricParams),
    responses(
        (status = 200, description = "A page of the metric's series", body = MetricResponse),
        (status = 400, description = "A parameter doesn't parse or doesn't fit the metric", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No metric has this id", body = Problem, content_type = "application/problem+json"),
        (status = 410, description = "This count is gone. Read the latest and refresh the view.", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "The count is loading or readers are busy. Retry after `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn metric(
    State(app): State<Arc<App>>,
    caller: Caller,
    request: MetricRequest,
) -> Result<axum::response::Response, Problem> {
    let answer = answer(&app, caller, request, Interface::Api).await?;
    counted::json(&app, answer.usage, answer.response).await
}

/// The interface a metric query arrives through, which names its parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Interface {
    /// `GET /api/v0/metrics/{metric_id}`.
    Api,
    /// MCP's `query_metric`.
    Mcp,
}

impl Interface {
    /// What it calls the table's order.
    const fn table(self) -> &'static str {
        match self {
            Self::Api => QueryParam::Order.as_str(),
            Self::Mcp => "table",
        }
    }

    /// What it calls the value a table is ordered by.
    pub(crate) const fn order(self) -> &'static str {
        match self {
            Self::Api => QueryParam::Order.as_str(),
            Self::Mcp => "table.order",
        }
    }
}

/// A page of a metric's answer and what ClickHouse read for it.
pub(crate) struct MetricPageAnswer {
    pub(crate) usage: Option<UsageRead>,
    /// The page, as the metric route answers it.
    pub(crate) response: MetricResponse,
    /// What ClickHouse reported reading; `None` when it reported nothing.
    pub(crate) read: Option<ReadStats>,
}

/// Answers one registry metric for `caller`, with the problems worded as `interface` names its
/// parameters.
#[instrument(name = "query", skip_all, fields(metric = %request.metric))]
pub(crate) async fn answer(
    app: &App,
    caller: Caller,
    request: MetricRequest,
    interface: Interface,
) -> Result<MetricPageAnswer, Problem> {
    let MetricRequest {
        metric,
        query,
        table,
    } = request;
    let def = app.registry.get(&metric).ok_or_else(|| {
        Problem::detailed(
            ProblemKind::NotFound,
            format!("no metric has the id `{metric}`"),
        )
    })?;
    let tenant = app.reader_tenant(caller).await?;
    let problem = |err| compile_problem(&err, &query.shape, interface, RangeNames::RANGE);
    let (PageRead { page, read }, usage) = match def.source {
        scry_query::MetricSource::Counted(_) => {
            let limit = def.series_limit(&query).map_err(problem)?;
            let (page, usage) = counted::metric(app, tenant, table, def, &query, limit).await?;
            (page, Some(usage))
        }
        scry_query::MetricSource::Sql(_) => {
            if table.is_some() {
                return Err(invalid("only counted metrics take a table number".into()));
            }
            let compiled = def.compile(&query).map_err(problem)?;
            (
                app.stores
                    .clickhouse
                    .fetch_page(&compiled)
                    .await
                    .map_err(Problem::internal)?,
                None,
            )
        }
    };
    let def = def.clone();
    let response = run_off_workers(move || {
        MetricResponse::new(&def, &query, page, usage.map(|read| read.number))
    })
    .await;
    Ok(MetricPageAnswer {
        usage,
        response,
        read,
    })
}

/// The 400 problem a query of `shape` the definition refused answers with, naming the parameter
/// at fault as `interface` spells it, and the range's as `range` names them.
pub(crate) fn compile_problem(
    err: &CompileError,
    shape: &QueryShape,
    interface: Interface,
    range: RangeNames,
) -> Problem {
    let detail = match err {
        CompileError::NoSql => err.to_string(),
        CompileError::RangeOutsideCalendar { earliest, latest } => {
            let bucket = match shape {
                QueryShape::Series { .. } => " for this `bucket`",
                QueryShape::Totals | QueryShape::Table(_) => "",
            };
            let RangeNames { from, to } = range;
            format!(
                "`{from}` must be at or after {} and `{to}` at or before {}{bucket}",
                earliest.to_rfc3339_opts(SecondsFormat::Secs, true),
                latest.to_rfc3339_opts(SecondsFormat::Secs, true)
            )
        }
        CompileError::BucketWiderThanCalendar => {
            "`bucket` is wider than the calendar from 1970 to 2106 holds".to_owned()
        }
        CompileError::TooManyBuckets => {
            let RangeNames { from, to } = range;
            format!(
                "`bucket` cuts the range from `{from}` to `{to}` into more than {BUCKETS_MAX} \
                 buckets: widen the bucket or narrow the range"
            )
        }
        CompileError::UnknownFilterDimension { metric, dimension } => format!(
            "`{}` names `{dimension}`, but metric `{metric}` has no such dimension",
            QueryParam::Filter.as_str()
        ),
        CompileError::UnknownGroupByDimension { metric, dimension } => format!(
            "`{}` names `{dimension}`, but metric `{metric}` has no such dimension",
            QueryParam::GroupBy.as_str()
        ),
        CompileError::RequiredDimensionDropped { metric, dimension } => format!(
            "`{}` drops the dimension `{dimension}`, which metric `{metric}` requires",
            QueryParam::GroupBy.as_str()
        ),
        CompileError::UnknownValue { metric, value } => format!(
            "`{}` names `{value}`, but metric `{metric}` has no such value",
            interface.order()
        ),
    };
    invalid(detail)
}

impl MetricResponse {
    /// The answer of `page`, a page of `query`'s answer: consecutive rows with equal dimensions
    /// form one series, and the page after it makes the token.
    pub(crate) fn new(
        def: &MetricDef,
        query: &MetricQuery,
        page: MetricPage,
        table: Option<u64>,
    ) -> Self {
        let MetricPage {
            rows,
            next,
            undated,
        } = page;
        let mut undated = undated.into_iter().peekable();
        let mut series: Vec<MetricSeries> = Vec::new();
        for MetricRow {
            start,
            dimensions,
            samples,
            values,
        } in rows
        {
            let point = MetricPoint {
                start,
                samples,
                values: values.into_vec(),
            };
            match series.last_mut() {
                Some(last) if *last.dimensions == *dimensions => last.points.push(point),
                _ => series.push(MetricSeries {
                    undated: undated
                        .next_if(|row| row.dimensions == dimensions)
                        .map(|row| UndatedUsage {
                            samples: row.samples,
                            values: row.values.into_vec(),
                        }),
                    dimensions: dimensions.into_vec(),
                    points: vec![point],
                }),
            }
        }
        let next_page_token = next.map(|next| {
            PageToken::new(&def.id, query, next.offset)
                .with_table(table)
                .to_string()
        });
        let bucket = match &query.shape {
            QueryShape::Series { bucket, time_zone } => {
                Some(CalendarBucket::new(*bucket, time_zone))
            }
            QueryShape::Totals | QueryShape::Table(_) => None,
        };
        Self {
            table: table.map(|n| n.to_string()),
            metric: def.id.to_string(),
            from: query.range.start(),
            to: query.range.end(),
            bucket,
            dimensions: def
                .kept_dimensions(query)
                .map(|d| d.name.to_string())
                .collect(),
            values: def.values.iter().map(MetricValue::from).collect(),
            series,
            next_page_token,
        }
    }
}

/// The offset and query hash, then the count number for a counted page. All
/// three travel as hex digits so a page token needs no URL encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PageToken {
    /// How many series come before the page.
    pub(crate) offset: u64,
    /// The hash of the query it pages, [`query_hash`].
    pub(crate) query_hash: u64,
    pub(crate) table: Option<u64>,
}

impl PageToken {
    /// The token of the page `offset` series into `query`'s answer, from `metric`.
    fn new(metric: &MetricId, query: &MetricQuery, offset: u64) -> Self {
        Self {
            offset,
            query_hash: query_hash(metric, query),
            table: None,
        }
    }

    const fn with_table(mut self, table: Option<u64>) -> Self {
        self.table = table;
        self
    }
}

impl fmt::Display for PageToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x}{:016x}", self.offset, self.query_hash)?;
        if let Some(table) = self.table {
            write!(f, "{table:016x}")?;
        }
        Ok(())
    }
}

/// A page token with the wrong length or alphabet.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("a page token is 32 or 48 hex digits")]
pub(crate) struct InvalidPageTokenError;

impl FromStr for PageToken {
    type Err = InvalidPageTokenError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        // `u64::from_str_radix` takes a leading `+`, which a token doesn't.
        if !matches!(value.len(), 32 | 48) || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(InvalidPageTokenError);
        }
        let (offset, rest) = value.split_at(16);
        let (query_hash, table) = rest.split_at(16);
        let half = |digits| u64::from_str_radix(digits, 16).expect("16 hex digits fit a u64");
        Ok(Self {
            offset: half(offset),
            query_hash: half(query_hash),
            table: (!table.is_empty()).then(|| half(table)),
        })
    }
}

/// A hash of `query` to `metric` without its page, so `limit` may change between pages.
fn query_hash(metric: &MetricId, query: &MetricQuery) -> u64 {
    let MetricQuery {
        range,
        shape,
        filters,
        group_by,
        page: _,
    } = query;
    // Compile matches the filters and keeps the `group_by` dimensions as sets, so the hash
    // covers them as sets: a reordered or repeated filter or name asks the same query.
    let filters: BTreeSet<(&ColumnName, &str)> = filters
        .iter()
        .map(|filter| (&filter.dimension, &*filter.value))
        .collect();
    let group_by: Option<BTreeSet<&ColumnName>> =
        group_by.as_deref().map(|names| names.iter().collect());
    // `DefaultHasher::new` hashes alike only within one build, so a token holds within one
    // server build.
    let mut hasher = DefaultHasher::new();
    (metric, range, shape, filters, group_by).hash(&mut hasher);
    hasher.finish()
}

/// The problem for a page token that doesn't parse or was made for another query.
pub(crate) fn page_token_problem() -> Problem {
    invalid(
        "`page_token` must be the `next_page_token` of an earlier answer to this query".to_owned(),
    )
}

/// The zone `name` names, refused unless the install lists it, with a problem naming those it
/// does.
pub(crate) fn parse_time_zone(time_zones: &TimeZones, name: &str) -> Result<TimeZone, Problem> {
    time_zones.get(name).ok_or_else(|| {
        let listed = time_zones
            .iter()
            .map(|zone| format!("`{}`", zone.as_str()))
            .collect::<Vec<_>>()
            .join(", ");
        invalid(format!(
            "`time_zone` must be one of this install's time zones ({listed}), not `{name}`"
        ))
    })
}

/// The zone `name` names, as [`parse_time_zone`] reads it; the install's first without one.
pub(crate) fn time_zone_or_first(
    time_zones: &TimeZones,
    name: Option<&str>,
) -> Result<TimeZone, Problem> {
    match name {
        Some(name) => parse_time_zone(time_zones, name),
        None => Ok(time_zones.first().clone()),
    }
}

/// The zones a metric query may name, as the metric route's extractor reads them from the
/// router's state.
#[derive(Clone, Debug)]
pub(crate) struct ConfiguredTimeZones(pub(crate) Arc<TimeZones>);

impl FromRef<Arc<App>> for ConfiguredTimeZones {
    fn from_ref(app: &Arc<App>) -> Self {
        Self(Arc::clone(&app.time_zones))
    }
}

/// A metric request, parsed where it enters: the path's metric id and the query string. Every
/// rejection is an invalid-request [`Problem`] whose detail names the parameter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MetricRequest {
    /// The requested count, or the latest when absent.
    pub(crate) table: Option<u64>,
    /// The metric to answer.
    pub(crate) metric: MetricId,
    /// The question to it.
    pub(crate) query: MetricQuery,
}

impl MetricRequest {
    /// The query of these parts to `metric`, its page of `size` series starting where `token`
    /// says, or at the first series without one; a token made for another query is refused.
    pub(crate) fn new(
        metric: MetricId,
        range: TimeRange,
        shape: QueryShape,
        filters: Box<[DimensionFilter]>,
        group_by: Option<Box<[ColumnName]>>,
        size: PageSize,
        token: Option<PageToken>,
    ) -> Result<Self, Problem> {
        let query = MetricQuery {
            range,
            shape,
            filters,
            group_by,
            page: Page {
                offset: token.map_or(0, |token| token.offset),
                size,
            },
        };
        if token.is_some_and(|token| token.query_hash != query_hash(&metric, &query)) {
            return Err(page_token_problem());
        }
        Ok(Self {
            metric,
            query,
            table: token.and_then(|token| token.table),
        })
    }

    /// A caller can repeat the table explicitly but cannot change it between pages.
    pub(crate) fn with_table(mut self, table: Option<u64>) -> Result<Self, Problem> {
        if self.table.is_some() && table.is_some() && table != self.table {
            return Err(page_token_problem());
        }
        self.table = self.table.or(table);
        Ok(self)
    }

    /// The `next_page_token` of this request's page cut to its first `kept` series: the token
    /// of the page that starts at the first series it dropped.
    pub(crate) fn next_page_token(&self, kept: usize) -> String {
        let kept = u64::try_from(kept).expect("a page's series count fits u64");
        PageToken::new(&self.metric, &self.query, self.query.page.offset + kept)
            .with_table(self.table)
            .to_string()
    }
}

impl<S: Send + Sync> FromRequestParts<S> for MetricRequest
where
    ConfiguredTimeZones: FromRef<S>,
{
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Problem> {
        let metric_id_error =
            || invalid("`metric_id` must be a metric id such as `scry.tokens`".to_owned());
        let Path(metric_id) = Path::<String>::from_request_parts(parts, state)
            .await
            .map_err(|_| metric_id_error())?;
        let metric = metric_id.parse().map_err(|_| metric_id_error())?;
        // A sequence of pairs keeps every repeated `filter` and `group_by` key.
        let Query(pairs) = Query::<Vec<(String, String)>>::try_from_uri(&parts.uri)
            .map_err(|_| invalid("the query string doesn't parse".to_owned()))?;
        parse_request(metric, pairs, &ConfiguredTimeZones::from_ref(state).0)
    }
}

/// A query parameter the metric route accepts: the one list of keys the parser reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QueryParam {
    Table,
    From,
    To,
    Bucket,
    TimeZone,
    Filter,
    GroupBy,
    Order,
    Direction,
    Limit,
    PageToken,
}

impl QueryParam {
    const ALL: [Self; 11] = [
        Self::Table,
        Self::From,
        Self::To,
        Self::Bucket,
        Self::TimeZone,
        Self::Filter,
        Self::GroupBy,
        Self::Order,
        Self::Direction,
        Self::Limit,
        Self::PageToken,
    ];

    const fn as_str(self) -> &'static str {
        match self {
            Self::Table => "table",
            Self::From => "from",
            Self::To => "to",
            Self::Bucket => "bucket",
            Self::TimeZone => "time_zone",
            Self::Filter => "filter",
            Self::GroupBy => "group_by",
            Self::Order => "order",
            Self::Direction => "direction",
            Self::Limit => "limit",
            Self::PageToken => "page_token",
        }
    }

    fn parse(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|param| param.as_str() == key)
    }
}

/// Parses the query string's pairs to `metric`: `from` and `to` once each, any number of
/// `filter`s and `group_by`s, and every other parameter at most once; any other key is refused,
/// and so is `direction` without `order`.
fn parse_request(
    metric: MetricId,
    pairs: Vec<(String, String)>,
    time_zones: &TimeZones,
) -> Result<MetricRequest, Problem> {
    let mut number = None;
    let (mut from, mut to, mut bucket, mut time_zone) = (None, None, None, None);
    let (mut order, mut direction, mut limit, mut page_token) = (None, None, None, None);
    let (mut filters, mut group_by) = (Vec::new(), Vec::new());
    for (key, value) in pairs {
        let Some(param) = QueryParam::parse(&key) else {
            return Err(invalid(format!("unknown parameter `{key}`")));
        };
        let name = param.as_str();
        match param {
            QueryParam::Table => set_once(&mut number, name, parse_table(&value)?)?,
            QueryParam::From => set_once(&mut from, name, parse_instant(name, &value)?)?,
            QueryParam::To => set_once(&mut to, name, parse_instant(name, &value)?)?,
            QueryParam::Bucket => set_once(&mut bucket, name, parse_bucket(&value)?)?,
            QueryParam::TimeZone => {
                set_once(&mut time_zone, name, parse_time_zone(time_zones, &value)?)?;
            }
            QueryParam::Filter => filters.push(parse_filter(&value)?),
            QueryParam::GroupBy => group_by.push(value),
            QueryParam::Order => set_once(&mut order, name, parse_order(&value)?)?,
            QueryParam::Direction => set_once(&mut direction, name, parse_direction(&value)?)?,
            QueryParam::Limit => set_once(&mut limit, name, parse_limit(&value)?)?,
            QueryParam::PageToken => {
                let token = value.parse().map_err(|_| page_token_problem())?;
                set_once(&mut page_token, name, token)?;
            }
        }
    }
    let from = from.ok_or_else(|| invalid("missing parameter `from`".to_owned()))?;
    let to = to.ok_or_else(|| invalid("missing parameter `to`".to_owned()))?;
    let range = TimeRange::new(from, to)?;
    let table = table_order(order, direction)?;
    let request = MetricRequest::new(
        metric,
        range,
        query_shape(bucket, time_zone, table, time_zones, Interface::Api)?,
        filters.into_boxed_slice(),
        parse_group_by(&group_by)?,
        limit.unwrap_or_default(),
        page_token,
    )?;
    request.with_table(number)
}

pub(crate) fn parse_table(value: &str) -> Result<u64, Problem> {
    if !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid("invalid table number".into()));
    }
    value
        .parse()
        .map_err(|_| invalid("invalid table number".into()))
}

/// A query's shape from its parts: a series with a bucket, in the first of `time_zones` when no
/// zone is named, a table with an order, else totals. A zone without a bucket, and a bucket with
/// an order, are refused, worded as `interface` names them.
pub(crate) fn query_shape(
    bucket: Option<scry_query::CalendarBucket>,
    time_zone: Option<TimeZone>,
    table: Option<TableOrder>,
    time_zones: &TimeZones,
    interface: Interface,
) -> Result<QueryShape, Problem> {
    match (bucket, time_zone, table) {
        (Some(_), _, Some(_)) => Err(invalid(format!(
            "`{}` takes no `bucket`",
            interface.table()
        ))),
        (Some(bucket), time_zone, None) => Ok(QueryShape::Series {
            bucket,
            time_zone: time_zone.unwrap_or_else(|| time_zones.first().clone()),
        }),
        (None, Some(_), _) => Err(invalid("`time_zone` needs `bucket`".to_owned())),
        (None, None, Some(table)) => Ok(QueryShape::Table(table)),
        (None, None, None) => Ok(QueryShape::Totals),
    }
}

/// A table's order from its parts, the direction descending when absent; a direction with no
/// value to order by is refused.
pub(crate) fn table_order(
    value: Option<ColumnName>,
    direction: Option<SortDirection>,
) -> Result<Option<TableOrder>, Problem> {
    match (value, direction) {
        (Some(value), direction) => Ok(Some(TableOrder {
            value,
            direction: direction.unwrap_or(SortDirection::Descending).into(),
        })),
        (None, Some(_)) => Err(invalid("`direction` needs `order`".to_owned())),
        (None, None) => Ok(None),
    }
}

/// Fills `slot` with `value`, refusing the parameter `param` given twice.
pub(crate) fn set_once<T>(slot: &mut Option<T>, param: &str, value: T) -> Result<(), Problem> {
    match slot.replace(value) {
        Some(_) => Err(invalid(format!(
            "parameter `{param}` is given more than once"
        ))),
        None => Ok(()),
    }
}

/// `value` of the parameter `param` as an instant, from RFC 3339 text with an offset.
pub(crate) fn parse_instant(param: &str, value: &str) -> Result<DateTime<Utc>, Problem> {
    DateTime::parse_from_rfc3339(value)
        .map(|at| at.with_timezone(&Utc))
        .map_err(|_| invalid(format!("`{param}` must be an RFC 3339 time with an offset")))
}

/// The calendar bucket `value` names, such as `15m` or `1d`.
pub(crate) fn parse_bucket(value: &str) -> Result<scry_query::CalendarBucket, Problem> {
    value.parse().map_err(|err| match err {
        InvalidCalendarBucketError::Malformed { .. } => invalid(
            "`bucket` must be a count and a unit, `m`, `h`, `d` or `w`, such as `1h`".to_owned(),
        ),
        InvalidCalendarBucketError::UnevenCount { .. } => invalid(format!("`bucket`: {err}")),
    })
}

/// The filter `value` spells, `dimension:value`; the value may hold further colons.
pub(crate) fn parse_filter(value: &str) -> Result<DimensionFilter, Problem> {
    let (dimension, rest) = value
        .split_once(':')
        .filter(|(dimension, _)| !dimension.is_empty())
        .ok_or_else(|| invalid("`filter` must be `dimension:value`".to_owned()))?;
    Ok(DimensionFilter {
        dimension: parse_dimension(QueryParam::Filter.as_str(), dimension)?,
        value: rest.to_owned(),
    })
}

/// The dimension name `name` that the parameter `param` names.
fn parse_dimension(param: &str, name: &str) -> Result<ColumnName, Problem> {
    name.parse().map_err(|_| {
        invalid(format!(
            "`{param}` must name a dimension, a name of ASCII letters, digits and `_`, not `{name}`"
        ))
    })
}

/// The dimensions the `group_by` values keep: every one when there is none, and none for one
/// empty value; an empty value beside dimension names is refused.
fn parse_group_by(values: &[String]) -> Result<Option<Box<[ColumnName]>>, Problem> {
    match values {
        [] => Ok(None),
        [only] if only.is_empty() => Ok(Some(Box::new([]))),
        names => names
            .iter()
            .map(|name| match name.as_str() {
                "" => Err(invalid(
                    "`group_by` must be one empty value or dimension names, not both".to_owned(),
                )),
                name => parse_kept_dimension(name),
            })
            .collect::<Result<_, _>>()
            .map(Some),
    }
}

/// The dimension `name` that a `group_by` keeps.
pub(crate) fn parse_kept_dimension(name: &str) -> Result<ColumnName, Problem> {
    parse_dimension(QueryParam::GroupBy.as_str(), name)
}

/// The value name `value` that a table's order names, as `param` names it.
pub(crate) fn parse_value(param: &str, value: &str) -> Result<ColumnName, Problem> {
    value.parse().map_err(|_| {
        invalid(format!(
            "`{param}` must name a value, a name of ASCII letters, digits and `_`, not `{value}`"
        ))
    })
}

fn parse_order(value: &str) -> Result<ColumnName, Problem> {
    parse_value(Interface::Api.order(), value)
}

fn parse_direction(value: &str) -> Result<SortDirection, Problem> {
    SortDirection::deserialize(value.into_deserializer()).map_err(|_: serde::de::value::Error| {
        invalid("`direction` must be `ascending` or `descending`".to_owned())
    })
}

fn parse_limit(value: &str) -> Result<PageSize, Problem> {
    // `u32::from_str` takes a leading `+`, which a limit doesn't.
    value
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| value.parse().ok())
        .flatten()
        .ok_or_else(limit_problem)
        .and_then(page_size)
}

/// A page of `series`, which `limit` names.
pub(crate) fn page_size(series: u32) -> Result<PageSize, Problem> {
    PageSize::new(series).map_err(|_| limit_problem())
}

fn limit_problem() -> Problem {
    invalid(format!(
        "`limit` must be a whole number from 1 to {PAGE_SIZE_MAX}"
    ))
}

/// An invalid-request problem with `detail`.
pub(crate) fn invalid(detail: String) -> Problem {
    Problem::detailed(ProblemKind::InvalidRequest, detail)
}

#[cfg(test)]
mod tests {
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode, header};
    use proptest::prelude::*;
    use scry_query::test_util::time_zones;
    use scry_schema::DataClass;
    use tower::ServiceExt as _;

    use super::*;
    use crate::stored_tests::tokens_id;

    /// The zones the tests' install lists.
    fn zones() -> TimeZones {
        time_zones(&["UTC", "America/Los_Angeles"])
    }

    async fn get(uri: &str) -> axum::response::Response {
        // Only the extractor: a request that passes it answers 200.
        let request = Request::get(uri)
            .body(Body::empty())
            .expect("a valid request");
        axum::Router::new()
            .route(
                "/api/v0/metrics/{metric_id}",
                axum::routing::get(|_: MetricRequest| async {}),
            )
            .with_state(ConfiguredTimeZones(Arc::new(zones())))
            .oneshot(request)
            .await
            .expect("the router is infallible")
    }

    async fn problem_detail(response: axum::response::Response) -> serde_json::Value {
        let body = to_bytes(response.into_body(), 64 * 1024)
            .await
            .expect("a small body");
        let problem: serde_json::Value = serde_json::from_slice(&body).expect("a JSON body");
        problem["detail"].clone()
    }

    const RANGE: &str = "from=2026-01-01T00:00:00Z&to=2026-01-02T00:00:00Z";

    #[tokio::test]
    async fn requests_the_generated_client_builds_pass_extraction() {
        for query in [
            RANGE.to_owned(),
            format!("{RANGE}&filter=model:a"),
            format!("{RANGE}&filter=model:a&filter=harness:b"),
            format!("{RANGE}&filter=model%3Aa%3Ab&bucket=1h"),
            format!("{RANGE}&bucket=15m&time_zone=America%2FLos_Angeles"),
            format!("{RANGE}&bucket=1w&time_zone=UTC"),
            format!("{RANGE}&group_by=model&group_by=harness"),
            format!("{RANGE}&group_by="),
            format!("{RANGE}&order=tokens"),
            format!("{RANGE}&order=tokens&direction=ascending&limit=10"),
            format!("{RANGE}&bucket=1h&limit=1000"),
            "from=2026-01-01T00%3A00%3A00%2B02%3A00&to=2026-01-02T00%3A00%3A00Z".to_owned(),
        ] {
            let response = get(&format!("/api/v0/metrics/scry.tokens?{query}")).await;
            assert_eq!(response.status(), StatusCode::OK, "{query}");
        }
    }

    /// Requests each URI and checks it answers a 400 problem with the paired detail.
    async fn assert_problems(cases: &[(String, &str)]) {
        for (uri, detail) in cases {
            let response = get(uri).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{uri}");
            assert_eq!(
                response.headers().get(header::CONTENT_TYPE),
                Some(&"application/problem+json".parse().expect("a valid header")),
                "{uri}"
            );
            assert_eq!(problem_detail(response).await, *detail, "{uri}");
        }
    }

    fn metric(query: &str) -> String {
        format!("/api/v0/metrics/scry.tokens?{query}")
    }

    #[tokio::test]
    async fn parameters_that_dont_parse_answer_with_a_problem() {
        let rfc_3339 = "`from` must be an RFC 3339 time with an offset";
        let filter = "`filter` must be `dimension:value`";
        assert_problems(&[
            (metric("from=yesterday&to=2026-01-02T00:00:00Z"), rfc_3339),
            (
                metric("to=2026-01-02T00:00:00Z"),
                "missing parameter `from`",
            ),
            (
                metric("from=2026-01-02T00:00:00Z&to=2026-01-01T00:00:00Z"),
                "`to` must be after `from`",
            ),
            (
                metric("from=2026-01-01T00:00:00Z&to=2300-01-01T00:00:00Z"),
                "`from` and `to` must fall between 1677-09-21 and 2262-04-11",
            ),
            (
                metric("from=2026-01-01T00:00:00&to=2026-01-02T00:00:00Z"),
                rfc_3339,
            ),
            (
                metric(&format!("{RANGE}&from=2026-01-01T00:00:00Z")),
                "parameter `from` is given more than once",
            ),
            (metric(&format!("{RANGE}&filter=model")), filter),
            (metric(&format!("{RANGE}&filter=:a")), filter),
            (
                metric(&format!("{RANGE}&sort=tokens")),
                "unknown parameter `sort`",
            ),
            (
                format!("/api/v0/metrics/NODOT?{RANGE}"),
                "`metric_id` must be a metric id such as `scry.tokens`",
            ),
        ])
        .await;
    }

    #[tokio::test]
    async fn calendar_grouping_and_table_parameters_that_dont_parse_answer_with_a_problem() {
        let bucket = "`bucket` must be a count and a unit, `m`, `h`, `d` or `w`, such as `1h`";
        let limit = "`limit` must be a whole number from 1 to 1000";
        let page_token =
            "`page_token` must be the `next_page_token` of an earlier answer to this query";
        let with = |query: &str| metric(&format!("{RANGE}&{query}"));
        assert_problems(&[
            (with("bucket=0h"), bucket),
            (with("bucket=3600"), bucket),
            (with("bucket=1s"), bucket),
            (
                with("bucket=7h"),
                "`bucket`: a bucket of hours counts 1, 2, 3, 4, 6, 8 or 12, not 7",
            ),
            (
                with("bucket=90m"),
                "`bucket`: a bucket of minutes counts 1, 2, 3, 4, 5, 6, 10, 12, 15, 20 or 30, not \
                 90",
            ),
            (
                with("bucket=1h&time_zone=Mars%2FOlympus"),
                "`time_zone` must be one of this install's time zones (`UTC`, \
                 `America/Los_Angeles`), not `Mars/Olympus`",
            ),
            (
                with("bucket=1h&time_zone=Asia%2FKathmandu"),
                "`time_zone` must be one of this install's time zones (`UTC`, \
                 `America/Los_Angeles`), not `Asia/Kathmandu`",
            ),
            (
                with("bucket=1h&time_zone="),
                "`time_zone` must be one of this install's time zones (`UTC`, \
                 `America/Los_Angeles`), not ``",
            ),
            (
                with("bucket=1h&time_zone=UTC&time_zone=UTC"),
                "parameter `time_zone` is given more than once",
            ),
            (
                with("group_by=model&group_by="),
                "`group_by` must be one empty value or dimension names, not both",
            ),
            (
                with("group_by=&group_by="),
                "`group_by` must be one empty value or dimension names, not both",
            ),
            (
                with("group_by=model&group_by=model-kind"),
                "`group_by` must name a dimension, a name of ASCII letters, digits and `_`, not \
                 `model-kind`",
            ),
            (
                with("group_by=model%2Ckind"),
                "`group_by` must name a dimension, a name of ASCII letters, digits and `_`, not \
                 `model,kind`",
            ),
            (
                with("filter=model%20name:a"),
                "`filter` must name a dimension, a name of ASCII letters, digits and `_`, not \
                 `model name`",
            ),
            (
                with("order=x%20y"),
                "`order` must name a value, a name of ASCII letters, digits and `_`, not `x y`",
            ),
            (with("order=tokens&bucket=1h"), "`order` takes no `bucket`"),
            (with("time_zone=UTC"), "`time_zone` needs `bucket`"),
            (with("direction=ascending"), "`direction` needs `order`"),
            (
                with("order=tokens&direction=up"),
                "`direction` must be `ascending` or `descending`",
            ),
            (with("limit=0"), limit),
            (with("limit=1001"), limit),
            (with("order=tokens&limit=%2B10"), limit),
            (with("bucket=1h&limit=-1"), limit),
            (with("page_token="), page_token),
            (with("page_token=zz"), page_token),
            (
                with(&format!("page_token=%2B{}", "0".repeat(31))),
                page_token,
            ),
            (with(&format!("page_token={}", "0".repeat(33))), page_token),
            // 32 hex digits, but no earlier answer to this query made them.
            (with(&format!("page_token={}", "0".repeat(32))), page_token),
            (
                with(&format!("page_token={0}&page_token={0}", "0".repeat(32))),
                "parameter `page_token` is given more than once",
            ),
        ])
        .await;
    }

    #[tokio::test]
    async fn a_problem_names_the_parameter_without_internal_text() {
        let response =
            get("/api/v0/metrics/scry.tokens?from=yesterday&to=2026-01-02T00:00:00Z").await;
        let body = to_bytes(response.into_body(), 64 * 1024)
            .await
            .expect("a small body");
        let problem: serde_json::Value = serde_json::from_slice(&body).expect("a JSON body");
        assert_eq!(
            problem,
            serde_json::json!({
                "type": "/problems/invalid-request",
                "title": "Invalid request",
                "status": 400,
                "detail": "`from` must be an RFC 3339 time with an offset",
            })
        );
    }

    #[test]
    fn the_document_lists_the_query_parameters_the_parser_reads() {
        let doc = serde_json::to_value(crate::openapi()).expect("the document serializes");
        let parameters: Vec<&serde_json::Value> =
            doc["paths"]["/api/v0/metrics/{metric_id}"]["get"]["parameters"]
                .as_array()
                .expect("the route has parameters")
                .iter()
                .filter(|param| param["in"] == "query")
                .collect();
        let mut documented: Vec<&str> = parameters
            .iter()
            .map(|param| param["name"].as_str().expect("a parameter name"))
            .collect();
        documented.sort_unstable();
        let mut read: Vec<&str> = QueryParam::ALL
            .into_iter()
            .map(QueryParam::as_str)
            .collect();
        read.sort_unstable();
        assert_eq!(documented, read);
        let limit = parameters
            .iter()
            .find(|param| param["name"] == "limit")
            .expect("`limit` is documented");
        assert_eq!(limit["schema"]["maximum"], serde_json::json!(PAGE_SIZE_MAX));
        let described = limit["description"].as_str().expect("a description");
        assert!(
            described.contains(&format!(
                "1 to {PAGE_SIZE_MAX}; {} when absent",
                scry_query::DEFAULT_PAGE_SIZE
            )),
            "{described}"
        );
        assert_eq!(scry_query::POINTS_MAX, 100_000);
        assert!(described.contains("would pass 100,000"), "{described}");
    }

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .expect("a valid time")
            .with_timezone(&Utc)
    }

    #[test]
    fn the_generated_clients_url_parses_to_its_query() {
        // `getMetricUrl` with from `2026-01-01T00:00:00+02:00`, to `2026-01-02T00:00:00Z`,
        // bucket `1h`, time zone `America/Los_Angeles`, filters `model:a:b` and `harness:b`,
        // group_by `model` and `kind`, and limit 7, encoded by `URLSearchParams`.
        let uri = "/api/v0/metrics/scry.tokens?from=2026-01-01T00%3A00%3A00%2B02%3A00\
            &to=2026-01-02T00%3A00%3A00Z&bucket=1h&time_zone=America%2FLos_Angeles\
            &filter=model%3Aa%3Ab&filter=harness%3Ab&group_by=model&group_by=kind&limit=7"
            .parse()
            .expect("a valid URI");
        let Query(pairs) =
            Query::<Vec<(String, String)>>::try_from_uri(&uri).expect("the query decodes");
        let filter = |dimension: &str, value: &str| DimensionFilter {
            dimension: name(dimension),
            value: value.to_owned(),
        };
        assert_eq!(
            parse_request(tokens_id(), pairs, &zones()),
            Ok(MetricRequest {
                table: None,
                metric: tokens_id(),
                query: MetricQuery {
                    range: TimeRange::new(at("2025-12-31T22:00:00Z"), at("2026-01-02T00:00:00Z"))
                        .expect("a valid range"),
                    shape: QueryShape::Series {
                        bucket: "1h".parse().expect("a bucket"),
                        time_zone: zones().get("America/Los_Angeles").expect("a known zone"),
                    },
                    filters: Box::new([filter("model", "a:b"), filter("harness", "b")]),
                    group_by: Some(Box::new([name("model"), name("kind")])),
                    page: Page {
                        offset: 0,
                        size: PageSize::new(7).expect("a valid size"),
                    },
                },
            })
        );
    }

    fn pairs(query: &str) -> Vec<(String, String)> {
        let uri = format!("/?{RANGE}&{query}").parse().expect("a valid URI");
        Query::<Vec<(String, String)>>::try_from_uri(&uri)
            .expect("the query decodes")
            .0
    }

    /// The request to `scry.tokens` that the query string `extra`, after the range, makes.
    fn request(extra: &str) -> Result<MetricRequest, Problem> {
        parse_request(tokens_id(), pairs(extra), &zones())
    }

    #[test]
    fn group_by_keeps_each_repeated_name_every_dimension_when_absent_and_none_when_empty() {
        let group_by = |extra: &str| request(extra).expect("parses").query.group_by;
        assert_eq!(
            group_by("group_by=model&group_by=kind"),
            Some(Box::new([name("model"), name("kind")]) as Box<[ColumnName]>)
        );
        assert_eq!(
            group_by("group_by="),
            Some(Box::new([]) as Box<[ColumnName]>)
        );
        assert_eq!(group_by("bucket=1d"), None);
    }

    #[test]
    fn a_page_cut_to_fit_the_response_budget_keeps_its_count() {
        let first = request("table=18446744073709551615").expect("pinned");
        let token = first.next_page_token(7);
        let next = format!("page_token={token}");
        let resumed = request(&next).expect("table from token");
        assert_eq!(resumed.table, Some(u64::MAX));
        assert_eq!(resumed.query.page.offset, 7);
        assert_eq!(request(&format!("{next}&table={}", u64::MAX)), Ok(resumed));
        assert!(request(&format!("{next}&table=1")).is_err());
    }

    #[test]
    fn a_page_token_resumes_its_own_query_and_refuses_any_other() {
        let first = request("bucket=1h&filter=model:a").expect("parses");
        let token = PageToken::new(&first.metric, &first.query, 300).to_string();
        assert_eq!(token.len(), 32);
        // `limit` may change between pages, and the token is the same in any order of keys.
        let resumed = request(&format!(
            "page_token={token}&limit=7&filter=model:a&bucket=1h"
        ))
        .expect("parses");
        assert_eq!(
            resumed.query.page,
            Page {
                offset: 300,
                size: PageSize::new(7).expect("a valid size"),
            }
        );
        assert_eq!(
            MetricQuery {
                page: first.query.page,
                ..resumed.query
            },
            first.query
        );

        // Filters and `group_by` names match as sets, so reordering or repeating them asks the
        // same query.
        let spelled =
            request("filter=model:a&filter=kind:b&group_by=model&group_by=kind").expect("parses");
        let spelled_token = PageToken::new(&spelled.metric, &spelled.query, 3).to_string();
        for respelled in [
            "filter=kind:b&filter=model:a&group_by=model&group_by=kind",
            "filter=model:a&filter=kind:b&group_by=kind&group_by=model",
            "filter=model:a&filter=kind:b&filter=model:a&group_by=model&group_by=kind&group_by=model",
        ] {
            let offset = request(&format!("{respelled}&page_token={spelled_token}"))
                .map(|resumed| resumed.query.page.offset);
            assert_eq!(offset, Ok(3), "{respelled}");
        }

        let refused = |request: Result<MetricRequest, Problem>| {
            serde_json::to_value(request.expect_err("another query")).expect("serializes")["detail"]
                .clone()
        };
        let detail =
            "`page_token` must be the `next_page_token` of an earlier answer to this query";
        for other in [
            "bucket=1d&filter=model:a",
            "bucket=1h&filter=model:b",
            "bucket=1h",
        ] {
            assert_eq!(
                refused(request(&format!("{other}&page_token={token}"))),
                detail,
                "{other}"
            );
        }
        for other in [
            "filter=model:a&filter=kind:b&group_by=model",
            "filter=model:a&filter=kind:b&group_by=",
            "filter=model:a&filter=kind:b",
            "filter=model:a&group_by=model&group_by=kind",
        ] {
            assert_eq!(
                refused(request(&format!("{other}&page_token={spelled_token}"))),
                detail,
                "{other}"
            );
        }
        let MetricQuery {
            range,
            shape,
            filters,
            group_by,
            page,
        } = first.query;
        let other_metric = MetricRequest::new(
            "scry.other".parse().expect("a valid id"),
            range,
            shape,
            filters,
            group_by,
            page.size,
            Some(token.parse().expect("a token")),
        );
        assert_eq!(refused(other_metric), detail);
    }

    #[test]
    fn an_order_makes_a_table_descending_by_default() {
        let table = |query: &str| match request(query).expect("parses").query.shape {
            QueryShape::Table(table) => table,
            shape => panic!("{query}: {shape:?} is no table"),
        };
        assert_eq!(
            table("order=p95_ms"),
            TableOrder {
                value: name("p95_ms"),
                direction: scry_query::SortDirection::Descending,
            }
        );
        assert_eq!(
            table("order=calls&direction=ascending"),
            TableOrder {
                value: name("calls"),
                direction: scry_query::SortDirection::Ascending,
            }
        );
    }

    #[test]
    fn limit_sizes_the_page_of_every_shape_and_defaults_to_100() {
        for shape in ["", "bucket=1h", "order=calls"] {
            let page = |extra: &str| {
                request(&format!("{shape}&{extra}"))
                    .expect("parses")
                    .query
                    .page
            };
            assert_eq!(page(""), Page::default(), "{shape}");
            assert_eq!(page("").size.get(), 100);
            assert_eq!(
                page("limit=1000").size,
                PageSize::new(1000).expect("a valid size"),
                "{shape}"
            );
        }
    }

    fn name(text: &str) -> scry_query::ColumnName {
        text.parse().expect("a plain identifier")
    }

    /// A metric with an optional and a required dimension, an additive and a non-additive
    /// value.
    fn calls() -> MetricDef {
        let dimension = |n: &str, is_required| scry_query::Dimension {
            name: name(n),
            description: "A dimension.".into(),
            class: DataClass::Meta,
            is_required,
        };
        let value = |n: &str, unit, sql: &str, is_additive, empty_bucket| scry_query::MetricValue {
            name: name(n),
            description: format!("The {n}.").into(),
            unit,
            sql: sql.into(),
            is_additive,
            empty_bucket,
        };
        MetricDef {
            id: "test.calls".parse().expect("valid id"),
            description: "Calls.".into(),
            class: DataClass::Meta,
            dimensions: Box::new([dimension("model", false), dimension("billing", true)]),
            source: scry_query::MetricSource::Sql(
                "SELECT tenant_id, ts, id AS sample, model, billing, ms FROM calls".into(),
            ),
            values: Box::new([
                value(
                    "calls",
                    scry_query::MetricUnit::Count,
                    "toFloat64(count())",
                    true,
                    scry_query::EmptyBucket::Zero,
                ),
                value(
                    "p95_ms",
                    scry_query::MetricUnit::Milliseconds,
                    "quantileExactInclusiveOrNull(0.95)(ms)",
                    false,
                    scry_query::EmptyBucket::Gap,
                ),
            ]),
        }
    }

    fn query(extra: &str) -> MetricQuery {
        request(extra).expect("parses").query
    }

    /// The answer of `def` to `query` from the rows its compiled statement returned.
    fn response(def: &MetricDef, query: &MetricQuery, rows: Vec<MetricRow>) -> MetricResponse {
        let page = def.compile(query).expect("compiles").page(rows);
        MetricResponse::new(def, query, page, None)
    }

    fn row(
        start: &str,
        dimensions: &[Option<&str>],
        samples: u64,
        values: [Option<f64>; 2],
    ) -> MetricRow {
        MetricRow {
            start: at(start),
            dimensions: dimensions.iter().map(|d| d.map(str::to_owned)).collect(),
            samples,
            values: Box::new(values),
        }
    }

    #[test]
    fn a_bucketed_response_keeps_the_rows_order_and_their_unknown_dimensions_and_gaps() {
        let query = query("bucket=1h&time_zone=America%2FLos_Angeles");
        // The rows arrive ordered by dimensions, then start, nulls last.
        let rows = vec![
            row(
                "2026-01-01T00:00:00Z",
                &[Some("a"), Some("x")],
                2,
                [Some(2.0), Some(5.5)],
            ),
            row(
                "2026-01-01T01:00:00Z",
                &[Some("a"), Some("x")],
                0,
                [Some(0.0), None],
            ),
            row(
                "2026-01-01T00:00:00Z",
                &[None, Some("x")],
                1,
                [Some(1.0), Some(3.0)],
            ),
            row(
                "2026-01-01T01:00:00Z",
                &[None, Some("x")],
                0,
                [Some(0.0), None],
            ),
        ];
        let response = response(&calls(), &query, rows);
        assert_eq!(
            serde_json::to_value(&response).expect("serializes"),
            serde_json::json!({
                "metric": "test.calls",
                "from": "2026-01-01T00:00:00Z",
                "to": "2026-01-02T00:00:00Z",
                "bucket": { "count": 1, "unit": "hour", "time_zone": "America/Los_Angeles" },
                "dimensions": ["model", "billing"],
                "values": [
                    { "name": "calls", "unit": "count", "is_additive": true, "empty_bucket": "zero", "description": "The calls." },
                    { "name": "p95_ms", "unit": "milliseconds", "is_additive": false, "empty_bucket": "gap", "description": "The p95_ms." },
                ],
                "series": [
                    {
                        "dimensions": ["a", "x"],
                        "points": [
                            { "start": "2026-01-01T00:00:00Z", "samples": 2, "values": [2.0, 5.5] },
                            { "start": "2026-01-01T01:00:00Z", "samples": 0, "values": [0.0, null] },
                        ],
                    },
                    {
                        "dimensions": [null, "x"],
                        "points": [
                            { "start": "2026-01-01T00:00:00Z", "samples": 1, "values": [1.0, 3.0] },
                            { "start": "2026-01-01T01:00:00Z", "samples": 0, "values": [0.0, null] },
                        ],
                    },
                ],
                "next_page_token": null,
            })
        );
    }

    // A series past `series_max` is the next page's first: the answer drops it and its token
    // resumes the query there, past the page's own offset.
    #[test]
    fn a_row_past_the_pages_series_makes_the_next_page_token() {
        let page = |query: &MetricQuery, labels: &[&str]| {
            let rows = labels
                .iter()
                .flat_map(|&label| {
                    ["2026-01-01T00:00:00Z", "2026-01-01T01:00:00Z"]
                        .map(|start| row(start, &[Some(label), Some("x")], 1, [Some(1.0), None]))
                })
                .collect();
            response(&calls(), query, rows)
        };
        let labels = |response: &MetricResponse| -> Vec<Option<String>> {
            response
                .series
                .iter()
                .map(|series| series.dimensions[0].clone())
                .collect()
        };
        let resume = |token: Option<String>| {
            let token = token.expect("a next page").parse().expect("a token");
            let MetricQuery {
                range,
                shape,
                filters,
                group_by,
                page,
            } = query("bucket=1h&limit=2");
            MetricRequest::new(
                calls().id,
                range,
                shape,
                filters,
                group_by,
                page.size,
                Some(token),
            )
            .expect("its own query")
            .query
        };

        let first = query("bucket=1h&limit=2");
        let answer = page(&first, &["a", "b", "c"]);
        assert_eq!(
            labels(&answer),
            [Some("a".to_owned()), Some("b".to_owned())]
        );
        assert!(answer.series.iter().all(|series| series.points.len() == 2));
        let second = resume(answer.next_page_token);
        assert_eq!(second.page.offset, 2);
        assert_eq!(page(&first, &["a", "b"]).next_page_token, None);

        let third = resume(page(&second, &["c", "d", "e"]).next_page_token);
        assert_eq!(third.page.offset, 4);
    }

    #[test]
    fn a_table_response_has_a_series_per_row_in_the_tables_order() {
        let query = query("group_by=billing&order=p95_ms");
        let rows = vec![
            row(
                "2026-01-01T00:00:00Z",
                &[Some("y")],
                9,
                [Some(9.0), Some(80.0)],
            ),
            row(
                "2026-01-01T00:00:00Z",
                &[Some("x")],
                3,
                [Some(3.0), Some(40.0)],
            ),
            row("2026-01-01T00:00:00Z", &[None], 1, [Some(1.0), None]),
        ];
        let response = response(&calls(), &query, rows);
        assert_eq!(response.bucket, None);
        assert_eq!(response.dimensions, ["billing"]);
        let series: Vec<(Option<&str>, Option<f64>)> = response
            .series
            .iter()
            .map(|s| {
                let [point] = s.points.as_slice() else {
                    panic!("one point per table row");
                };
                (s.dimensions[0].as_deref(), point.values[1])
            })
            .collect();
        assert_eq!(
            series,
            [
                (Some("y"), Some(80.0)),
                (Some("x"), Some(40.0)),
                (None, None)
            ]
        );
    }

    #[test]
    fn a_bucketed_response_that_keeps_no_dimension_is_one_series() {
        let def = MetricDef {
            dimensions: Box::new([]),
            ..calls()
        };
        let query = query("group_by=&bucket=1h");
        let rows = vec![
            row("2026-01-01T00:00:00Z", &[], 4, [Some(4.0), Some(1.5)]),
            row("2026-01-01T01:00:00Z", &[], 0, [Some(0.0), None]),
        ];
        let response = response(&def, &query, rows);
        assert_eq!(response.dimensions, Vec::<String>::new());
        let [series] = response.series.as_slice() else {
            panic!("one series: {:?}", response.series);
        };
        assert_eq!(series.dimensions, Vec::<Option<String>>::new());
        let starts: Vec<DateTime<Utc>> = series.points.iter().map(|p| p.start).collect();
        assert_eq!(
            starts,
            [at("2026-01-01T00:00:00Z"), at("2026-01-01T01:00:00Z")]
        );
    }

    #[test]
    fn only_a_series_reports_a_bucket_and_the_zone_that_cut_it() {
        let bucket = |extra: &str| {
            serde_json::to_value(response(&calls(), &query(extra), Vec::new())).expect("serializes")
                ["bucket"]
                .clone()
        };
        assert_eq!(
            bucket("bucket=1h&time_zone=America%2FLos_Angeles"),
            serde_json::json!({ "count": 1, "unit": "hour", "time_zone": "America/Los_Angeles" })
        );
        assert_eq!(
            bucket("bucket=1d"),
            serde_json::json!({ "count": 1, "unit": "day", "time_zone": "UTC" })
        );
        assert_eq!(bucket(""), serde_json::Value::Null);
        assert_eq!(bucket("order=calls"), serde_json::Value::Null);
    }

    #[test]
    fn a_series_that_names_no_zone_takes_the_installs_first() {
        let zones = time_zones(&["America/Los_Angeles", "UTC"]);
        let query = parse_request(tokens_id(), pairs("bucket=1d"), &zones)
            .expect("parses")
            .query;
        assert_eq!(
            query.shape,
            QueryShape::Series {
                bucket: "1d".parse().expect("a bucket"),
                time_zone: zones.get("America/Los_Angeles").expect("a listed zone"),
            }
        );
    }

    #[test]
    fn a_query_the_metric_refuses_is_a_problem_naming_the_parameter() {
        for (extra, interface, detail) in [
            (
                "filter=project:a&group_by=billing",
                Interface::Api,
                "`filter` names `project`, but metric `test.calls` has no such dimension",
            ),
            (
                "filter=project:a&group_by=billing",
                Interface::Mcp,
                "`filter` names `project`, but metric `test.calls` has no such dimension",
            ),
            (
                "filter=project:a&group_by=billing&group_by=project",
                Interface::Api,
                "`group_by` names `project`, but metric `test.calls` has no such dimension",
            ),
            (
                "group_by=model",
                Interface::Api,
                "`group_by` drops the dimension `billing`, which metric `test.calls` requires",
            ),
            (
                "group_by=",
                Interface::Mcp,
                "`group_by` drops the dimension `billing`, which metric `test.calls` requires",
            ),
            (
                "order=p90_ms",
                Interface::Api,
                "`order` names `p90_ms`, but metric `test.calls` has no such value",
            ),
            (
                "order=p90_ms",
                Interface::Mcp,
                "`table.order` names `p90_ms`, but metric `test.calls` has no such value",
            ),
            (
                "bucket=4294967295w",
                Interface::Api,
                "`bucket` is wider than the calendar from 1970 to 2106 holds",
            ),
        ] {
            let query = query(extra);
            let err = calls().compile(&query).expect_err(extra);
            let problem = serde_json::to_value(compile_problem(
                &err,
                &query.shape,
                interface,
                RangeNames::RANGE,
            ))
            .expect("serializes");
            assert_eq!(problem["status"], 400, "{extra}");
            assert_eq!(problem["detail"], detail, "{extra} {interface:?}");
        }

        // A day holds 1,440 minutes; two hold more than the most buckets.
        let two_days = MetricQuery {
            range: TimeRange::new(at("2026-01-01T00:00:00Z"), at("2026-01-03T00:00:00Z"))
                .expect("a valid range"),
            ..query("bucket=1m")
        };
        let err = calls().compile(&two_days).expect_err("too many buckets");
        assert_eq!(
            serde_json::to_value(compile_problem(
                &err,
                &two_days.shape,
                Interface::Api,
                RangeNames::RANGE,
            ))
            .expect("serializes")["detail"],
            "`bucket` cuts the range from `from` to `to` into more than 2000 buckets: widen the \
             bucket or narrow the range"
        );

        // A filter may name a dimension the group_by drops.
        let query = query("filter=model:a&group_by=billing");
        assert!(calls().compile(&query).is_ok());
    }

    #[test]
    fn a_range_the_calendar_functions_cant_compute_names_its_bounds_and_the_bucket_if_any() {
        let early = |extra: &str| MetricQuery {
            range: TimeRange::new(at("1969-12-31T00:00:00Z"), at("1970-01-02T00:00:00Z"))
                .expect("a valid range"),
            ..query(extra)
        };
        let detail = |query: MetricQuery| {
            let err = calls().compile(&query).expect_err("refused");
            serde_json::to_value(compile_problem(
                &err,
                &query.shape,
                Interface::Api,
                RangeNames::RANGE,
            ))
            .expect("serializes")["detail"]
                .clone()
        };
        assert_eq!(
            detail(early("bucket=1h")),
            "`from` must be at or after 1970-01-06T01:00:00Z and `to` at or before \
             2106-02-07T06:28:15Z for this `bucket`"
        );
        assert_eq!(
            detail(early("")),
            "`from` must be at or after 1970-01-01T00:00:00Z and `to` at or before \
             2106-02-07T06:28:15Z"
        );
    }

    // Mostly the keys the parser reads, so its value parsers run, and sometimes any key.
    fn key() -> impl Strategy<Value = String> {
        let known = QueryParam::ALL.map(QueryParam::as_str).to_vec();
        prop_oneof![
            4 => prop::sample::select(known).prop_map(str::to_owned),
            1 => any::<String>(),
        ]
    }

    // Any text, and text close to an RFC 3339 time, a bucket, a zone, a filter or a list.
    fn value() -> impl Strategy<Value = String> {
        prop_oneof![
            any::<String>(),
            "[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(Z|[+-][0-9]{2}:[0-9]{2})",
            "[0-9]{1,11}[mhdws]?",
            "(UTC|America/Los_Angeles|[A-Za-z/_+-]{0,12})",
            "(ascending|descending|[a-z]{0,6})",
            "[a-z:,]{0,8}",
            "[0-9a-f+]{30,34}",
        ]
    }

    proptest! {
        // The query parser takes whatever a client sends and answers a query or a problem.
        #[test]
        fn parse_request_never_panics(pairs in prop::collection::vec((key(), value()), 0..8)) {
            let _ = parse_request(tokens_id(), pairs, &zones());
        }
    }

    #[test]
    fn the_metric_list_holds_every_metric_and_the_installs_time_zones_in_order() {
        let registry = crate::features::registry().expect("valid definitions");
        let names = ["America/Los_Angeles", "UTC"];
        let list = MetricList::new(&registry, &time_zones(&names));
        assert_eq!(list.time_zones, names);
        let ids: Vec<&str> = list.metrics.iter().map(|m| m.id.as_str()).collect();
        let expected: Vec<String> = registry.iter().map(|def| def.id.to_string()).collect();
        assert_eq!(ids, expected);
        let tokens = list
            .metrics
            .iter()
            .find(|m| m.id == "scry.tokens")
            .expect("the registry holds scry.tokens");
        assert_eq!(tokens.values[0].name, "tokens");
    }
}
