//! Metric definitions, the queries callers send, and compiled SQL.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::marker::PhantomData;
use std::num::NonZeroU32;
use std::str::FromStr;

use chrono::{DateTime, TimeDelta, Utc};
use scry_schema::{DataClass, MetricId, TenantId};
use serde::Deserialize;
use thiserror::Error;

use crate::{BucketUnit, CalendarBucket, TimeRange, TimeZone};

/// What a metric's value counts, for display only: how a value combines is its SQL and its
/// `is_additive` flag, never its unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetricUnit {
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
    /// A count of things (calls, sessions, signals, records).
    Count,
    /// An instant, as seconds since the Unix epoch.
    UnixSeconds,
    /// A size, in bytes.
    Bytes,
}

/// The name of a metric's dimension or value: a plain SQL identifier, an ASCII letter or `_`
/// followed by ASCII letters, digits and `_`. Compile writes it into the SQL text, backquoted.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ColumnName(Box<str>);

/// Text that isn't a plain SQL identifier.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("`{text}` is not a plain identifier of ASCII letters, digits and `_`")]
pub struct InvalidIdentifierError {
    text: Box<str>,
}

/// `text` when it is a plain SQL identifier.
fn identifier(text: &str) -> Result<Box<str>, InvalidIdentifierError> {
    let mut bytes = text.bytes();
    let starts_well = bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_');
    if starts_well && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        Ok(text.into())
    } else {
        Err(InvalidIdentifierError { text: text.into() })
    }
}

impl FromStr for ColumnName {
    type Err = InvalidIdentifierError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        identifier(s).map(Self)
    }
}

impl ColumnName {
    /// The name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ColumnName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One dimension a metric's values can be grouped and filtered by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dimension {
    /// Its column in the records, and the name callers filter and group on. The column is
    /// `Nullable(String)`, null where the value is unknown.
    pub name: ColumnName,
    /// What it is, for API docs and MCP tool descriptions.
    pub description: Box<str>,
    /// Its data class.
    pub class: DataClass,
    /// Whether every query must keep it: a `group_by` that drops it is refused, as for spend,
    /// which never sums across billing kinds.
    pub is_required: bool,
}

/// One named value a metric computes over its records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetricValue {
    /// Its name in the response and in a table order.
    pub name: ColumnName,
    /// What it is, naming its aggregate (`p95 of request duration over calls`), for API docs
    /// and MCP tool descriptions.
    pub description: Box<str>,
    /// What it counts, for display.
    pub unit: MetricUnit,
    /// Empty for a counted metric. For SQL, a ClickHouse aggregate expression over the records' columns, such as
    /// `toFloat64(sum(tokens))` or `quantileExactInclusiveOrNull(0.95)(duration_ms)`, which may
    /// use the placeholders [`MetricSource::Sql`] lists and no other. It returns the type `empty_bucket`
    /// names, so an empty bucket fills with 0 or null.
    pub sql: Box<str>,
    /// Whether values add up across dimensions and buckets: true for sums and record counts,
    /// false for distinct counts, quantiles, ratios and latest readings.
    pub is_additive: bool,
    /// What the value is in a bucket with no records.
    pub empty_bucket: EmptyBucket,
}

/// What a value is in a bucket with no records, by the kind of value it is, whether or not it
/// adds up: a distinct count is 0 there but doesn't add up across buckets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmptyBucket {
    /// 0, for a sum or a count of records or of distinct samples; its SQL returns `Float64`.
    Zero,
    /// Null, for a quantile, a ratio or a latest reading, which no records leave undefined; its
    /// SQL returns `Nullable(Float64)`.
    Gap,
}

/// Where to read the metric's samples.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MetricSource {
    /// One ClickHouse SELECT with the columns in [`MetricDef`]. It takes
    /// no parameters. The store binds tenant and range through the settings
    /// [`TENANT_SQL`] and [`tenant_and_range_sql`] read.
    Sql(Box<str>),
    /// An aggregate over a published call table.
    Counted(CountedMetric),
}

/// The measure to read from a numbered count. Session spend is estimated
/// cost with a different set of dimensions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CountedMetric {
    /// Tokens in the selected buckets.
    Tokens,
    /// Distinct requests.
    Calls,
    /// Distinct owning sessions.
    Sessions,
    /// Known prices summed before rounding.
    Cost,
    /// Requests by price status, plus aborted requests.
    Coverage,
    /// Tokens in lines without a price.
    UnpricedTokens,
    /// Cache reads divided by total prompt tokens.
    CacheReadShare,
    /// Requests after a gap longer than the previous cache lifetime.
    CacheMisses,
    /// Cache writes after such a gap.
    CacheRebuildCost,
}

/// A metric, defined once: charts, alerts, the API and MCP all read this definition.
///
/// SQL records limit each read to the tenant and range and output
/// `tenant_id`, `ts` (`DateTime64(9, 'UTC')`, the sample's start, which places a record in its
/// bucket), `sample` (the id of the thing a value is over, such as the call, counted by
/// `uniqExact`), one column per dimension, and every column a value reads. The store runs SQL as the site's feature reader. A counted metric
/// reads the table of that same tenant.
/// Owned strings, because extensions will load definitions from their spec files;
/// [`MetricDef::check`] holds the rules a definition keeps, which [`Registry::new`] checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetricDef {
    /// Its id, prefixed by its owner.
    pub id: MetricId,
    /// What it measures, for API docs and MCP tool descriptions.
    pub description: Box<str>,
    /// The data class of its values.
    pub class: DataClass,
    /// The dimensions, in output order.
    pub dimensions: Box<[Dimension]>,
    /// Where its records come from.
    pub source: MetricSource,
    /// The values, in output order.
    pub values: Box<[MetricValue]>,
}

impl Dimension {
    /// The dimension `name`, which a query may group across. Panics when `name` isn't a plain
    /// identifier.
    pub fn optional(name: &str, description: &str, class: DataClass) -> Self {
        Self {
            name: name.parse().expect("a plain identifier"),
            description: description.into(),
            class,
            is_required: false,
        }
    }
}

/// `expression` as a dimension's column `name`: nullable text, null for unknown or empty.
pub fn dimension_column_sql(expression: &str, name: &str) -> String {
    format!("CAST(nullIf(toString({expression}), '') AS Nullable(String)) AS {name}")
}

/// What a value aggregates, which says whether it adds up and what it is in an empty bucket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Aggregate {
    /// A count or sum of records: adds up, 0 in an empty bucket.
    Sum,
    /// A count of distinct samples: 0 in an empty bucket, but a sample in two groups counts in
    /// each.
    DistinctCount,
    /// A quantile or a ratio: doesn't add up, a gap in an empty bucket.
    Statistic,
}

/// A percentile a value reports: p50, p95 or p99, the only ones scry reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Percentile {
    /// The median.
    P50,
    /// The 95th percentile.
    P95,
    /// The 99th percentile.
    P99,
}

impl Percentile {
    /// The level as a quantile function's parameter.
    fn level(self) -> &'static str {
        match self {
            Self::P50 => "0.5",
            Self::P95 => "0.95",
            Self::P99 => "0.99",
        }
    }
}

/// `p50`, `p95` or `p99`, as value names and descriptions write it.
impl fmt::Display for Percentile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::P50 => "p50",
            Self::P95 => "p95",
            Self::P99 => "p99",
        })
    }
}

impl MetricValue {
    /// The value `name`, whose `is_additive` and `empty_bucket` follow from `aggregate`. Panics
    /// when `name` isn't a plain identifier.
    pub fn new(
        name: &str,
        description: &str,
        unit: MetricUnit,
        sql: &str,
        aggregate: Aggregate,
    ) -> Self {
        let (is_additive, empty_bucket) = match aggregate {
            Aggregate::Sum => (true, EmptyBucket::Zero),
            Aggregate::DistinctCount => (false, EmptyBucket::Zero),
            Aggregate::Statistic => (false, EmptyBucket::Gap),
        };
        Self {
            name: name.parse().expect("a plain identifier"),
            description: description.into(),
            unit,
            sql: sql.into(),
            is_additive,
            empty_bucket,
        }
    }

    /// The value `name`: the `percentile` of the records' `column`, in milliseconds, by
    /// `quantileExactInclusive`, linear between the nearest records, so a direct quantile over the
    /// same rows answers the same. Panics when `name` isn't a plain identifier.
    pub fn percentile_ms(
        name: &str,
        description: &str,
        column: &str,
        percentile: Percentile,
    ) -> Self {
        let level = percentile.level();
        Self::new(
            name,
            description,
            MetricUnit::Milliseconds,
            &format!("quantileExactInclusiveOrNull({level})(toFloat64({column}))"),
            Aggregate::Statistic,
        )
    }
}

impl MetricDef {
    /// The metadata-class metric `id`. Panics when `id` isn't a valid metric id.
    pub fn new_meta(
        id: &str,
        description: &str,
        dimensions: Vec<Dimension>,
        records: String,
        values: Vec<MetricValue>,
    ) -> Self {
        Self {
            id: id.parse().expect("a valid metric id"),
            description: description.into(),
            class: DataClass::Meta,
            dimensions: dimensions.into_boxed_slice(),
            source: MetricSource::Sql(records.into()),
            values: values.into_boxed_slice(),
        }
    }
}

/// One question to a metric; the caller looks the metric up by id in the [`Registry`] and
/// compiles the question with its definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetricQuery {
    /// The time range.
    pub range: TimeRange,
    /// What the rows are: points over time, one total per group, or a table.
    pub shape: QueryShape,
    /// Equality filters on the metric's dimensions: a dimension's filters match any of their
    /// values, and every filtered dimension must match. A filter may name a dimension `group_by`
    /// drops, and a repeated filter counts once.
    pub filters: Box<[DimensionFilter]>,
    /// The dimensions to keep: `None` keeps every one, and an empty list keeps none, so the
    /// values are computed over every group merged.
    pub group_by: Option<Box<[ColumnName]>>,
    /// The run of series to answer.
    pub page: Page,
}

