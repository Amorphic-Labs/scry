//! The metric route, monitors and figures all consult one immutable count.
//! Limit concurrent aggregations even when a timed-out reader has gone away.

use std::sync::Arc;

use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse as _, Response};
use chrono::{DateTime, Utc};
use scry_count::CellView;
use scry_feature_usage_cost::{Attribution, FiguresAnswer, FiguresQuery, Usage, calendar};
use scry_query::{CountedMetric, MetricDef, MetricQuery, MetricSource};
use scry_schema::{ReadStats, TenantId};
use scry_store::{PageRead, ReaderPool};

use crate::counter::{Counted, UsageRead};
use crate::normalize::run_off_workers;
use crate::{App, Problem};

/// Never let a cache replay a response past a purge. The check follows encoding
/// because a deletion on another server can finish while we write the JSON.
pub(crate) async fn complete(
    app: &App,
    usage: Option<UsageRead>,
    mut response: Response,
) -> Result<Response, Problem> {
    if let Some(read) = usage {
        read.check(app).await?;
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    Ok(response)
}

pub(crate) async fn json(
    app: &App,
    usage: Option<UsageRead>,
    body: impl serde::Serialize + Send + 'static,
) -> Result<Response, Problem> {
    let response = run_off_workers(move || axum::Json(body).into_response()).await;
    complete(app, usage, response).await
}

impl Counted {
    pub(crate) fn attribution(&self, cell: &CellView) -> Attribution<'_> {
        let class = self.classes.get(&cell.class);
        Attribution {
            harness: self.harnesses.get(&cell.session).map_or("", AsRef::as_ref),
            account: class.map_or("", |c| &c.account),
            account_kind: class.map_or("", |c| &c.account_kind),
            billing_kind: class.map_or("unknown", |c| &c.billing_kind),
            started_by: class.map_or("", |c| &c.started_by),
            person_id: class.map_or("", |c| &c.person_id),
        }
    }
}

#[derive(Default)]
struct Grid {
    starts: Vec<DateTime<Utc>>,
    days: Vec<DateTime<Utc>>,
}

async fn grid(app: &App, query: &MetricQuery) -> Result<(Grid, Option<ReadStats>), Problem> {
    let Some(buckets) = calendar(query) else {
        return Ok((Grid::default(), None));
    };
    let (rows, mut read) = app
        .stores
        .clickhouse
        .fetch_read(ReaderPool::Shared, &buckets)
        .await
        .map_err(Problem::internal)?;
    let starts: Vec<_> = rows.into_iter().map(|row| row.start).collect();
    let mut daily = query.clone();
    let scry_query::QueryShape::Series { bucket, .. } = &mut daily.shape else {
        unreachable!("only a series has a calendar")
    };
    *bucket = "1d".parse().expect("a calendar day");
    let days = if daily.shape == query.shape {
        starts.clone()
    } else {
        let (days, stats) = app
            .stores
            .clickhouse
            .fetch_read(ReaderPool::Shared, &calendar(&daily).expect("a series"))
            .await
            .map_err(Problem::internal)?;
        if let (Some(read), Some(stats)) = (&mut read, stats) {
            read.rows_read += stats.rows_read;
            read.bytes_read += stats.bytes_read;
            read.elapsed += stats.elapsed;
        }
        days.into_iter().map(|row| row.start).collect()
    };
    Ok((Grid { starts, days }, read))
}

pub(crate) async fn read<T: Send + 'static>(
    app: &App,
    tenant: TenantId,
    table: Option<u64>,
    aggregate: impl FnOnce(&Counted) -> T + Send + 'static,
) -> Result<(T, UsageRead), Problem> {
    let permit = Arc::clone(&app.usage_reads)
        .acquire_owned()
        .await
        .expect("usage readers remain open");
    let (counted, read) = UsageRead::start(app, tenant, table)?;
    let result = run_off_workers(move || {
        let _permit = permit;
        aggregate(&counted)
    })
    .await;
    Ok((result, read))
}

pub(crate) async fn metric(
    app: &App,
    tenant: TenantId,
    table: Option<u64>,
    def: &MetricDef,
    query: &MetricQuery,
    limit: u32,
) -> Result<(PageRead, UsageRead), Problem> {
    let MetricSource::Counted(measure) = def.source else {
        unreachable!("a counted metric")
    };
    let (grid, stats) = grid(app, query).await?;
    let (def, query) = (def.clone(), query.clone());
    read(app, tenant, table, move |counted| {
        let class = |cell: &CellView| counted.attribution(cell);
        let usage = match measure {
            CountedMetric::Coverage
            | CountedMetric::CacheMisses
            | CountedMetric::CacheRebuildCost => Usage::requests(
                &counted.table,
                query.range,
                grid.starts,
                &grid.days,
                measure,
                class,
                counted
                    .aborted
                    .iter()
                    .map(|(at, harness)| (DateTime::from_timestamp_nanos(*at), harness.as_str())),
            ),
            _ => Usage::read(&counted.table, &query, grid.starts, &grid.days, class),
        };
        PageRead {
            page: usage.answer(&def, &query, Some(limit)),
            read: stats,
        }
    })
    .await
}

pub(crate) async fn figures(
    app: &App,
    tenant: TenantId,
    table: Option<u64>,
    query: FiguresQuery,
) -> Result<(FiguresAnswer, UsageRead), Problem> {
    let current = query.series_query(query.range);
    let (calendar, _) = grid(app, &current).await?;
    let compared = if let Some(range) = query.compared {
        let series = query.series_query(range);
        let (grid, _) = grid(app, &series).await?;
        Some((series, grid))
    } else {
        None
    };
    read(app, tenant, table, move |counted| {
        let class = |cell: &CellView| counted.attribution(cell);
        let current = Usage::read(
            &counted.table,
            &current,
            calendar.starts,
            &calendar.days,
            class,
        );
        let compared = compared.map(|(series, grid)| {
            Usage::read(&counted.table, &series, grid.starts, &grid.days, class)
        });
        query.answer(&current, compared.as_ref(), counted.table.first_line_at())
    })
    .await
}
