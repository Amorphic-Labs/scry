//! The checks and builders feature crates' tests share (`test-util` feature).

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};

use crate::{
    CalendarBucket, ColumnName, DimensionFilter, MetricDef, MetricQuery, PRICE_DICTIONARIES, Page,
    QueryShape, SortDirection, TableOrder, TimeRange, TimeZone, TimeZones, price_digest_sql,
};

/// The first page of a query over `range` keeping every dimension, a series of `bucket` (such as
/// `1h`) in UTC or totals when `None`, with equality `filters` as (dimension, value).
///
/// # Panics
///
/// When `bucket` isn't a calendar bucket or a filter's dimension isn't a column name.
pub fn metric_query(
    range: TimeRange,
    bucket: Option<&str>,
    filters: &[(&str, &str)],
) -> MetricQuery {
    MetricQuery {
        range,
        shape: bucket.map_or(QueryShape::Totals, |text| QueryShape::Series {
            bucket: text.parse::<CalendarBucket>().expect("a calendar bucket"),
            time_zone: time_zone("UTC"),
        }),
        filters: filters
            .iter()
            .map(|&(dimension, value)| DimensionFilter {
                dimension: column(dimension),
                value: value.to_owned(),
            })
            .collect(),
        group_by: None,
        page: Page::default(),
    }
}

/// The column name `text`.
///
/// # Panics
///
/// When `text` isn't a plain identifier.
pub fn column(text: &str) -> ColumnName {
    text.parse().expect("a plain identifier")
}

/// The zones `names`, in order, as though the install configured them and ClickHouse knew them.
///
/// # Panics
///
/// When `names` is empty or names a zone twice.
pub fn time_zones(names: &[&str]) -> TimeZones {
    let configured: Vec<Box<str>> = names.iter().map(|&name| name.into()).collect();
    let known: Vec<String> = names.iter().map(|&name| name.to_owned()).collect();
    TimeZones::new(&configured, &known).expect("a list of distinct zones")
}

/// The zone `name`, as though the install configured it and ClickHouse knew it.
pub fn time_zone(name: &str) -> TimeZone {
    time_zones(&[name]).first().clone()
}

/// `query` as a series of `bucket` in the zone `zone`.
///
/// # Panics
///
/// When `bucket` isn't a calendar bucket.
pub fn series_in(query: MetricQuery, bucket: &str, zone: &str) -> MetricQuery {
    MetricQuery {
        shape: QueryShape::Series {
            bucket: bucket.parse().expect("a calendar bucket"),
            time_zone: time_zone(zone),
        },
        ..query
    }
}

/// The required dimensions of `def`, which every `group_by` keeps.
pub fn required_dimensions(def: &MetricDef) -> Box<[ColumnName]> {
    def.dimensions
        .iter()
        .filter(|d| d.is_required)
        .map(|d| d.name.clone())
        .collect()
}

/// The three queries every metric's compiled statement is snapshotted for, by name.
///
/// Each is over 2026-01-01 in UTC: `totals`, one row per group; `bucketed`, hourly in
/// `America/Los_Angeles` keeping the required dimensions and the first, with a filter on the
/// last; and `table`, the groups by the first value, largest first. Each is the first page of the
/// default size.
///
/// # Panics
///
/// When `def` has no value, which [`MetricDef::check`] refuses.
pub fn snapshot_queries(def: &MetricDef) -> [(&'static str, MetricQuery); 3] {
    let at = |text: &str| text.parse::<DateTime<Utc>>().expect("an RFC 3339 time");
    let range = TimeRange::new(at("2026-01-01T00:00:00Z"), at("2026-01-02T00:00:00Z"))
        .expect("a valid range");
    let totals = metric_query(range, None, &[]);
    let kept = def
        .dimensions
        .iter()
        .enumerate()
        .filter(|&(i, d)| i == 0 || d.is_required)
        .map(|(_, d)| d.name.clone())
        .collect();
    let filters: Vec<_> = def
        .dimensions
        .last()
        .map(|d| (d.name.as_str(), "x"))
        .into_iter()
        .collect();
    let bucketed = MetricQuery {
        group_by: Some(kept),
        ..series_in(
            metric_query(range, None, &filters),
            "1h",
            "America/Los_Angeles",
        )
    };
    let first = def.values.first().expect("a metric has a value");
    let table = MetricQuery {
        shape: QueryShape::Table(TableOrder {
            value: first.name.clone(),
            direction: SortDirection::Descending,
        }),
        ..totals.clone()
    };
    [("totals", totals), ("bucketed", bucketed), ("table", table)]
}

/// Asserts that the price digest ([`price_digest_sql`]) hashes exactly the dictionaries
/// `sql`, a rule that stores a priced row with the digest, reads, so a change to any of them makes
/// the row stale.
///
/// # Panics
///
/// When the dictionaries `sql` names differ from [`PRICE_DICTIONARIES`].
pub fn assert_digest_covers_the_dictionaries_read(sql: &str) {
    let priced = sql.replace(&price_digest_sql(), "");
    let read: BTreeSet<&str> = priced
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|word| word.starts_with("dict_"))
        .collect();
    assert_eq!(read, BTreeSet::from(PRICE_DICTIONARIES));
}