impl DimensionFilter {
    /// Match any selected value of a dimension and require a match on every
    /// filtered dimension, even those dropped by the grouping.
    pub fn by_dimension(filters: &[Self]) -> BTreeMap<&str, BTreeSet<&str>> {
        let mut values: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
        for filter in filters {
            values
                .entry(filter.dimension.as_str())
                .or_default()
                .insert(filter.value.as_str());
        }
        values
    }
}

/// Whether a query grouped by `group_by` keeps the dimension `name`: every one when `group_by`
/// is `None`.
fn keeps(group_by: Option<&[ColumnName]>, name: &ColumnName) -> bool {
    group_by.is_none_or(|kept| kept.contains(name))
}

/// What a query's rows are.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum QueryShape {
    /// A point per bucket of the range for each group, ordered by the dimensions, then time.
    Series {
        /// The span of each point.
        bucket: CalendarBucket,
        /// The zone whose calendar cuts the buckets.
        time_zone: TimeZone,
    },
    /// One row per group over the whole range, ordered by the dimensions.
    Totals,
    /// The first groups by one value, over the whole range.
    Table(TableOrder),
}

/// Keeps rows whose `dimension` equals `value`, or another filter's value on that dimension; a
/// row whose dimension is unknown never does.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DimensionFilter {
    /// A dimension of the metric.
    pub dimension: ColumnName,
    /// The value it must equal.
    pub value: String,
}

/// The rows of a table: the groups ordered by one value.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TableOrder {
    /// The value to order by.
    pub value: ColumnName,
    /// Which end comes first.
    pub direction: SortDirection,
}

/// Which end of an order comes first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SortDirection {
    /// Smallest first.
    Ascending,
    /// Largest first.
    Descending,
}

impl SortDirection {
    const fn as_sql(self) -> &'static str {
        match self {
            Self::Ascending => "ASC",
            Self::Descending => "DESC",
        }
    }
}

/// How many series a page holds when the caller names no size.
pub const DEFAULT_PAGE_SIZE: u32 = 100;

/// The most series a page holds.
pub const PAGE_SIZE_MAX: u32 = 1000;

/// The most buckets a series' range holds, so no group answers more points.
///
/// Compile counts a range's length in whole buckets of their length outside a daylight-saving
/// change (a day as 24 hours), rounded up, plus three for the partial first and last buckets and
/// one change's shorter bucket.
pub const BUCKETS_MAX: u32 = 2_000;

/// The most points a series page holds: it holds at most `POINTS_MAX / bucket_bound` series,
/// `bucket_bound` being the range's bucket bound that [`BUCKETS_MAX`] limits, so the point cap
/// becomes the next page.
pub const POINTS_MAX: u32 = 100_000;

/// How many series a page holds, 1 to [`PAGE_SIZE_MAX`]; [`DEFAULT_PAGE_SIZE`] by default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageSize(NonZeroU32);

/// A page size outside 1 to [`PAGE_SIZE_MAX`].
#[derive(Debug, Error, PartialEq, Eq)]
#[error("a page holds 1 to {PAGE_SIZE_MAX} series, not {series}")]
pub struct InvalidPageSizeError {
    series: u32,
}

impl PageSize {
    /// A page of `series`.
    pub fn new(series: u32) -> Result<Self, InvalidPageSizeError> {
        NonZeroU32::new(series)
            .filter(|series| series.get() <= PAGE_SIZE_MAX)
            .map(Self)
            .ok_or(InvalidPageSizeError { series })
    }

    /// The series count.
    pub const fn get(self) -> u32 {
        self.0.get()
    }
}

impl Default for PageSize {
    fn default() -> Self {
        Self(NonZeroU32::new(DEFAULT_PAGE_SIZE).expect("the default is not zero"))
    }
}

/// Which run of an answer's series a query reads: up to `size` whole series from the
/// `offset`-th, in the answer's order. The first page, offset 0, by default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Page {
    /// How many series come before the page.
    pub offset: u64,
    /// The most series the page holds.
    pub size: PageSize,
}

/// Hand-written SQL with its parameters bound, never interpolated into the text: a write, or
/// a read whose rows the caller ignores.
///
/// ClickHouse SQL names its placeholders (`{name:Type}`), each bound by name; Postgres SQL
/// numbers them (`$1`, `$2`), bound in `params` order. Built by this crate's queries and by
/// feature crates, whose SQL is first-party: the stores enforce the tenant beneath it.
#[must_use = "a statement does nothing until the store runs it"]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Statement {
    sql: Box<str>,
    params: Box<[Param]>,
}

impl Statement {
    /// `sql` with the values of its placeholders.
    pub fn new(sql: impl Into<Box<str>>, params: Vec<Param>) -> Self {
        Self {
            sql: sql.into(),
            params: params.into(),
        }
    }

    /// The SQL, with its placeholders.
    pub fn sql(&self) -> &str {
        &self.sql
    }

    /// The values of its placeholders.
    pub fn params(&self) -> &[Param] {
        &self.params
    }
}

/// A [`Statement`] whose rows read as `R`: a plain serde struct with
/// `#[serde(deny_unknown_fields)]`, which the store decodes strictly, so a missing, unknown or
/// mistyped column fails the read.
///
/// A query that reads a records view or a metric's records is built [`over`](Self::over) its
/// range, which the store sends to ClickHouse as the settings `SQL_scry_from` and `SQL_scry_to`
/// ([`tenant_and_range_sql`]); one built with [`new`](Self::new) reads none. Postgres takes no
/// range.
#[must_use = "a compiled query does nothing until the store runs it"]
pub struct CompiledQuery<R> {
    statement: Statement,
    range: Option<TimeRange>,
    row: PhantomData<fn() -> R>,
}

impl<R> CompiledQuery<R> {
    /// `sql` with the values of its placeholders, read as `R`, over no range: a read of no
    /// records view and no metric's records.
    pub fn new(sql: impl Into<Box<str>>, params: Vec<Param>) -> Self {
        Self {
            statement: Statement::new(sql, params),
            range: None,
            row: PhantomData,
        }
    }

    /// `sql` with the values of its placeholders, read as `R`, over `range`, which its views and
    /// records read.
    pub fn over(range: TimeRange, sql: impl Into<Box<str>>, params: Vec<Param>) -> Self {
        Self {
            statement: Statement::new(sql, params),
            range: Some(range),
            row: PhantomData,
        }
    }

    /// The range its views and records read; `None` when it reads none.
    pub fn range(&self) -> Option<TimeRange> {
        self.range
    }

    /// The SQL, with its placeholders.
    pub fn sql(&self) -> &str {
        self.statement.sql()
    }

    /// The values of its placeholders.
    pub fn params(&self) -> &[Param] {
        self.statement.params()
    }
}

impl<R> Clone for CompiledQuery<R> {
    fn clone(&self) -> Self {
        Self {
            statement: self.statement.clone(),
            range: self.range,
            row: PhantomData,
        }
    }
}

impl<R> fmt::Debug for CompiledQuery<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompiledQuery")
            .field("sql", &self.sql())
            .field("params", &self.params())
            .field("range", &self.range())
            .finish()
    }
}

impl<R> PartialEq for CompiledQuery<R> {
    fn eq(&self, other: &Self) -> bool {
        self.statement == other.statement && self.range == other.range
    }
}

impl<R> Eq for CompiledQuery<R> {}

/// A compiled metric query and the page it reads.
#[must_use = "a compiled query does nothing until the store runs it"]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledMetric {
    /// The statement. Its rows hold the page's series and, when the answer has a next page, the
    /// first series of that page, which [`CompiledMetric::page`] cuts off; read the page with
    /// scry-store's `ClickHouse::fetch_page`, and the statement itself only to inspect its rows.
    pub query: CompiledQuery<MetricRow>,
    page: Page,
    series_max: u32,
}

impl CompiledMetric {
    /// The most series the page holds: the page's size, or for a series fewer, so its series'
    /// buckets hold no more than [`POINTS_MAX`] points.
    pub fn series_max(&self) -> u32 {
        self.series_max
    }

    /// The page of the answer from `rows`, the statement's rows in their order: its series'
    /// rows, and the page after it when the rows hold a series past [`Self::series_max`].
    pub fn page(&self, mut rows: Vec<MetricRow>) -> MetricPage {
        // A series' rows are consecutive and ordered by dimensions, then start, so a change of
        // dimensions starts the next series; a total's or a table's rows each are one.
        let series_max = usize::try_from(self.series_max).expect("a page size fits a usize");
        let mut series = rows.chunk_by(|a, b| a.dimensions == b.dimensions);
        let len = series
            .by_ref()
            .take(series_max)
            .map(<[MetricRow]>::len)
            .sum();
        let next = series.next().map(|_| Page {
            offset: self.page.offset + u64::from(self.series_max),
            size: self.page.size,
        });
        rows.truncate(len);
        MetricPage {
            rows,
            next,
            undated: Vec::new(),
        }
    }
}

/// One page of a metric's answer.
#[derive(Clone, Debug, PartialEq)]
pub struct MetricPage {
    /// The page's rows, in the statement's order, each series' rows consecutive.
    pub rows: Vec<MetricRow>,
    /// Per-series range totals with no known local day, in the same order as the series.
    pub undated: Vec<MetricRow>,
    /// The page after it, of the same size; `None` on the last.
    pub next: Option<Page>,
}

/// One bound parameter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Param {
    /// The placeholder's name.
    pub name: Box<str>,
    /// Its value.
    pub value: ParamValue,
}

impl Param {
    /// The value `value` bound to the placeholder `name`.
    pub fn new(name: &str, value: ParamValue) -> Self {
        Self {
            name: name.into(),
            value,
        }
    }
}

/// A parameter's value, by the type its placeholder declares: ClickHouse's, or the Postgres
/// type in brackets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParamValue {
    /// `UUID` (`uuid`).
    Tenant(TenantId),
    /// An instant. ClickHouse binds `Int64` nanoseconds since the epoch, read with
    /// `fromUnixTimestamp64Nano({name:Int64}, 'UTC')`; Postgres binds a `timestamptz`.
    Instant(DateTime<Utc>),
    /// `UInt32` (`bigint`).
    UInt32(u32),
    /// `UInt64` (`bigint`, refused above `i64::MAX`).
    UInt64(u64),
    /// `Int64` (`bigint`).
    Int64(i64),
    /// `Bool` (`boolean`).
    Bool(bool),
    /// `String` (`text`).
    Text(String),
    /// `Array(String)` (`text[]`).
    TextList(Box<[String]>),
}

/// One row a compiled metric query returns: one group in one bucket.
///
/// A series returns a row for every bucket of every group, its empty buckets filled with 0
/// `samples` and each value as its [`EmptyBucket`] says.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricRow {
    /// The bucket's start, or the range's start when the query isn't a series. A bucket may
    /// start before the range does: a day or week at local midnight in the query's zone.
    pub start: DateTime<Utc>,
    /// The kept dimensions' values, in the definition's order; `None` where unknown.
    pub dimensions: Box<[Option<String>]>,
    /// How many distinct samples the values were computed from.
    pub samples: u64,
    /// The values, in the definition's order; `None` where a [`EmptyBucket::Gap`] value has no
    /// records, or isn't a finite number. Integers stay exact below 2^53.
    pub values: Box<[Option<f64>]>,
}

/// A query the definition can't answer.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum CompileError {
    /// A count has no equivalent statement over stored lines.
    #[error("this figure comes from scry's own count and has no SQL. Use a metric query instead")]
    NoSql,
    /// The range reaches outside what ClickHouse's calendar functions compute without
    /// wrapping.
    #[error("the range must start at or after {earliest} and end at or before {latest}")]
    RangeOutsideCalendar {
        /// The earliest start: 1970-01-01, or for a series a margin and one bucket later.
        earliest: DateTime<Utc>,
        /// The latest end: 2106-02-07T06:28:15Z, or for a series one bucket earlier.
        latest: DateTime<Utc>,
    },
    /// A bucket so wide that no range from 1970 to 2106 fits it.
    #[error("the bucket is wider than the calendar from 1970 to 2106 holds")]
    BucketWiderThanCalendar,
    /// A series whose range holds more than [`BUCKETS_MAX`] buckets.
    #[error("the range holds more than {BUCKETS_MAX} buckets")]
    TooManyBuckets,
    /// A filter names a dimension the metric doesn't have.
    #[error("metric {metric} has no dimension `{dimension}` to filter on")]
    UnknownFilterDimension {
        /// The metric.
        metric: MetricId,
        /// The name.
        dimension: ColumnName,
    },
    /// A `group_by` names a dimension the metric doesn't have.
    #[error("metric {metric} has no dimension `{dimension}` to keep")]
    UnknownGroupByDimension {
        /// The metric.
        metric: MetricId,
        /// The name.
        dimension: ColumnName,
    },
    /// A `group_by` drops a dimension every query must keep.
    #[error("metric {metric} must keep its dimension `{dimension}`")]
    RequiredDimensionDropped {
        /// The metric.
        metric: MetricId,
        /// The dimension.
        dimension: ColumnName,
    },
    /// A table order names a value the metric doesn't have.
    #[error("metric {metric} has no value `{value}`")]
    UnknownValue {
        /// The metric.
        metric: MetricId,
        /// The name.
        value: ColumnName,
    },
}

/// A definition that breaks a rule of [`MetricDef::check`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum InvalidMetricError {
    /// Two dimensions with one name.
    #[error("metric {metric} names two dimensions `{dimension}`")]
    DuplicateDimension {
        /// The metric.
        metric: MetricId,
        /// The name.
        dimension: ColumnName,
    },
    /// Two values with one name.
    #[error("metric {metric} names two values `{value}`")]
    DuplicateValue {
        /// The metric.
        metric: MetricId,
        /// The name.
        value: ColumnName,
    },
    /// A definition with no value.
    #[error("metric {metric} has no value")]
    NoValue {
        /// The metric.
        metric: MetricId,
    },
    /// A value that adds up but is null in an empty bucket, where a sum or a count is 0.
    #[error("metric {metric} has the additive value `{value}`, whose empty bucket is a gap")]
    AdditiveGap {
        /// The metric.
        metric: MetricId,
        /// The value.
        value: ColumnName,
    },
    /// The records or a value name a placeholder: they take no parameters ([`MetricSource::Sql`]).
    #[error(
        "metric {metric} names the placeholder `{placeholder}`, but records take no parameters"
    )]
    NamedPlaceholder {
        /// The metric.
        metric: MetricId,
        /// The placeholder, braces included.
        placeholder: Box<str>,
    },
}

/// The condition that limits a read to the reading tenant, from the `SQL_scry_tenant` setting.
///
/// The readers' profile pins the setting, and any other user must send it, so a read without it
/// fails instead of reading every tenant.
pub const TENANT_SQL: &str = "tenant_id = toUUID(getSetting('SQL_scry_tenant'))";

/// The condition that limits a read to the tenant its `tenant_id` parameter binds.
///
/// Link health, which runs as the store's own user, binds its tenant, and so does a whole-life
/// session read, whose caller has checked the tenant against the readers' pinned one:
/// [`TENANT_SQL`] in its many tenant conditions costs about 8 MiB a read.
pub const TENANT_PARAM_SQL: &str = "tenant_id = {tenant_id:UUID}";

/// The condition a read takes on `tenant_id`, written into its SQL as [`Display`](fmt::Display)
/// writes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TenantCondition {
    /// The reading tenant, from the `SQL_scry_tenant` setting: [`TENANT_SQL`].
    Setting,
    /// The tenant the `tenant_id` parameter binds ([`param`](Self::param)): [`TENANT_PARAM_SQL`].
    Bound,
}

impl TenantCondition {
    /// The `tenant_id` parameter that binds `tenant` for [`Bound`](Self::Bound).
    pub fn param(tenant: TenantId) -> Param {
        Param::new("tenant_id", ParamValue::Tenant(tenant))
    }
}

impl fmt::Display for TenantCondition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Setting => TENANT_SQL,
            Self::Bound => TENANT_PARAM_SQL,
        })
    }
}

/// The query range's start, inclusive, as a `DateTime64(9, 'UTC')` expression over the
/// `SQL_scry_from` setting.
///
/// The store sends the setting as nanoseconds since the epoch. The readers' profile defaults it
/// to `''`, so a read sent without a range fails.
pub const RANGE_START_SQL: &str =
    "fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC')";

/// The query range's end, exclusive, as a `DateTime64(9, 'UTC')` expression over the
/// `SQL_scry_to` setting, which the store sends as the start's is.
pub const RANGE_END_SQL: &str =
    "fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC')";

/// The restriction of a read to the reading tenant and the query range: [`TENANT_SQL`], then
/// `ts` from [`RANGE_START_SQL`], inclusive, to [`RANGE_END_SQL`], exclusive.
pub fn tenant_and_range_sql() -> String {
    format!("{TENANT_SQL} AND {}", ts_in_range_sql())
}

/// The restriction of `ts` to the query range: from [`RANGE_START_SQL`], inclusive, to
/// [`RANGE_END_SQL`], exclusive.
///
/// A read with a tenant condition of its own takes it as its row condition, so the read names the
/// tenant once.
pub fn ts_in_range_sql() -> String {
    format!("ts >= {RANGE_START_SQL} AND ts < {RANGE_END_SQL}")
}

impl MetricSource {
    /// The records query, if this measure is computed in SQL.
    pub fn sql(&self) -> Result<&str, CompileError> {
        match self {
            Self::Sql(sql) => Ok(sql),
            Self::Counted(_) => Err(CompileError::NoSql),
        }
    }
}

/// The first placeholder in `sql`, as ClickHouse reads one (`{name:Type}`).
fn first_placeholder(sql: &str) -> Option<&str> {
    sql.match_indices('{').find_map(|(open, _)| {
        let rest = &sql[open..];
        let placeholder = &rest[..=rest.find('}')?];
        placeholder[1..placeholder.len() - 1]
            .split_once(':')
            .is_some_and(|(name, _)| identifier(name.trim()).is_ok())
            .then_some(placeholder)
    })
}

/// The first instant ClickHouse's calendar functions handle: their `DateTime` results count
/// seconds from it in a `UInt32`.
const CALENDAR_START: DateTime<Utc> = DateTime::UNIX_EPOCH;

/// How far after [`CALENDAR_START`], beyond one bucket's longest span, a series' range must
/// start: weeks count from Monday 1970-01-05, and a zone's offset reaches 14 hours, so earlier
/// buckets would start before 1970 and wrap.
const BUCKET_MARGIN: TimeDelta = TimeDelta::days(5);

/// The last instant a `DateTime` holds, 2106-02-07T06:28:15Z.
const CALENDAR_LATEST: DateTime<Utc> =
    DateTime::from_timestamp(4_294_967_295, 0).expect("u32::MAX seconds is a valid instant");

impl MetricDef {
    /// Checks the rules every definition keeps: dimension names and value names each unique,
    /// at least one value, no additive value null in an empty bucket, and no placeholder in the
    /// records or a value ([`MetricSource::Sql`]). Compile writes a definition that breaks one into SQL
    /// ClickHouse refuses, or a sum that a page stacks across a gap.
    pub fn check(&self) -> Result<(), InvalidMetricError> {
        let metric = || self.id.clone();
        if let Some(dimension) = duplicate(self.dimensions.iter().map(|d| &d.name)) {
            return Err(InvalidMetricError::DuplicateDimension {
                metric: metric(),
                dimension: dimension.clone(),
            });
        }
        if let Some(value) = duplicate(self.values.iter().map(|v| &v.name)) {
            return Err(InvalidMetricError::DuplicateValue {
                metric: metric(),
                value: value.clone(),
            });
        }
        if self.values.is_empty() {
            return Err(InvalidMetricError::NoValue { metric: metric() });
        }
        if let Some(value) = self
            .values
            .iter()
            .find(|v| v.is_additive && v.empty_bucket == EmptyBucket::Gap)
        {
            return Err(InvalidMetricError::AdditiveGap {
                metric: metric(),
                value: value.name.clone(),
            });
        }
        let placeholder = self
            .source
            .sql()
            .into_iter()
            .chain(self.values.iter().map(|v| &*v.sql))
            .find_map(first_placeholder);
        match placeholder {
            Some(placeholder) => Err(InvalidMetricError::NamedPlaceholder {
                metric: metric(),
                placeholder: placeholder.into(),
            }),
            None => Ok(()),
        }
    }

    /// Check a question against either source. Returns the number of groups
    /// that fit on this page, including the limit on total points.
    pub fn series_limit(&self, query: &MetricQuery) -> Result<u32, CompileError> {
        self.check_group_by(query.group_by.as_deref())?;
        let bound = query.shape.bucket_bound(query.range)?;
        self.check_filters(&query.filters)?;
        if let QueryShape::Table(order) = &query.shape {
            self.value(&order.value)?;
        }
        let size = query.page.size.get();
        Ok(bound.map_or(size, |count| size.min(POINTS_MAX / count)))
    }

    /// Compiles `query` into one statement over its range, every value bound as a parameter. The
    /// statement names no tenant: the records limit each read to the reading tenant ([`MetricSource::Sql`]).
    ///
    /// Rows come ordered by the kept dimensions, then start, or for a table by the ordered value
    /// with the dimensions breaking ties. A series has a row for every bucket of each group; with
    /// no records, one that keeps no dimension is one group of empty buckets, and any other has
    /// no rows. The rows hold the page's groups and one more when the answer goes on
    /// ([`CompiledMetric`]); a series that keeps no dimension is one group, which every page
    /// answers. Fails on a range outside 1970 to 2106 (exactly:
    /// [`CompileError::RangeOutsideCalendar`]), a series of more than [`BUCKETS_MAX`] buckets, a
    /// name that is no dimension or value, and a dropped required dimension. Names reach the SQL
    /// text backquoted: they are identifiers the definition checked.
    pub fn compile(&self, query: &MetricQuery) -> Result<CompiledMetric, CompileError> {
        let group_by = query.group_by.as_deref();
        let series_max = self.series_limit(query)?;
        let Filtered { conditions, values } = Self::filtered(&query.filters);
        let mut params: Vec<Param> = values
            .into_iter()
            .map(|v| Param::new(&v.name, ParamValue::Text(v.value)))
            .collect();

        // The grouped columns, under aliases no identifier can spell, so none hides a records
        // column from the values, the filters or the dimensions.
        let dimensions = self.kept_sql(group_by);
        let mut columns = format!(
            "tuple({dimensions}) AS `metric.dimensions`, uniqExact(sample) AS `metric.samples`"
        );
        for v in &self.values {
            write!(columns, ", ({}) AS `value.{}`", v.sql, v.name).expect("writing to a String");
        }
        let from = format!(
            "FROM ({}) WHERE {}",
            self.source.sql()?,
            conditions.join(" AND ")
        );

        // Each shape's rows, the start each reports, and whether they page: a merged series is
        // one group, which no page passes.
        let (grid, start, rows, is_paged) = match &query.shape {
            QueryShape::Series { bucket, time_zone } => {
                params.extend(bucket.sql_params(time_zone));
                let is_merged = self.kept(group_by).next().is_none();
                let grid = bucket.grid_sql(
                    &format!("toUnixTimestamp64Nano({RANGE_START_SQL})"),
                    &format!("toUnixTimestamp64Nano({RANGE_END_SQL})"),
                );
                (
                    format!("WITH {grid} AS `metric.grid` "),
                    "`metric.grid`[`metric.bucket`]".to_owned(),
                    series_rows_sql(*bucket, &columns, &from, is_merged),
                    !is_merged,
                )
            }
            QueryShape::Totals => {
                let rows = format!(
                    "SELECT {columns} {from} GROUP BY `metric.dimensions` \
                     ORDER BY `metric.dimensions` {PAGE_LIMIT_SQL}"
                );
                (String::new(), RANGE_START_SQL.to_owned(), rows, true)
            }
            QueryShape::Table(table) => {
                let value = self.value(&table.value)?;
                let rows = format!(
                    "SELECT {columns} {from} GROUP BY `metric.dimensions` \
                     ORDER BY `value.{}` {}, `metric.dimensions` {PAGE_LIMIT_SQL}",
                    value.name,
                    table.direction.as_sql()
                );
                (String::new(), RANGE_START_SQL.to_owned(), rows, true)
            }
        };
        if is_paged {
            params.extend([
                param("page_offset", ParamValue::UInt64(query.page.offset)),
                param("series_max", ParamValue::UInt32(series_max)),
            ]);
        }

        // One row shape whatever the shape: the outer projection keeps the inner order and
        // reads only the dotted aliases, so a dimension named `start` reads as itself.
        let values = self
            .values
            .iter()
            .map(|v| format!("`value.{}`", v.name))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "{grid}SELECT {start} AS start, `metric.dimensions` AS dimensions, \
             `metric.samples` AS samples, tuple({values}) AS `values` FROM ({rows})"
        );
        Ok(CompiledMetric {
            query: CompiledQuery::over(query.range, sql, params),
            page: query.page,
            series_max,
        })
    }

    /// Compiles the SQL monitor statement that reads the rows a totals query of `filters`, kept to
    /// `group_by`, reads for the value `value_name`: a column per kept dimension (empty where its value
    /// is unknown), then `samples` and `value`, one row per group and no page. The statement
    /// reads its range and tenant as every SQL monitor's does, so its run answers to the run's
    /// own row limit. Fails as [`compile`](Self::compile) does on a name that is no dimension or
    /// value and on a dropped required dimension.
    pub fn compile_monitor_statement(
        &self,
        value_name: &ColumnName,
        filters: &[DimensionFilter],
        group_by: &[ColumnName],
    ) -> Result<MonitorStatement, CompileError> {
        let group_by = Some(group_by);
        self.check_group_by(group_by)?;
        let value = self.value(value_name)?;
        self.check_filters(filters)?;
        let Filtered { conditions, values } = Self::filtered(filters);
        let parameters = values
            .into_iter()
            .map(|v| MonitorParameter {
                name: v.name,
                r#type: FILTER_TYPE,
                value: v.value,
            })
            .collect();

        // One clause to a line, so a person reads the statement the metric compiled to.
        let kept = self
            .kept(group_by)
            .enumerate()
            .map(|(at, d)| {
                // An unknown dimension reads as the empty string, as a metric's groups spell it.
                format!(
                    "    ifNull(tupleElement(`metric.dimensions`, {}), '') AS `{}`",
                    at + 1,
                    d.name
                )
            })
            .chain([
                "    `metric.samples` AS samples".to_owned(),
                format!("    `value.{}` AS value", value.name),
            ])
            .collect::<Vec<_>>()
            .join(",\n");
        let sql = format!(
            "SELECT\n{kept}\nFROM (\n    SELECT\n        tuple({}) AS `metric.dimensions`,\n        \
             uniqExact(sample) AS `metric.samples`,\n        ({}) AS `value.{}`\n    FROM ({})\n    \
             WHERE {}\n    GROUP BY `metric.dimensions`\n    ORDER BY `metric.dimensions`\n)",
            self.kept_sql(group_by),
            value.sql,
            value.name,
            self.source.sql()?,
            conditions.join("\n      AND ")
        );
        Ok(MonitorStatement { sql, parameters })
    }

    /// The dimensions `query` keeps, in the definition's order: the order of each row's
    /// dimension values.
    pub fn kept_dimensions<'a>(
        &'a self,
        query: &'a MetricQuery,
    ) -> impl Iterator<Item = &'a Dimension> {
        self.kept(query.group_by.as_deref())
    }

    /// The dimensions a query grouped by `group_by` keeps, in the definition's order.
    fn kept<'a>(
        &'a self,
        group_by: Option<&'a [ColumnName]>,
    ) -> impl Iterator<Item = &'a Dimension> {
        self.dimensions
            .iter()
            .filter(move |d| keeps(group_by, &d.name))
    }

    /// The kept dimensions as backquoted column names, comma separated.
    fn kept_sql(&self, group_by: Option<&[ColumnName]>) -> String {
        self.kept(group_by)
            .map(|d| format!("`{}`", d.name))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Refuses a `group_by` naming no dimension or dropping a required one.
    fn check_group_by(&self, group_by: Option<&[ColumnName]>) -> Result<(), CompileError> {
        for name in group_by.into_iter().flatten() {
            if self.dimension(name).is_none() {
                return Err(CompileError::UnknownGroupByDimension {
                    metric: self.id.clone(),
                    dimension: name.clone(),
                });
            }
        }
        match self
            .dimensions
            .iter()
            .find(|d| d.is_required && !keeps(group_by, &d.name))
        {
            Some(dropped) => Err(CompileError::RequiredDimensionDropped {
                metric: self.id.clone(),
                dimension: dropped.name.clone(),
            }),
            None => Ok(()),
        }
    }

    /// The `WHERE` conditions of a read of `filters` over the range, and the values they bind:
    /// one `IN` per filtered dimension, which may be a dropped one, and one parameter per
    /// distinct value, since a dimension matches any of its values and every dimension must match.
    fn filtered(filters: &[DimensionFilter]) -> Filtered {
        let mut conditions = vec![ts_in_range_sql()];
        let mut bound = Vec::new();
        for (dimension, values) in DimensionFilter::by_dimension(filters) {
            let mut placeholders = Vec::with_capacity(values.len());
            for value in values {
                let name = format!("filter_{}", bound.len());
                placeholders.push(format!("{{{name}:{FILTER_TYPE}}}"));
                bound.push(FilterValue {
                    name: name.into(),
                    value: value.to_owned(),
                });
            }
            conditions.push(format!("`{dimension}` IN ({})", placeholders.join(", ")));
        }
        Filtered {
            conditions,
            values: bound,
        }
    }

    /// The dimension named `name`.
    fn dimension(&self, name: &ColumnName) -> Option<&Dimension> {
        self.dimensions.iter().find(|d| d.name == *name)
    }

    fn check_filters(&self, filters: &[DimensionFilter]) -> Result<(), CompileError> {
        for filter in filters {
            if self.dimension(&filter.dimension).is_none() {
                return Err(CompileError::UnknownFilterDimension {
                    metric: self.id.clone(),
                    dimension: filter.dimension.clone(),
                });
            }
        }
        Ok(())
    }

    /// The value named `name`.
    fn value(&self, name: &ColumnName) -> Result<&MetricValue, CompileError> {
        self.values
            .iter()
            .find(|v| v.name == *name)
            .ok_or_else(|| CompileError::UnknownValue {
                metric: self.id.clone(),
                value: name.clone(),
            })
    }
}

/// The ClickHouse type of each filter value's placeholder.
const FILTER_TYPE: &str = "String";

/// The conditions a read of some filters carries, and the filter values they bind.
struct Filtered {
    conditions: Vec<String>,
    values: Vec<FilterValue>,
}

/// One filter value a read binds: its placeholder's name and the value's text.
struct FilterValue {
    name: Box<str>,
    value: String,
}

/// A SQL monitor's statement over a metric's records and the filter values it binds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorStatement {
    /// The statement, one clause to a line, which reads its range from settings.
    pub sql: String,
    /// The value of each placeholder it names, in the order it first names them.
    pub parameters: Vec<MonitorParameter>,
}

/// One filter value a [`MonitorStatement`] binds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorParameter {
    /// The placeholder's name.
    pub name: Box<str>,
    /// Its ClickHouse type, as the placeholder spells it.
    pub r#type: &'static str,
    /// The value, as ClickHouse reads the type's text.
    pub value: String,
}

/// The page of a totals or table query, after its ordering: its series and the next page's first.
const PAGE_LIMIT_SQL: &str = "LIMIT {series_max:UInt32} + 1 OFFSET {page_offset:UInt64}";

/// The first name `names` holds twice.
fn duplicate<'a>(names: impl Iterator<Item = &'a ColumnName>) -> Option<&'a ColumnName> {
    let mut seen = BTreeSet::new();
    names.into_iter().find(|name| !seen.insert(*name))
}

impl QueryShape {
    /// The most buckets a series over the query's range holds, or `None` for totals and tables, as
    /// [`BUCKETS_MAX`] counts them. Refuses a range ClickHouse's calendar functions can't bucket
    /// without wrapping, and a series whose range holds more than [`BUCKETS_MAX`] buckets.
    pub fn bucket_bound(&self, range: TimeRange) -> Result<Option<u32>, CompileError> {
        let Self::Series { bucket, .. } = self else {
            return check_bounds(range, CALENDAR_START, CALENDAR_LATEST).map(|()| None);
        };

        // A bucket starts up to its longest span, plus a margin for week alignment and zone
        // offsets, before the range does.
        let earliest = bucket
            .longest()
            .and_then(|longest| CALENDAR_START.checked_add_signed(BUCKET_MARGIN + longest))
            .filter(|earliest| *earliest < CALENDAR_LATEST)
            .ok_or(CompileError::BucketWiderThanCalendar)?;
        check_bounds(range, earliest, CALENDAR_LATEST)?;

        bucket
            .count_bound(range)
            .filter(|&buckets| buckets <= BUCKETS_MAX)
            .map(Some)
            .ok_or(CompileError::TooManyBuckets)
    }
}

/// Refuses a range starting before `earliest` or ending after `latest`.
fn check_bounds(
    range: TimeRange,
    earliest: DateTime<Utc>,
    latest: DateTime<Utc>,
) -> Result<(), CompileError> {
    if range.start() >= earliest && range.end() <= latest {
        Ok(())
    } else {
        Err(CompileError::RangeOutsideCalendar { earliest, latest })
    }
}

impl CalendarBucket {
    /// The most buckets a series over `range` cuts, as [`BUCKETS_MAX`] counts them: the whole
    /// buckets the range spans, rounded up, and three for the partial first and last ones and a
    /// daylight-saving change; `None` when the count or one bucket's length overflows.
    fn count_bound(self, range: TimeRange) -> Option<u32> {
        let nanoseconds =
            |span: TimeDelta| span.num_nanoseconds().and_then(|ns| u64::try_from(ns).ok());
        let whole =
            nanoseconds(range.end() - range.start())?.div_ceil(nanoseconds(self.nominal()?)?);
        u32::try_from(whole.checked_add(3)?).ok()
    }

    /// The values of the placeholders [`Self::start_sql`] and [`Self::grid_sql`] read, for this
    /// bucket cut in `time_zone`: `{bucket_count:UInt32}`, `{time_zone:String}` and
    /// `{grid_step_ns:Int64}`.
    pub fn sql_params(self, time_zone: &TimeZone) -> [Param; 3] {
        [
            param("time_zone", ParamValue::Text(time_zone.as_str().to_owned())),
            param("bucket_count", ParamValue::UInt32(self.count().get())),
            param("grid_step_ns", ParamValue::Int64(grid_step_ns(self.unit()))),
        ]
    }

    /// The start of the bucket holding `instant`, a `DateTime64` expression, as a `DateTime` in
    /// the query's zone: the type `WITH FILL` steps through in that zone's calendar. It reads
    /// `{bucket_count:UInt32}` and `{time_zone:String}` ([`Self::sql_params`]).
    pub fn start_sql(self, instant: &str) -> String {
        let start = format!(
            "toStartOfInterval({instant}, INTERVAL {{bucket_count:UInt32}} {}, {{time_zone:String}})",
            self.unit().as_sql()
        );
        match self.unit() {
            // A week's start is a `Date`; its local midnight is the bucket's start.
            BucketUnit::Week => format!("toDateTime({start}, {{time_zone:String}})"),
            BucketUnit::Minute | BucketUnit::Hour | BucketUnit::Day => start,
        }
    }

    /// The start of every bucket that overlaps the range from `start` to `end`, each an `Int64`
    /// SQL expression of nanoseconds since the epoch, `end` excluded, ascending, as an
    /// `Array(DateTime)`. It reads `{bucket_count:UInt32}`, `{time_zone:String}` and
    /// `{grid_step_ns:Int64}` ([`Self::sql_params`]).
    pub fn grid_sql(self, start: &str, end: &str) -> String {
        // The starts of instants sampled from the range's start every `grid_step_ns`, and of the
        // range's last instant: a bucket inside the range holds a sample, and one cut by either end
        // holds that end, in any zone and across any offset change.
        format!(
            "(SELECT arraySort(groupArray(DISTINCT {})) FROM (SELECT fromUnixTimestamp64Nano(\
             least({start} + number * {{grid_step_ns:Int64}}, {end} - 1), 'UTC') AS `metric.sample` \
             FROM numbers(intDiv({end} - {start} - 1, {{grid_step_ns:Int64}}) + 2)))",
            self.start_sql("`metric.sample`")
        )
    }
}

/// A series' rows of `columns` over the records `from` reads, each group filled with a row per
/// bucket of the grid: the page's groups and the one after, or for a series that keeps no
/// dimension (`is_merged`) its one group, which with no records is one group of empty buckets.
///
/// `WITH FILL` writes all of a block's gaps before a `LIMIT` reads any row, so each group fills
/// by its index into the grid, one row per bucket, after the groups outside the page are
/// dropped. The grid holds every record's start, so a start it lacks (index 0) fails the query.
fn series_rows_sql(bucket: CalendarBucket, columns: &str, from: &str, is_merged: bool) -> String {
    // With no rows to fill, `WITH FILL` still writes every bucket, each column at its default:
    // the merged series' one group, or else a group of null dimensions no record has. A filled
    // row copies the sort key before the bucket, so only that group's rows are of group 0.
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "ClickHouse placeholders, not format arguments"
    )]
    let (page, records_only) = if is_merged {
        ("", "")
    } else {
        (
            " WHERE `metric.group` > {page_offset:UInt64} AND `metric.group` <= \
             {page_offset:UInt64} + {series_max:UInt32} + 1",
            " WHERE `metric.group` > 0",
        )
    };
    // The guard reads an aggregate, `count() > 0`, so ClickHouse can't push it beneath the
    // grouping into a table read, where it would meet rows the tenant and range leave out.
    format!(
        "SELECT * FROM (SELECT * FROM (SELECT indexOfAssumeSorted(`metric.grid`, {}) AS \
         `metric.bucket`, {columns}, dense_rank() OVER (ORDER BY `metric.dimensions`) AS \
         `metric.group` {from} GROUP BY `metric.dimensions`, `metric.bucket` HAVING \
         throwIf(`metric.bucket` = 0 AND count() > 0, \
         'a bucket start is missing from the series grid') = 0)\
         {page} ORDER BY `metric.dimensions`, `metric.group`, `metric.bucket` \
         WITH FILL FROM 1 TO length(`metric.grid`) + 1){records_only}",
        bucket.start_sql("ts")
    )
}

/// How far apart a series' grid samples its range for buckets of `unit`, in nanoseconds: no
/// longer than any bucket of the unit lasts.
///
/// Measured on ClickHouse's `toStartOfInterval` from 1970 to 2106: over all 598 of its zones, no
/// minute bucket lasts under 30 seconds (Africa/Monrovia, which cuts minutes from each local
/// midnight, on 1972-01-07, whose day ended 44.5 minutes short); over 492 of them, no hour bucket
/// under 15 minutes (America/Guyana's 45-minute change, 1975). For every zone's changes from 1970
/// to 2040 no day lasts under 17 hours (Antarctica/Vostok, 1994), and a skipped day leaves a bucket
/// of several days at least 24 hours.
const fn grid_step_ns(unit: BucketUnit) -> i64 {
    match unit {
        // Half the shortest, for margin: a 30-minute series at `BUCKETS_MAX` samples 240,000
        // instants, in under 30 ms and 7 MB.
        BucketUnit::Minute => 15_000_000_000,
        BucketUnit::Hour => 900_000_000_000,
        BucketUnit::Day | BucketUnit::Week => 43_200_000_000_000,
    }
}

fn param(name: &str, value: ParamValue) -> Param {
    Param {
        name: name.into(),
        value,
    }
}

/// Every metric the server knows, by id.
#[derive(Clone, Debug, Default)]
pub struct Registry {
    metrics: BTreeMap<MetricId, MetricDef>,
}

/// Definitions a registry can't hold.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum InvalidRegistryError {
    /// Two definitions with one id.
    #[error("metric {id} is defined twice")]
    DuplicateMetric {
        /// The id.
        id: MetricId,
    },
    /// A definition that breaks a rule of [`MetricDef::check`].
    #[error(transparent)]
    InvalidMetric(#[from] InvalidMetricError),
}

impl Registry {
    /// Builds the registry, checking each definition ([`MetricDef::check`]) and refusing two
    /// with one id.
    pub fn new(defs: impl IntoIterator<Item = MetricDef>) -> Result<Self, InvalidRegistryError> {
        let mut metrics = BTreeMap::new();
        for def in defs {
            def.check()?;
            if let Some(old) = metrics.insert(def.id.clone(), def) {
                return Err(InvalidRegistryError::DuplicateMetric { id: old.id });
            }
        }
        Ok(Self { metrics })
    }

    /// The metric with `id`.
    pub fn get(&self, id: &MetricId) -> Option<&MetricDef> {
        self.metrics.get(id)
    }

    /// Every metric, by id.
    pub fn iter(&self) -> impl Iterator<Item = &MetricDef> {
        self.metrics.values()
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone as _;
    use proptest::prelude::*;

    use super::*;

    #[test]
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "ClickHouse placeholders, not format arguments"
    )]
    fn compiled_queries_are_equal_by_sql_and_parameters() {
        let query = |sql: &str, value: u32| {
            CompiledQuery::<()>::new(
                sql,
                vec![Param {
                    name: "n".into(),
                    value: ParamValue::UInt32(value),
                }],
            )
        };
        assert_eq!(query("SELECT {n:UInt32}", 1), query("SELECT {n:UInt32}", 1));
        assert_ne!(query("SELECT {n:UInt32}", 1), query("SELECT {n:UInt32}", 2));
        assert_ne!(
            query("SELECT {n:UInt32}", 1),
            query("SELECT 1 + {n:UInt32}", 1)
        );
    }

    #[test]
    fn a_column_name_is_a_plain_identifier() {
        for name in ["model", "_x", "cache_write_5m", "A1"] {
            assert_eq!(
                name.parse().map(|n: ColumnName| n.to_string()),
                Ok(name.to_owned())
            );
        }
        for text in ["", "1a", "a b", "a-b", "a.b", "a`b", "é", "model)"] {
            assert!(text.parse::<ColumnName>().is_err(), "{text}");
        }
    }

    proptest! {
        // Extensions will load names from spec files: a value or an error, never a panic.
        #[test]
        fn the_identifier_parser_never_panics(text in any::<String>()) {
            let _ = text.parse::<ColumnName>();
        }
    }

    #[test]
    fn a_page_holds_1_to_the_most_series() {
        assert_eq!(PageSize::default().get(), DEFAULT_PAGE_SIZE);
        assert_eq!(
            PageSize::new(PAGE_SIZE_MAX).map(PageSize::get),
            Ok(PAGE_SIZE_MAX)
        );
        assert_eq!(PageSize::new(0), Err(InvalidPageSizeError { series: 0 }));
        assert_eq!(
            PageSize::new(PAGE_SIZE_MAX + 1),
            Err(InvalidPageSizeError { series: 1001 })
        );
    }

    fn name(text: &str) -> ColumnName {
        text.parse().expect("a plain identifier")
    }

    /// A test metric with an optional and a required dimension, an additive and a
    /// non-additive value.
    fn def(id: &str, records: MetricSource) -> MetricDef {
        let dimension = |n: &str, is_required| Dimension {
            name: name(n),
            description: "d".into(),
            class: DataClass::Meta,
            is_required,
        };
        let value = |n: &str, sql: &str, is_additive, empty_bucket| MetricValue {
            name: name(n),
            description: "v".into(),
            unit: MetricUnit::Count,
            sql: sql.into(),
            is_additive,
            empty_bucket,
        };
        MetricDef {
            id: id.parse().expect("valid id"),
            description: "Calls".into(),
            class: DataClass::Meta,
            dimensions: Box::new([dimension("model", false), dimension("billing", true)]),
            source: records,
            values: Box::new([
                value("calls", "toFloat64(count())", true, EmptyBucket::Zero),
                value(
                    "p95_ms",
                    "quantileExactInclusiveOrNull(0.95)(ms)",
                    false,
                    EmptyBucket::Gap,
                ),
            ]),
        }
    }

    fn calls() -> MetricDef {
        def(
            "test.calls",
            MetricSource::Sql(
                "SELECT tenant_id, ts, event_id AS sample, CAST(served_model AS Nullable(String)) \
                 AS model, CAST(service_tier AS Nullable(String)) AS billing, \
                 toFloat64(output) AS ms FROM core_llm_call"
                    .into(),
            ),
        )
    }

    fn at(day: u32, hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, day, hour, 0, 0)
            .single()
            .expect("a valid time")
    }

    fn query() -> MetricQuery {
        MetricQuery {
            range: TimeRange::new(at(1, 0), at(2, 0)).expect("a valid range"),
            shape: QueryShape::Totals,
            filters: Box::new([]),
            group_by: None,
            page: Page::default(),
        }
    }

    fn series(text: &str) -> QueryShape {
        QueryShape::Series {
            bucket: text.parse().expect("a bucket"),
            time_zone: crate::test_util::time_zone("UTC"),
        }
    }

    fn table(value: &str) -> QueryShape {
        QueryShape::Table(TableOrder {
            value: name(value),
            direction: SortDirection::Descending,
        })
    }

    fn compile_error(query: &MetricQuery) -> CompileError {
        calls().compile(query).expect_err("refused")
    }

    #[test]
    fn a_monitor_statement_reads_every_group_without_a_page_and_binds_only_filter_values() {
        let filters = [
            DimensionFilter {
                dimension: name("model"),
                value: "a".to_owned(),
            },
            DimensionFilter {
                dimension: name("model"),
                value: "b".to_owned(),
            },
        ];
        let statement = calls()
            .compile_monitor_statement(&name("p95_ms"), &filters, &[name("billing")])
            .expect("compiles");
        assert!(
            !statement.sql.contains("LIMIT") && !statement.sql.contains("OFFSET"),
            "{}",
            statement.sql
        );
        assert!(!statement.sql.contains("page_offset"), "{}", statement.sql);
        assert!(!statement.sql.contains("series_max"), "{}", statement.sql);
        // The columns a metric read answers with, one clause to a line.
        assert!(
            statement.sql.starts_with(
                "SELECT\n    ifNull(tupleElement(`metric.dimensions`, 1), '') AS `billing`,\n    \
                 `metric.samples` AS samples,\n    `value.p95_ms` AS value\nFROM (\n"
            ),
            "{}",
            statement.sql
        );
        assert_eq!(
            statement
                .sql
                .lines()
                .filter(|l| l.contains("GROUP BY"))
                .count(),
            1
        );
        let parameter = |name: &str, value: &str| MonitorParameter {
            name: name.into(),
            r#type: "String",
            value: value.to_owned(),
        };
        assert_eq!(
            statement.parameters,
            [parameter("filter_0", "a"), parameter("filter_1", "b")]
        );
        for parameter in &statement.parameters {
            assert!(
                statement
                    .sql
                    .contains(&format!("{{{}:{}}}", parameter.name, parameter.r#type)),
                "{}",
                statement.sql
            );
        }
    }

    #[test]
    fn a_monitor_statement_that_keeps_no_dimension_is_one_row_and_refuses_a_dropped_required_one() {
        let statement = calls()
            .compile_monitor_statement(&name("calls"), &[], &[name("billing")])
            .expect("compiles");
        assert_eq!(statement.parameters, Vec::new());
        let merged = MetricDef {
            dimensions: calls()
                .dimensions
                .into_vec()
                .into_iter()
                .map(|d| Dimension {
                    is_required: false,
                    ..d
                })
                .collect(),
            ..calls()
        }
        .compile_monitor_statement(&name("calls"), &[], &[])
        .expect("compiles");
        assert!(
            merged.sql.starts_with(
                "SELECT\n    `metric.samples` AS samples,\n    `value.calls` AS value\nFROM ("
            ),
            "{}",
            merged.sql
        );
        assert_eq!(
            calls().compile_monitor_statement(&name("calls"), &[], &[]),
            Err(CompileError::RequiredDimensionDropped {
                metric: "test.calls".parse().expect("valid id"),
                dimension: name("billing"),
            })
        );
        assert_eq!(
            calls().compile_monitor_statement(&name("nowhere"), &[], &[name("billing")]),
            Err(CompileError::UnknownValue {
                metric: "test.calls".parse().expect("valid id"),
                value: name("nowhere"),
            })
        );
    }

    #[test]
    fn a_name_that_is_no_dimension_or_value_is_refused_naming_the_input() {
        let metric: MetricId = "test.calls".parse().expect("valid id");
        let filter = MetricQuery {
            filters: Box::new([DimensionFilter {
                dimension: name("project"),
                value: "x".to_owned(),
            }]),
            ..query()
        };
        assert_eq!(
            compile_error(&filter),
            CompileError::UnknownFilterDimension {
                metric: metric.clone(),
                dimension: name("project"),
            }
        );
        // Both name `project`: the group_by is the input refused.
        let group_by = MetricQuery {
            group_by: Some(Box::new([name("billing"), name("project")])),
            ..filter
        };
        assert_eq!(
            compile_error(&group_by),
            CompileError::UnknownGroupByDimension {
                metric: metric.clone(),
                dimension: name("project"),
            }
        );
        let table = MetricQuery {
            shape: table("tokens"),
            ..query()
        };
        assert_eq!(
            compile_error(&table),
            CompileError::UnknownValue {
                metric,
                value: name("tokens"),
            }
        );
    }

    #[test]
    fn a_group_by_that_drops_a_required_dimension_is_refused() {
        for group_by in [&[][..], &[name("model")][..]] {
            let query = MetricQuery {
                group_by: Some(group_by.into()),
                ..query()
            };
            assert_eq!(
                compile_error(&query),
                CompileError::RequiredDimensionDropped {
                    metric: "test.calls".parse().expect("valid id"),
                    dimension: name("billing"),
                }
            );
        }
    }

    fn range(start: DateTime<Utc>, end: DateTime<Utc>) -> TimeRange {
        TimeRange::new(start, end).expect("a valid range")
    }

    /// Whether `calls` compiles a query over `range` of `shape`.
    fn compiles(range: TimeRange, shape: QueryShape) -> Result<(), CompileError> {
        calls()
            .compile(&MetricQuery {
                range,
                shape,
                ..query()
            })
            .map(|_| ())
    }

    #[test]
    fn a_range_outside_what_the_calendar_functions_compute_is_refused() {
        let nanosecond = TimeDelta::nanoseconds(1);
        let refused =
            |earliest, latest| Err(CompileError::RangeOutsideCalendar { earliest, latest });

        // Totals take all of 1970 to 2106.
        let (start, latest) = (CALENDAR_START, CALENDAR_LATEST);
        assert_eq!(compiles(range(start, latest), QueryShape::Totals), Ok(()));
        assert_eq!(
            compiles(range(start - nanosecond, latest), QueryShape::Totals),
            refused(start, latest)
        );
        assert_eq!(
            compiles(range(start, latest + nanosecond), QueryShape::Totals),
            refused(start, latest)
        );

        // A series starts a margin and one bucket's longest span after 1970, so its first bucket
        // doesn't wrap, and may end at the `DateTime` maximum: no bucket starts after an instant
        // it holds.
        for (bucket, longest) in [
            ("1h", TimeDelta::hours(1)),
            ("3w", TimeDelta::hours(3 * (7 * 24 + 1))),
        ] {
            let earliest = CALENDAR_START + BUCKET_MARGIN + longest;
            let latest = CALENDAR_LATEST;
            let day = TimeDelta::days(1);
            assert_eq!(
                compiles(range(earliest, earliest + day), series(bucket)),
                Ok(())
            );
            assert_eq!(
                compiles(range(latest - day, latest), series(bucket)),
                Ok(())
            );
            assert_eq!(
                compiles(range(earliest - nanosecond, earliest + day), series(bucket)),
                refused(earliest, latest),
                "{bucket}"
            );
            assert_eq!(
                compiles(range(latest - day, latest + nanosecond), series(bucket)),
                refused(earliest, latest),
                "{bucket}"
            );
        }
    }

    #[test]
    fn a_bucket_no_range_of_the_calendar_fits_is_refused_as_too_wide() {
        let widest = QueryShape::Series {
            bucket: CalendarBucket::new(NonZeroU32::MAX, BucketUnit::Week).expect("any count"),
            time_zone: crate::test_util::time_zone("UTC"),
        };
        let range = range(at(1, 0), at(2, 0));
        assert_eq!(
            compiles(range, widest),
            Err(CompileError::BucketWiderThanCalendar)
        );
        // 7,100 weeks fit an `i32` of hours, but the first start that far inside is past 2106;
        // 7,000 weeks leave the last two years.
        assert_eq!(
            compiles(range, series("7100w")),
            Err(CompileError::BucketWiderThanCalendar)
        );
        assert!(matches!(
            compiles(range, series("7000w")),
            Err(CompileError::RangeOutsideCalendar { .. })
        ));
    }

    // A range of n whole buckets can overlap n + 2 (a partial bucket at each end), and a
    // daylight-saving change can shorten one more into it.
    #[test]
    fn a_series_holds_at_most_max_buckets_counting_the_partial_ends_and_a_change() {
        let start = at(1, 0) + TimeDelta::minutes(30);
        let whole = i32::try_from(BUCKETS_MAX - 3).expect("fits");
        for (bucket, nominal) in [
            ("1m", TimeDelta::minutes(1)),
            ("30m", TimeDelta::minutes(30)),
            ("1h", TimeDelta::hours(1)),
            ("12h", TimeDelta::hours(12)),
            ("1d", TimeDelta::days(1)),
            ("2w", TimeDelta::weeks(2)),
        ] {
            let end = start + nominal * whole;
            assert_eq!(
                compiles(range(start, end), series(bucket)),
                Ok(()),
                "{bucket}"
            );
            assert_eq!(
                compiles(
                    range(start, end + TimeDelta::nanoseconds(1)),
                    series(bucket)
                ),
                Err(CompileError::TooManyBuckets),
                "{bucket}"
            );
        }
        // Totals and tables have no buckets to count.
        let year = range(start, start + TimeDelta::days(365));
        assert_eq!(compiles(year, QueryShape::Totals), Ok(()));
        assert_eq!(compiles(year, table("calls")), Ok(()));
    }

    /// `query()` of `shape` reading the page of `size` series after the first `offset`.
    fn paged(shape: QueryShape, offset: u64, size: u32) -> MetricQuery {
        MetricQuery {
            shape,
            page: Page {
                offset,
                size: PageSize::new(size).expect("a valid size"),
            },
            ..query()
        }
    }

    #[test]
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "ClickHouse placeholders, not format arguments"
    )]
    fn every_shape_reads_its_page_and_one_series_past_it() {
        let page_limit = "LIMIT {series_max:UInt32} + 1 OFFSET {page_offset:UInt64})";
        let page_groups = "`metric.group` > {page_offset:UInt64} AND `metric.group` <= \
                           {page_offset:UInt64} + {series_max:UInt32} + 1 ORDER BY";
        for (shape, condition) in [
            (series("1h"), page_groups),
            (QueryShape::Totals, page_limit),
            (table("calls"), page_limit),
        ] {
            let compiled = calls()
                .compile(&paged(shape.clone(), 300, 7))
                .expect("compiles");
            let sql = compiled.query.sql();
            assert!(sql.contains(condition), "{shape:?}: {sql}");
            assert!(!sql.contains("points_max"), "{shape:?}: {sql}");
            assert_eq!(compiled.series_max(), 7, "{shape:?}");
            let params = compiled.query.params();
            assert!(params.contains(&param("page_offset", ParamValue::UInt64(300))));
            assert!(params.contains(&param("series_max", ParamValue::UInt32(7))));
        }
    }

    // A page of a series holds no more series than `POINTS_MAX` over its range's bucket bound,
    // the count `BUCKETS_MAX` limits: the point cap is the next page.
    #[test]
    fn a_series_page_holds_no_more_series_than_the_points_over_its_buckets() {
        let start = at(1, 0);
        let series_max = |end, shape, size| {
            calls()
                .compile(&MetricQuery {
                    range: range(start, end),
                    ..paged(shape, 0, size)
                })
                .expect("compiles")
                .series_max()
        };
        let most_minutes = start + TimeDelta::minutes(i64::from(BUCKETS_MAX - 3));
        assert_eq!(series_max(most_minutes, series("1m"), 1000), 50);
        assert_eq!(series_max(most_minutes, series("1m"), 10), 10);
        // 25 hours of minutes round up to 1,501 whole buckets, and three more: 66 series.
        let hours = start + TimeDelta::hours(25) + TimeDelta::seconds(1);
        assert_eq!(series_max(hours, series("1m"), 1000), POINTS_MAX / 1504);
        assert_eq!(series_max(hours, series("1h"), 1000), 1000);
        assert_eq!(series_max(most_minutes, QueryShape::Totals, 1000), 1000);
        assert_eq!(series_max(most_minutes, table("calls"), 1000), 1000);
    }

    // With no dimension kept there is one group, whose empty buckets answer even with no
    // records: no page condition can drop it.
    #[test]
    fn a_merged_series_is_one_page_with_no_page_condition() {
        let mut def = calls();
        def.dimensions[1].is_required = false;
        let query = MetricQuery {
            group_by: Some(Box::new([])),
            ..paged(series("1h"), 0, 1)
        };
        let compiled = def.compile(&query).expect("compiles");
        let is_page_param = |name: &str| ["page_offset", "series_max"].contains(&name);
        let sql = compiled.query.sql();
        assert!(
            !sql.contains("page_offset") && !sql.contains("series_max"),
            "{sql}"
        );
        assert!(
            !compiled
                .query
                .params()
                .iter()
                .any(|p| is_page_param(&p.name))
        );
    }

    /// A row of the series `label` starting at `hour`.
    fn row(label: &str, hour: u32) -> MetricRow {
        MetricRow {
            start: at(1, hour),
            dimensions: Box::new([Some(label.to_owned())]),
            samples: 1,
            values: Box::new([Some(1.0)]),
        }
    }

    // The rows hold the page's series and the next page's first: the page keeps the first
    // `series_max` whole series, and the next page starts that many past its own offset.
    #[test]
    fn a_page_cuts_its_rows_after_series_max_series_and_reads_on_from_its_offset() {
        let rows = |labels: &[&str]| -> Vec<MetricRow> {
            labels
                .iter()
                .flat_map(|&label| [row(label, 0), row(label, 1)])
                .collect()
        };
        for offset in [0, 2] {
            let compiled = calls()
                .compile(&paged(series("1h"), offset, 2))
                .expect("compiles");
            assert_eq!(
                compiled.page(rows(&["a", "b", "c"])),
                MetricPage {
                    rows: rows(&["a", "b"]),
                    undated: Vec::new(),
                    next: Some(Page {
                        offset: offset + 2,
                        size: PageSize::new(2).expect("a valid size"),
                    }),
                },
                "{offset}"
            );
            assert_eq!(
                compiled.page(rows(&["a", "b"])),
                MetricPage {
                    rows: rows(&["a", "b"]),
                    undated: Vec::new(),
                    next: None,
                },
                "{offset}"
            );
        }

        // A total's or a table's rows each are a series.
        let compiled = calls()
            .compile(&paged(QueryShape::Totals, 0, 2))
            .expect("compiles");
        let totals = vec![row("a", 0), row("b", 0), row("c", 0)];
        let page = compiled.page(totals.clone());
        assert_eq!(page.rows, totals[..2]);
        assert_eq!(page.next.map(|next| next.offset), Some(2));
    }

    // The records read the range from the settings the store sends with the query, and the
    // tenant from the reader's, so compile binds neither.
    #[test]
    fn every_compiled_query_carries_its_range_and_binds_no_tenant_or_range() {
        for shape in [QueryShape::Totals, series("1h"), table("calls")] {
            let query = MetricQuery { shape, ..query() };
            let compiled = calls().compile(&query).expect("compiles").query;
            assert_eq!(compiled.range(), Some(query.range));
            assert!(
                compiled
                    .params()
                    .iter()
                    .all(|p| !matches!(p.value, ParamValue::Tenant(_) | ParamValue::Instant(_))),
                "{:?}",
                compiled.params()
            );
            assert!(
                !compiled.sql().contains("SQL_scry_tenant"),
                "{}",
                compiled.sql()
            );
        }
    }

    #[test]
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "ClickHouse placeholders, not format arguments"
    )]
    fn a_group_by_keeps_only_its_dimensions_and_a_filter_on_a_dropped_one_still_filters() {
        let query = MetricQuery {
            filters: Box::new([DimensionFilter {
                dimension: name("model"),
                value: "m-1".to_owned(),
            }]),
            group_by: Some(Box::new([name("billing")])),
            ..query()
        };
        let compiled = calls().compile(&query).expect("compiles").query;
        let sql = compiled.sql();
        assert!(
            sql.contains(
                "AND `model` IN ({filter_0:String}) GROUP BY `metric.dimensions` ORDER BY"
            ),
            "{sql}"
        );
        assert!(
            sql.contains("tuple(`billing`) AS `metric.dimensions`"),
            "{sql}"
        );
        assert!(
            !sql.contains("`model`,") && !sql.contains("`model`)"),
            "{sql}"
        );
        assert!(
            compiled
                .params()
                .contains(&param("filter_0", ParamValue::Text("m-1".to_owned())))
        );
    }

    // A dimension's filters match any of its values, every filtered dimension must match, and a
    // repeated filter binds once.
    #[test]
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "ClickHouse placeholders, not format arguments"
    )]
    fn a_dimensions_filters_join_one_in_and_the_dimensions_must_all_match() {
        let filter = |dimension: &str, value: &str| DimensionFilter {
            dimension: name(dimension),
            value: value.to_owned(),
        };
        let query = MetricQuery {
            filters: Box::new([
                filter("model", "m-b"),
                filter("billing", "x"),
                filter("model", "m-a"),
                filter("model", "m-b"),
            ]),
            ..query()
        };
        let compiled = calls().compile(&query).expect("compiles").query;
        let sql = compiled.sql();
        assert!(
            sql.contains(
                "AND `billing` IN ({filter_0:String}) AND `model` IN ({filter_1:String}, \
                 {filter_2:String}) GROUP BY"
            ),
            "{sql}"
        );
        let filters: Vec<&Param> = compiled
            .params()
            .iter()
            .filter(|p| p.name.starts_with("filter_"))
            .collect();
        assert_eq!(
            filters,
            [
                &param("filter_0", ParamValue::Text("x".to_owned())),
                &param("filter_1", ParamValue::Text("m-a".to_owned())),
                &param("filter_2", ParamValue::Text("m-b".to_owned())),
            ]
        );
    }

    #[test]
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "ClickHouse placeholders, not format arguments"
    )]
    fn records_and_values_may_name_no_placeholder() {
        let metric: MetricId = "test.calls".parse().expect("valid id");
        let select = |condition: &str| {
            MetricSource::Sql(
                format!(
                    "SELECT tenant_id, ts, event_id AS sample, served_model AS model, \
                     service_tier AS billing, toFloat64(output) AS ms FROM core_llm_call \
                     WHERE {condition} AND map('a', 1) = map('a', 1) AND '{{}}' != ''"
                )
                .into(),
            )
        };
        let with_records = |condition: &str| def("test.calls", select(condition)).check();
        assert_eq!(with_records(&tenant_and_range_sql()), Ok(()));
        let with_value = |sql: &str| {
            let mut def = calls();
            let mut values = def.values.into_vec();
            values[0].sql = sql.into();
            def.values = values.into();
            def.check()
        };
        for placeholder in ["{tenant_id:UUID}", "{from:Int64}", "{ to:Int64 }"] {
            let refused = Err(InvalidMetricError::NamedPlaceholder {
                metric: metric.clone(),
                placeholder: placeholder.into(),
            });
            assert_eq!(with_records(&format!("tenant_id = {placeholder}")), refused);
            assert_eq!(
                with_value(&format!("toFloat64(count()) / {placeholder}")),
                refused
            );
        }
        assert_eq!(
            with_value("toFloat64(sum(tokens)) / {bucket_count:UInt32}"),
            Err(InvalidMetricError::NamedPlaceholder {
                metric,
                placeholder: "{bucket_count:UInt32}".into(),
            })
        );
    }

    #[test]
    fn a_definition_names_each_dimension_and_value_once_and_has_a_value() {
        let metric: MetricId = "test.calls".parse().expect("valid id");
        assert_eq!(calls().check(), Ok(()));

        let mut def = calls();
        let dimensions = def.dimensions.to_vec();
        def.dimensions = dimensions.iter().chain(&dimensions[..1]).cloned().collect();
        assert_eq!(
            def.check(),
            Err(InvalidMetricError::DuplicateDimension {
                metric: metric.clone(),
                dimension: name("model"),
            })
        );

        let mut def = calls();
        let values = def.values.to_vec();
        def.values = values.iter().chain(&values[1..]).cloned().collect();
        assert_eq!(
            def.check(),
            Err(InvalidMetricError::DuplicateValue {
                metric: metric.clone(),
                value: name("p95_ms"),
            })
        );

        let mut def = calls();
        def.values[1].is_additive = true;
        assert_eq!(
            def.check(),
            Err(InvalidMetricError::AdditiveGap {
                metric: metric.clone(),
                value: name("p95_ms"),
            })
        );

        let def = MetricDef {
            values: Box::new([]),
            ..calls()
        };
        assert_eq!(def.check(), Err(InvalidMetricError::NoValue { metric }));
    }

    #[test]
    fn registry_checks_each_definition_and_refuses_duplicates() {
        let named = |id: &str| MetricDef {
            id: id.parse().expect("valid id"),
            ..calls()
        };
        assert!(Registry::new([named("scry.a"), named("scry.b")]).is_ok());
        let err = Registry::new([named("scry.a"), named("scry.a")]).expect_err("duplicate");
        assert_eq!(err.to_string(), "metric scry.a is defined twice");
        let empty = MetricDef {
            values: Box::new([]),
            ..named("scry.b")
        };
        assert_eq!(
            Registry::new([named("scry.a"), empty]).map(|_| ()),
            Err(InvalidRegistryError::InvalidMetric(
                InvalidMetricError::NoValue {
                    metric: "scry.b".parse().expect("valid id"),
                }
            ))
        );
    }
}
